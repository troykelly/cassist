//! Local, process-owned pairing and controller authority for the v1 API.
//!
//! This is not a network or TLS endpoint. Only the trusted engine control-plane
//! owner may construct clock samples, mint/revoke grants, construct resource
//! scopes, or share a session. Serialize these operations, authorization and
//! corresponding resource reads/commits under the same control-plane lock.

use crate::session::reservation::HandoffFence;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fmt,
    net::IpAddr,
    sync::{Arc, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use zeroize::{Zeroize, Zeroizing};

#[cfg(target_os = "linux")]
#[allow(dead_code)] // The errno values in its errors are read only by Debug.
mod persist;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use persist::FULL as FULL_DISK;
#[cfg(all(test, target_os = "linux"))]
mod restore_tests;
#[cfg(test)]
mod tests;

pub const MAX_GRANTS: usize = 64;
pub const MAX_RECEIPTS: usize = 64;
pub const MAX_CONTROLLERS: usize = 256;
const MAX_CONSUMED: usize = 256;
const MAX_ACL_IDS: usize = 64;
const MAX_ID_LEN: usize = 64;
/// How long a grant can be redeemed.
pub const GRANT_SECS: u64 = 300;
const RECOVERY_SECS: u64 = 60;
/// How long a credential lasts after its last use. Pairing counts as one.
const CREDENTIAL_SECS: u64 = 90 * 24 * 60 * 60;
/// The daily save takes all uses along. Only if the stored end of a pairing is this
/// far behind, a use makes a save due by itself: a player that loses its power every
/// evening never gets to the daily one. With less, each use of a device that is used
/// every few days would be a save of its own.
pub(crate) const USE_UNSAVED_SECS: u64 = 7 * 24 * 60 * 60;
/// A stored authority refuses a new pairing that would live for less than this.
/// Its time never goes back, so a clock behind it shortens new pairings.
const MIN_CREDENTIAL_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_WIRE_INTEGER: u64 = (1 << 53) - 1;
type Hash = [u8; 32];

/// Canonical unpadded base64url secret, deliberately neither Copy nor Clone.
pub struct Secret([u8; 43]);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl Secret {
    fn from_raw(raw: &Hash) -> Self {
        let mut encoded = [0; 43];
        URL_SAFE_NO_PAD
            .encode_slice(raw, &mut encoded)
            .expect("fixed encoding length");
        Self(encoded)
    }

    /// Parse without accepting padding, alternate spellings or truncation.
    pub fn parse(wire: &str) -> Result<Self, InvalidSecret> {
        let bytes: [u8; 43] = wire.as_bytes().try_into().map_err(|_| InvalidSecret)?;
        let mut raw = Zeroizing::new([0; 32]);
        if URL_SAFE_NO_PAD
            .decode_slice(bytes, raw.as_mut())
            .map_err(|_| InvalidSecret)?
            != raw.len()
        {
            return Err(InvalidSecret);
        }
        Ok(Self(bytes))
    }

    /// For the trusted handoff or appropriately protected transport only.
    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.0).expect("validated encoding")
    }

    fn digest(&self) -> Hash {
        Sha256::digest(self.0.as_slice()).into()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSecret;

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, PairingError> {
    let mut raw = Zeroizing::new([0; N]);
    getrandom::fill(raw.as_mut()).map_err(|_| PairingError::Unavailable)?;
    Ok(raw)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ControllerId([u8; 16]);
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GrantId([u8; 16]);

impl ControllerId {
    pub fn wire(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Parse an engine-issued opaque controller identifier for trusted admin.
    pub fn parse(value: &str) -> Result<Self, InvalidScope> {
        let mut id = [0; 16];
        if value.len() != 22
            || URL_SAFE_NO_PAD
                .decode_slice(value, &mut id)
                .map_err(|_| InvalidScope)?
                != id.len()
        {
            return Err(InvalidScope);
        }
        Ok(Self(id))
    }
}
impl GrantId {
    /// Administration identifier, not a redeemable secret.
    pub fn wire(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Parse the opaque revocation identifier, never a redeemable grant.
    pub fn parse(value: &str) -> Result<Self, InvalidScope> {
        ControllerId::parse(value).map(|id| Self(id.0))
    }
}
impl fmt::Debug for ControllerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ControllerId([REDACTED])")
    }
}
impl fmt::Debug for GrantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GrantId([REDACTED])")
    }
}

/// Each one includes those before it. The words are those of the file of pairings and
/// of the router API. `/v1` says `read` for the first one.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    #[serde(rename = "view")]
    Read,
    Control,
    /// Also to set up Cassist and to remove other clients. Nobody gets it unless the
    /// owner asks for it.
    Setup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingError {
    InvalidGrant,
    Capacity,
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    Unauthenticated,
    Forbidden,
    NotFound,
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidScope;

/// Clock values sourced by the engine, never from request metadata. Monotonic
/// values fence grant and recovery durations; Unix values define wire expiry.
#[derive(Clone, Copy)]
pub struct ClockSample {
    pub monotonic: Instant,
    pub unix_seconds: u64,
}
impl ClockSample {
    pub fn now() -> Result<Self, PairingError> {
        let monotonic = Instant::now();
        let unix_seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| PairingError::Unavailable)?
            .as_secs();
        Ok(Self {
            monotonic,
            unix_seconds,
        })
    }
}

fn ids(input: &[&str], max: usize) -> Result<Vec<Box<str>>, InvalidScope> {
    if input.len() > max {
        return Err(InvalidScope);
    }
    let mut result: Vec<Box<str>> = Vec::with_capacity(input.len());
    for id in input {
        if id.is_empty()
            || id.len() > MAX_ID_LEN
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            || result.iter().any(|existing| existing.as_ref() == *id)
        {
            return Err(InvalidScope);
        }
        result.push(Box::from(*id));
    }
    Ok(result)
}

fn includes(allowed: &[Box<str>], id: &str) -> bool {
    allowed.iter().any(|candidate| candidate.as_ref() == id)
}

/// An immutable, explicit ACL; empty means no resources, never unrestricted.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessList {
    targets: Vec<Box<str>>,
    sources: Vec<Box<str>>,
    graphs: Vec<Box<str>>,
    graph_edits: Vec<Box<str>>,
    library_accounts: Vec<Box<str>>,
    local_wave: Option<[u8; 16]>,
    local_player: bool,
}
impl AccessList {
    pub fn new(
        targets: &[&str],
        sources: &[&str],
        graphs: &[&str],
        graph_edits: &[&str],
    ) -> Result<Self, InvalidScope> {
        let result = Self {
            targets: ids(targets, MAX_ACL_IDS)?,
            sources: ids(sources, MAX_ACL_IDS)?,
            graphs: ids(graphs, 16)?,
            graph_edits: ids(graph_edits, 16)?,
            library_accounts: Vec::new(),
            local_wave: None,
            local_player: false,
        };
        if !result
            .graph_edits
            .iter()
            .all(|graph| includes(&result.graphs, graph))
        {
            return Err(InvalidScope);
        }
        Ok(result)
    }

    /// Authorize only these locally provisioned provider account aliases.
    /// Not provider identifiers, URLs, or a session-sharing permission.
    pub fn with_library_accounts(mut self, accounts: &[&str]) -> Result<Self, InvalidScope> {
        if self.local_player {
            return Err(InvalidScope);
        }
        self.library_accounts = ids(accounts, 16)?;
        Ok(self)
    }

    /// The sole immutable local WAV slot on this service instance. No other
    /// resource scopes are granted, and no alias is supplied by a request.
    pub(crate) fn for_local_wave(instance: [u8; 16]) -> Self {
        Self {
            local_wave: Some(instance),
            ..Self::new(&[], &[], &[], &[]).expect("empty ACL")
        }
    }

    /// The player on this machine, and nothing else. The permission of the
    /// grant decides between reading its state and controlling it.
    pub fn for_local_player() -> Self {
        Self {
            local_player: true,
            ..Self::new(&[], &[], &[], &[]).expect("empty ACL")
        }
    }

    /// Whether this is exactly `for_local_player`. The store has no field for
    /// any other right, so only such a grant may be stored.
    fn only_local_player(&self) -> bool {
        *self == Self::for_local_player()
    }

    fn visible(&self, scope: Scope<'_>) -> bool {
        scope.targets.iter().all(|id| includes(&self.targets, id))
            && scope.sources.iter().all(|id| includes(&self.sources, id))
            && scope.graphs.iter().all(|id| includes(&self.graphs, id))
    }
    fn editable(&self, graph: &str, scope: Scope<'_>) -> bool {
        includes(&self.graph_edits, graph)
            && scope
                .graphs
                .iter()
                .all(|id| includes(&self.graph_edits, id))
    }
}

/// Engine-derived complete references for the resource, operation, effective
/// dependencies and original receipt (if replaying); never a request's own ACL.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub targets: &'a [&'a str],
    pub sources: &'a [&'a str],
    pub graphs: &'a [&'a str],
}

/// Engine-owned session metadata. Ownership is immutable; explicit shares read only.
pub struct SessionAuthority {
    owner: ControllerId,
    readers: Vec<ControllerId>,
}
impl SessionAuthority {
    pub fn new(owner: ControllerId) -> Self {
        Self {
            owner,
            readers: Vec::new(),
        }
    }
    pub fn share_read(&mut self, reader: ControllerId) -> Result<(), InvalidScope> {
        if reader == self.owner || self.readers.contains(&reader) {
            return Ok(());
        }
        if self.readers.len() == MAX_CONTROLLERS {
            return Err(InvalidScope);
        }
        self.readers.push(reader);
        Ok(())
    }
    pub fn unshare(&mut self, reader: ControllerId) {
        self.readers.retain(|id| *id != reader);
    }
    pub(crate) fn visible(&self, id: ControllerId) -> bool {
        id == self.owner || self.readers.contains(&id)
    }
}

#[derive(Clone, Copy)]
pub enum Operation<'a> {
    /// Needs the `local_player` right, which allows none of the others.
    ReadLocalPlayer,
    ControlLocalPlayer,
    ReadEngine,
    ReadResources(Scope<'a>),
    CreateSession(Scope<'a>),
    ReadSession {
        authority: &'a SessionAuthority,
        scope: Scope<'a>,
    },
    WriteSession {
        authority: &'a SessionAuthority,
        scope: Scope<'a>,
    },
    ReadGraph {
        graph: &'a str,
        scope: Scope<'a>,
    },
    /// Full authority must be proven over all affected graph dependencies before
    /// invoking this check. Unknown effects or other live session ownership fail
    /// at the enclosing engine operation, not merely with an empty scope.
    WriteGraph {
        graph: &'a str,
        full_effect: Scope<'a>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Authorized {
    pub controller_id: ControllerId,
    pub permission: Permission,
}

#[derive(Debug)]
pub struct IssuedGrant {
    pub id: GrantId,
    pub secret: Secret,
}
#[derive(Debug)]
pub struct PairingReceipt {
    pub controller_id: ControllerId,
    pub access_token: Secret,
    pub expires_at_unix_seconds: u64,
    pub permission: Permission,
}

struct Pending {
    id: GrantId,
    digest: Hash,
    deadline: Instant,
    permission: Permission,
    acl: AccessList,
    /// Whether a browser may use it, or anything else.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    for_browser: bool,
    /// Only good until somebody is paired, whoever that is.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    only_first: bool,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    code_from: CodeFrom,
}
struct Consumed {
    digest: Hash,
    deadline: Instant,
}
struct Controller {
    id: ControllerId,
    grant: GrantId,
    digest: Hash,
    deadline: Instant,
    expires_at_unix_seconds: u64,
    permission: Permission,
    acl: AccessList,
    binding_revision: u64,
    /// Set if this belongs in the store, which needs exactly the
    /// `local_player` right.
    stored: Option<Stored>,
}
impl Controller {
    /// Only a stored one can be a browser.
    fn kind(&self) -> &Kind {
        let stored = self.stored.as_ref();
        stored.map_or(&Kind::Client, |stored| &stored.made_for.kind)
    }
}
/// The stored controllers that this process has removed and that a start could still find on
/// the disk. A service that starts again in it leaves them out, however the one before has
/// ended. IDs are never used again, so one goes from here for good once a complete save is
/// without it and that save is where the next start looks.
#[derive(Default)]
pub struct Removals(std::sync::Mutex<Vec<Removal>>);

struct Removal {
    id: ControllerId,
    /// Whether a complete save is without it. Where that save is, is another question.
    is_saved: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Removals {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<Removal>> {
        // A list of numbers cannot be half changed.
        let list = self.0.lock();
        list.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn add(&self, id: ControllerId) {
        self.list().push(Removal {
            id,
            is_saved: false,
        });
    }

    /// One that cannot be read is damage, and not for this to tell.
    fn has(&self, id: &str) -> bool {
        ControllerId::parse(id).is_ok_and(|id| self.list().iter().any(|gone| gone.id == id))
    }

    fn all(&self) -> Vec<ControllerId> {
        self.list().iter().map(|gone| gone.id).collect()
    }

    fn saved(&self, ids: &[ControllerId]) {
        for gone in self.list().iter_mut() {
            gone.is_saved |= ids.contains(&gone.id);
        }
    }

    fn has_saved(&self) -> bool {
        self.list().iter().any(|gone| gone.is_saved)
    }

    fn forget_saved(&self) {
        self.list().retain(|gone| !gone.is_saved);
    }
}

/// A stored controller that has no access any more.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Removed {
    controller: Controller,
    /// Whether a complete save is without it. Where that save is, is another question.
    is_saved: bool,
}
/// What only a stored controller has.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Stored {
    number: u32,
    name: Box<str>,
    paired_at: u64,
    made_for: MadeFor,
    claims: Option<Claim>,
    used: bool,
    /// The end that the disk certainly has. Later uses may not be there yet.
    saved_expiry: u64,
}
/// What the engine knows about a pairing by itself, and not from the client.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct MadeFor {
    pub kind: Kind,
    pub code_from: CodeFrom,
}

/// Decides how the token has to come, so a cookie never works as a bearer.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Client,
    /// The address of this engine at which it was paired. Its cookie is for that one.
    Browser { at: String },
}

impl Kind {
    /// Whether a token that was made for this may come in that way. Of a browser's address
    /// only the host counts: a cookie belongs to all ports of one, and the owner can move
    /// this engine from 8443 to 443.
    fn takes(&self, way: &Self) -> bool {
        match (self, way) {
            (Self::Client, Self::Client) => true,
            (Self::Browser { at }, Self::Browser { at: way }) => host_of(at) == host_of(way),
            _ => false,
        }
    }
}

/// `https://HOST` of `https://HOST:PORT`. The colons in an IPv6 address stand in brackets.
fn host_of(origin: &str) -> &str {
    match origin.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => origin,
    }
}

/// Who made the code that a client was paired with.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum CodeFrom {
    #[default]
    Engine,
    HomeAssistant,
    /// Another client, which may be gone. Never its number: after an older backup was
    /// restored, that can name another one.
    Client(ControllerId),
}

/// What a client says it is. Only to show: nothing may depend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Claim {
    App,
    HomeAssistant,
    Browser,
    Agent,
    Script,
    Other,
}

impl Claim {
    /// A newer client may use a word that this engine does not know.
    pub(crate) fn said(word: &str) -> Self {
        match word {
            "app" => Self::App,
            "home_assistant" => Self::HomeAssistant,
            "browser" => Self::Browser,
            "agent" => Self::Agent,
            "script" => Self::Script,
            _ => Self::Other,
        }
    }
}

/// What a client tells about itself when it pairs.
#[derive(Clone, Default)]
pub struct Introduction {
    name: Box<str>,
    claims: Option<Claim>,
}

impl Introduction {
    #[cfg(test)]
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Never refuses a name, because that could use up a code: it takes out what could
    /// break a line or reorder what the owner sees, and cuts it at a whole character.
    pub fn new(name: &str, claims: Option<Claim>) -> Self {
        let mut clean = String::new();
        for c in name.chars().filter(|c| !is_unsafe_in_name(*c)) {
            if clean.len() + c.len_utf8() > MAX_NAME {
                break;
            }
            clean.push(c);
        }
        // Joiners and fillers are part of some languages and signs, but alone they show
        // nothing.
        let blank = |c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '\u{200c}' | '\u{200d}' | '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}'
                )
        };
        Self {
            name: clean.trim_matches(blank).into(),
            claims,
        }
    }
}

/// Bytes in the name that a client gives itself, about 42 Japanese characters.
const MAX_NAME: usize = 128;

fn is_unsafe_in_name(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}' | '\u{200e}' | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                // These show nothing, so two names could look the same.
                | '\u{ad}' | '\u{180e}' | '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}'
        )
}

/// Everything fallible about a redemption, made before the grant is consumed.
struct Prepared {
    id: ControllerId,
    grant_digest: Hash,
    nonce_digest: Hash,
    key: Box<Zeroizing<Hash>>,
    access_token: Secret,
    verification: Hash,
    deadline: Instant,
    expires_at_unix_seconds: u64,
}
struct Recovery {
    grant_digest: Hash,
    nonce_digest: Hash,
    controller: ControllerId,
    deadline: Instant,
    binding_revision: u64,
    key: Option<Box<Zeroizing<Hash>>>,
}

/// Independent local state: no registration, entitlement, filesystem or network.
/// Drop/restart discards all credentials and receipts; IDs are random per issue.
/// The one exception, on Linux, is an authority that a `PairingStore` started:
/// the store saves and restores its `local_player` controllers.
pub struct LanAuthority {
    last: ClockSample,
    /// The accepted reading that gives the latest time once the running time
    /// since it is added. It need not be the highest one. With a store, time
    /// runs on from here even if the wall clock is behind, so that every
    /// lifetime ends.
    anchor: ClockSample,
    // Deletions may leave a hint too early, never too late. Only a due hint
    // needs rebuilding; the one-shot output timer tracks its own deadlines.
    next_record_expiry: Option<Instant>,
    next_controller_wall_expiry: Option<u64>,
    expired_binding: bool,
    #[cfg(test)]
    expiry_passes: usize,
    pending: Vec<Pending>,
    consumed: Vec<Consumed>,
    receipts: Vec<Recovery>,
    controllers: Vec<Controller>,
    /// Stored ones that were removed here, until a save without them is where the next
    /// start looks. They have no access. A restart before that brings them back.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    removed: Vec<Removed>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    removals: Arc<Removals>,
    /// Makes the grant that a browser's short code stands for. So neither the code nor
    /// that grant is kept, and the code alone says nothing about the grant.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    code_key: Zeroizing<Hash>,
    /// The present second of tries at such codes, and how many it had: from this
    /// computer, and from everywhere else.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    code_tries: [Option<(Instant, u32)>; 2],
    /// The same for each address in the network. Its seconds are not those above, so there
    /// can be up to twice as many addresses as tries in a second.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    address_tries: Vec<(IpAddr, Instant, u32)>,
    outputs: RefCell<OutputIndex>,
    /// The store that this authority belongs to, if any.
    store: Option<[u8; 16]>,
    /// The stored content may differ, for whatever reason. A save is due.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    unsaved: bool,
    /// The stored content may hold a controller that was removed here before
    /// its expiry. An expired one does not count: it cannot be used again.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    unsaved_removal: bool,
    /// The save that runs now is to make up for that.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    saving_removal: bool,
    /// When the save that runs now began.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    saving_since: Option<Instant>,
    /// Why the last save failed. A complete save clears it.
    #[cfg(target_os = "linux")]
    save_error: Option<StoreError>,
    /// The number for the next stored controller. A failed save uses one up.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    next_number: u32,
    /// Whether a client was ever paired here. Removing all of them does not change it,
    /// so a guest cannot be the first one afterwards. Only a new store begins again.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    ever_paired: bool,
    /// The save that runs now is to pair a device.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    saving_pairing: bool,
    /// The wall time in the last complete save.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    saved_wall: u64,
}

#[derive(Default)]
struct OutputIndex {
    closed: bool,
    slots: [Option<Output>; crate::session_control::MAX_SESSIONS],
    changed: Option<Arc<tokio::sync::Notify>>,
}

struct Output {
    fence: Weak<HandoffFence>,
    pending: Option<(ControllerId, u64, Instant)>,
    resource_deadline: Instant,
}

impl Output {
    fn deadline(&self) -> Instant {
        self.pending.map_or(self.resource_deadline, |(_, _, at)| {
            at.min(self.resource_deadline)
        })
    }
}

impl OutputIndex {
    fn wake_alarm(&self) {
        if let Some(wake) = &self.changed {
            wake.notify_one();
        }
    }

    fn filter(&mut self, mut retire: impl FnMut(&Output) -> bool) {
        let mut changed = false;
        for slot in &mut self.slots {
            let Some(output) = slot else {
                continue;
            };
            let Some(fence) = output.fence.upgrade() else {
                *slot = None;
                changed = true;
                continue;
            };
            if retire(output) {
                changed |= !fence.revoked();
                fence.revoke();
            }
            if fence.is_drained() {
                *slot = None;
                changed = true;
            }
        }
        if changed {
            self.wake_alarm();
        }
    }
}

fn deadline(now: ClockSample, seconds: u64) -> Result<Instant, PairingError> {
    now.monotonic
        .checked_add(Duration::from_secs(seconds))
        .ok_or(PairingError::Unavailable)
}

fn lower_expiry<T: Copy + Ord>(hint: &mut Option<T>, deadline: T) {
    *hint = Some(hint.map_or(deadline, |at| at.min(deadline)));
}

fn token(key: &Hash, grant: &Secret, nonce: &Secret, id: ControllerId) -> Secret {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("valid HMAC key length");
    // Fixed lengths make these tuple fields unambiguous; label separates domains.
    mac.update(b"cassist/local-pairing/v1/token\0");
    mac.update(&grant.0);
    mac.update(&nonce.0);
    mac.update(&id.0);
    let mut raw = Zeroizing::new(Hash::default());
    raw.copy_from_slice(&mac.finalize().into_bytes());
    Secret::from_raw(&raw)
}

// Fixed-size digest comparisons; scan all populated slots, not just the prefix
// ending at the first match. Only public state size affects this scan's length.
fn find_digest<'a>(values: impl Iterator<Item = &'a Hash>, digest: &Hash) -> Option<usize> {
    let mut found = Choice::from(0);
    // All tables are bounded well below u32::MAX.
    let mut index = 0u32;
    for (i, candidate) in values.enumerate() {
        let equal = candidate.ct_eq(digest);
        index = u32::conditional_select(&index, &(i as u32), equal);
        found |= equal;
    }
    bool::from(found).then_some(index as usize)
}

impl LanAuthority {
    pub fn start(now: ClockSample) -> Result<Self, PairingError> {
        if now.unix_seconds == 0 || now.unix_seconds > MAX_WIRE_INTEGER - CREDENTIAL_SECS {
            return Err(PairingError::Unavailable);
        }
        Ok(Self {
            last: now,
            anchor: now,
            next_record_expiry: None,
            next_controller_wall_expiry: None,
            expired_binding: false,
            #[cfg(test)]
            expiry_passes: 0,
            pending: Vec::with_capacity(MAX_GRANTS),
            consumed: Vec::with_capacity(MAX_CONSUMED),
            receipts: Vec::with_capacity(MAX_RECEIPTS),
            controllers: Vec::with_capacity(MAX_CONTROLLERS),
            removed: Vec::new(),
            removals: Arc::default(),
            code_key: random()?,
            code_tries: [None; 2],
            address_tries: Vec::new(),
            outputs: RefCell::default(),
            store: None,
            unsaved: false,
            unsaved_removal: false,
            saving_removal: false,
            saving_since: None,
            #[cfg(target_os = "linux")]
            save_error: None,
            next_number: 1,
            ever_paired: false,
            saving_pairing: false,
            saved_wall: 0,
        })
    }

    /// Expire records even when the control plane is otherwise idle. The engine
    /// should drive this from its control-plane timer (not the render path).
    pub fn maintain(&mut self, now: ClockSample) -> Result<(), PairingError> {
        self.observe_clock(now)?;
        self.expire_records_and_outputs();
        Ok(())
    }

    /// The periodic clock watchdog still observes every valid sample, even if
    /// no record is due. A true result means it ran the expiry pass.
    pub(crate) fn maintain_idle(&mut self, now: ClockSample) -> Result<bool, PairingError> {
        self.observe_clock(now)?;
        let due = self.records_due();
        if due {
            self.expire_records_and_outputs();
        }
        Ok(due)
    }

    fn observe_clock(&mut self, now: ClockSample) -> Result<(), PairingError> {
        if now.monotonic < self.last.monotonic
            || now.unix_seconds == 0
            || now.unix_seconds > MAX_WIRE_INTEGER
        {
            self.close_outputs();
            return Err(PairingError::Unavailable);
        }
        let mut unix_seconds = now.unix_seconds.max(self.last.unix_seconds);
        if self.store.is_some() {
            // Always the whole time since the anchor, rounded down once: many
            // small steps lose nothing and add nothing.
            let ran = now.monotonic.duration_since(self.anchor.monotonic);
            let expected = self.anchor.unix_seconds.saturating_add(ran.as_secs());
            // Not at equality: that would drop the part of a second since then.
            if now.unix_seconds > expected {
                self.anchor = now;
            }
            unix_seconds = unix_seconds.max(expected.min(MAX_WIRE_INTEGER));
        }
        self.last = ClockSample {
            monotonic: now.monotonic,
            unix_seconds,
        };
        Ok(())
    }

    /// How far the wall clock of this accepted sample is behind our time.
    fn gap(&self, now: ClockSample) -> u64 {
        self.last.unix_seconds.saturating_sub(now.unix_seconds)
    }

    /// Whether the clock is too far behind to start a new pairing.
    fn clock_behind(&self, now: ClockSample) -> bool {
        let limit = if self.store.is_some() {
            CREDENTIAL_SECS - MIN_CREDENTIAL_SECS
        } else {
            0
        };
        self.gap(now) > limit
    }

    fn records_due(&self) -> bool {
        self.next_record_expiry
            .is_some_and(|at| self.last.monotonic >= at)
            || self
                .next_controller_wall_expiry
                .is_some_and(|at| self.last.unix_seconds >= at)
    }

    fn expire_records_and_outputs(&mut self) {
        #[cfg(test)]
        {
            self.expiry_passes += 1;
        }
        let now = self.last;
        let rebuild = self.records_due();
        let mut next_record = None;
        let mut next_wall = None;
        let mut retain_deadline = |deadline| {
            let live = now.monotonic < deadline;
            if live && rebuild {
                lower_expiry(&mut next_record, deadline);
            }
            live
        };
        self.pending.retain(|grant| retain_deadline(grant.deadline));
        self.consumed
            .retain(|grant| retain_deadline(grant.deadline));
        self.receipts
            .retain(|receipt| retain_deadline(receipt.deadline));
        let before = self.controllers.len();
        self.controllers.retain(|controller| {
            let live = now.unix_seconds < controller.expires_at_unix_seconds
                && retain_deadline(controller.deadline);
            if live {
                if rebuild {
                    lower_expiry(&mut next_wall, controller.expires_at_unix_seconds);
                }
            } else {
                self.unsaved |= controller.stored.is_some();
                for receipt in &mut self.receipts {
                    if receipt.controller == controller.id {
                        receipt.key = None;
                    }
                }
            }
            live
        });
        if self.controllers.len() != before {
            self.expired_binding = true;
            // A code ends with the device that made it.
            let controllers = &self.controllers;
            self.pending.retain(|pending| match pending.code_from {
                CodeFrom::Client(maker) => controllers.iter().any(|c| c.id == maker),
                CodeFrom::Engine | CodeFrom::HomeAssistant => true,
            });
        }
        if rebuild {
            self.next_record_expiry = next_record;
            self.next_controller_wall_expiry = next_wall;
        }
        let controllers = &self.controllers;
        self.outputs.get_mut().filter(|output| {
            now.monotonic >= output.deadline()
                || output.pending.is_some_and(|(id, view, _)| {
                    !controllers
                        .iter()
                        .any(|c| c.id == id && c.binding_revision == view)
                })
        });
    }

    pub(crate) fn expired_binding(&self) -> bool {
        self.expired_binding
    }

    pub(crate) fn acknowledge_expired_bindings(&mut self) {
        self.expired_binding = false;
    }

    pub(crate) fn close_outputs(&mut self) {
        let outputs = self.outputs.get_mut();
        outputs.closed = true;
        outputs.filter(|_| true);
    }

    pub(crate) fn next_output_deadline(&mut self) -> Option<Instant> {
        let outputs = self.outputs.get_mut();
        outputs.filter(|_| false);
        outputs
            .slots
            .iter()
            .flatten()
            .filter_map(|o| (!o.fence.upgrade()?.revoked()).then_some(o.deadline()))
            .min()
    }

    pub(crate) fn set_output_notify(&mut self, changed: Arc<tokio::sync::Notify>) {
        self.outputs.get_mut().changed = Some(changed);
    }

    /// Exact resource-owner fence, not a controller selector. The receipt
    /// and canonical intent remain intact until the owner observes drain.
    #[allow(dead_code)] // called by the private engine resource owner, not LAN
    pub(crate) fn retire_output(&mut self, fence: &Arc<HandoffFence>) -> Option<bool> {
        let outputs = self.outputs.get_mut();
        let slot = outputs.slots.iter_mut().find(|slot| {
            slot.as_ref()
                .is_some_and(|o| std::ptr::eq(o.fence.as_ptr(), Arc::as_ptr(fence)))
        })?;
        let changed = !fence.revoked();
        let drained = fence.revoke();
        if drained {
            *slot = None;
        }
        if changed || drained {
            outputs.wake_alarm();
        }
        Some(drained)
    }

    /// Trusted administration only. The returned secret is for out-of-band
    /// delivery together with a separately authenticated origin and TLS pin.
    pub fn issue(
        &mut self,
        now: ClockSample,
        permission: Permission,
        acl: AccessList,
    ) -> Result<IssuedGrant, PairingError> {
        self.maintain(now)?;
        let secret = Secret::from_raw(&*random()?);
        let issued = self.add_pending(secret, permission, acl, false, CodeFrom::Engine)?;
        // Whoever sits at this computer goes first. A stolen device cannot block that.
        self.pending
            .retain(|pending| !matches!(pending.code_from, CodeFrom::Client(_)));
        Ok(issued)
    }

    /// The caller has just called `maintain`.
    fn add_pending(
        &mut self,
        secret: Secret,
        permission: Permission,
        acl: AccessList,
        for_browser: bool,
        code_from: CodeFrom,
    ) -> Result<IssuedGrant, PairingError> {
        if self.pending.len() == MAX_GRANTS {
            return Err(PairingError::Capacity);
        }
        let digest = secret.digest();
        let id = GrantId(*random()?);
        if find_digest(
            self.pending
                .iter()
                .map(|g| &g.digest)
                .chain(self.consumed.iter().map(|g| &g.digest))
                .chain(self.receipts.iter().map(|g| &g.grant_digest)),
            &digest,
        )
        .is_some()
            || self.pending.iter().any(|g| g.id == id)
            || self.controllers.iter().any(|g| g.grant == id)
        {
            return Err(PairingError::Unavailable);
        }
        let deadline = deadline(self.last, GRANT_SECS)?;
        lower_expiry(&mut self.next_record_expiry, deadline);
        self.pending.push(Pending {
            id,
            digest,
            deadline,
            permission,
            acl,
            for_browser,
            only_first: false,
            code_from,
        });
        Ok(IssuedGrant { id, secret })
    }

    /// Only a verified transport handler may call this. Reserve all capacity
    /// and prepare entropy, deadlines and receipt before consuming the grant.
    /// Recovery is half-open: [first commit, first commit + 60 seconds).
    pub fn redeem(
        &mut self,
        now: ClockSample,
        grant: &Secret,
        nonce: &Secret,
    ) -> Result<PairingReceipt, PairingError> {
        self.maintain(now)?;
        let digest = grant.digest();
        if let Some(receipt) = self.replay(&digest, grant, nonce)? {
            return Ok(receipt);
        }
        let index = self.pending_index(&digest, false)?;
        if self.clock_behind(now) {
            return Err(PairingError::Unavailable);
        }
        if self.store.is_some() && self.pending[index].acl.local_player {
            // Only `PairingStore::redeem` can save this controller first.
            return Err(PairingError::Unavailable);
        }
        let prepared = self.prepare(now, digest, grant, nonce)?;
        self.commit(now, index, prepared, None)
    }

    /// Nobody outside knows the grant of a browser's code. The kind is checked all the
    /// same, as it decides how the token has to come later.
    fn pending_index(&self, digest: &Hash, for_browser: bool) -> Result<usize, PairingError> {
        find_digest(self.pending.iter().map(|g| &g.digest), digest)
            .filter(|index| self.pending[*index].for_browser == for_browser)
            .ok_or(PairingError::InvalidGrant)
    }

    /// Whether nobody has used this grant yet.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn is_waiting(&self, grant: &Secret, for_browser: bool) -> bool {
        self.pending_index(&grant.digest(), for_browser).is_ok()
    }

    /// The same credential again, if this grant was redeemed with this nonce
    /// and its receipt is still valid.
    fn replay(
        &self,
        digest: &Hash,
        grant: &Secret,
        nonce: &Secret,
    ) -> Result<Option<PairingReceipt>, PairingError> {
        let Some(index) = find_digest(self.receipts.iter().map(|r| &r.grant_digest), digest) else {
            return Ok(None);
        };
        let receipt = &self.receipts[index];
        if !bool::from(receipt.nonce_digest.ct_eq(&nonce.digest())) {
            return Err(PairingError::InvalidGrant);
        }
        let key = receipt.key.as_ref().ok_or(PairingError::InvalidGrant)?;
        let controller = self
            .controllers
            .iter()
            .find(|c| c.id == receipt.controller && c.binding_revision == receipt.binding_revision)
            .ok_or(PairingError::InvalidGrant)?;
        let access_token = token(key, grant, nonce, controller.id);
        if !bool::from(controller.digest.ct_eq(&access_token.digest())) {
            return Err(PairingError::InvalidGrant);
        }
        Ok(Some(PairingReceipt {
            controller_id: controller.id,
            access_token,
            expires_at_unix_seconds: controller.expires_at_unix_seconds,
            permission: controller.permission,
        }))
    }

    fn has_room(&self) -> Result<(), PairingError> {
        if self.receipts.len() == MAX_RECEIPTS
            || self.controllers.len() == MAX_CONTROLLERS
            || self.consumed.len() == MAX_CONSUMED
        {
            return Err(PairingError::Capacity);
        }
        Ok(())
    }

    fn is_unique(&self, id: ControllerId, verification: &Hash) -> Result<(), PairingError> {
        if self.controllers.iter().any(|c| c.id == id)
            || self.receipts.iter().any(|r| r.controller == id)
            || find_digest(self.controllers.iter().map(|c| &c.digest), verification).is_some()
        {
            return Err(PairingError::Unavailable);
        }
        Ok(())
    }

    /// The expiry counts from the wall clock of this accepted sample, as that is
    /// what a client compares it with. Our own time may be ahead, and still
    /// ends the life at that expiry. So the gap shortens the life here.
    fn prepare(
        &self,
        now: ClockSample,
        grant_digest: Hash,
        grant: &Secret,
        nonce: &Secret,
    ) -> Result<Prepared, PairingError> {
        self.has_room()?;
        let life = CREDENTIAL_SECS
            .checked_sub(self.gap(now))
            .ok_or(PairingError::Unavailable)?;
        let id = ControllerId(*random()?);
        let mut key = Box::new(Zeroizing::new(Hash::default()));
        getrandom::fill(key.as_mut().as_mut()).map_err(|_| PairingError::Unavailable)?;
        let access_token = token(&key, grant, nonce, id);
        let verification = access_token.digest();
        self.is_unique(id, &verification)?;
        Ok(Prepared {
            id,
            grant_digest,
            nonce_digest: nonce.digest(),
            key,
            access_token,
            verification,
            deadline: deadline(now, life)?,
            expires_at_unix_seconds: now
                .unix_seconds
                .checked_add(CREDENTIAL_SECS)
                .filter(|expiry| *expiry <= MAX_WIRE_INTEGER)
                .ok_or(PairingError::Unavailable)?,
        })
    }

    /// Consume the pending grant at `index`. An error changes nothing. Room is
    /// checked again: a save may have run since `prepare`, without the lock.
    fn commit(
        &mut self,
        now: ClockSample,
        index: usize,
        prepared: Prepared,
        stored: Option<Stored>,
    ) -> Result<PairingReceipt, PairingError> {
        self.has_room()?;
        self.is_unique(prepared.id, &prepared.verification)?;
        let receipt_deadline = deadline(now, RECOVERY_SECS)?;
        let pending = self.pending.swap_remove(index);
        lower_expiry(
            &mut self.next_record_expiry,
            pending
                .deadline
                .min(prepared.deadline)
                .min(receipt_deadline),
        );
        lower_expiry(
            &mut self.next_controller_wall_expiry,
            prepared.expires_at_unix_seconds,
        );
        self.consumed.push(Consumed {
            digest: prepared.grant_digest,
            deadline: pending.deadline,
        });
        self.controllers.push(Controller {
            id: prepared.id,
            grant: pending.id,
            digest: prepared.verification,
            deadline: prepared.deadline,
            expires_at_unix_seconds: prepared.expires_at_unix_seconds,
            permission: pending.permission,
            acl: pending.acl,
            binding_revision: 0,
            stored,
        });
        self.receipts.push(Recovery {
            grant_digest: prepared.grant_digest,
            nonce_digest: prepared.nonce_digest,
            controller: prepared.id,
            deadline: receipt_deadline,
            binding_revision: 0,
            key: Some(prepared.key),
        });
        Ok(PairingReceipt {
            controller_id: prepared.id,
            access_token: prepared.access_token,
            expires_at_unix_seconds: prepared.expires_at_unix_seconds,
            permission: pending.permission,
        })
    }

    /// Trusted admin revocation also reaches a controller created by a lost
    /// response, even after its receipt and consumed marker have expired.
    pub fn revoke_grant(&mut self, now: ClockSample, id: GrantId) -> bool {
        let revoked = self.revoke_grant_immediately(id);
        let _ = self.maintain(now);
        revoked
    }

    // A bad wall clock must not prevent trusted local revocation.
    pub(crate) fn revoke_grant_immediately(&mut self, id: GrantId) -> bool {
        let before = self.pending.len();
        self.pending.retain(|grant| grant.id != id);
        let pending = before != self.pending.len();
        let controller = self
            .controllers
            .iter()
            .find(|c| c.grant == id)
            .map(|c| c.id);
        let revoked =
            controller.is_some_and(|controller| self.revoke_controller_immediately(controller));
        pending || revoked
    }

    pub fn revoke_controller(&mut self, now: ClockSample, id: ControllerId) -> bool {
        let revoked = self.revoke_controller_immediately(id);
        let _ = self.maintain(now);
        revoked
    }

    pub(crate) fn revoke_controller_immediately(&mut self, id: ControllerId) -> bool {
        self.outputs
            .get_mut()
            .filter(|output| output.pending.is_some_and(|(owner, _, _)| owner == id));
        for receipt in &mut self.receipts {
            if receipt.controller == id {
                receipt.key = None;
            }
        }
        // A code ends with the device that made it.
        self.pending
            .retain(|pending| pending.code_from != CodeFrom::Client(id));
        let Some(index) = self.controllers.iter().position(|c| c.id == id) else {
            return false;
        };
        let controller = self.controllers.remove(index);
        if controller.stored.is_some() {
            self.removals.add(id);
            self.unsaved = true;
            self.unsaved_removal = true;
            self.removed.push(Removed {
                controller,
                is_saved: false,
            });
        }
        true
    }

    /// Changes are sticky for recovery: even restoring the original ACL must
    /// never re-enable an invalidated receipt. Current bearers see current ACLs.
    pub fn replace_binding(
        &mut self,
        now: ClockSample,
        id: ControllerId,
        permission: Permission,
        acl: AccessList,
    ) -> Result<(), AccessError> {
        self.maintain(now).map_err(|_| AccessError::Unavailable)?;
        let c = self
            .controllers
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or(AccessError::NotFound)?;
        if c.permission != permission || c.acl != acl {
            if c.stored.is_some() || (self.store.is_some() && acl.local_player) {
                // The change would not survive a restart. Revoke and pair again.
                return Err(AccessError::Forbidden);
            }
            c.binding_revision = c
                .binding_revision
                .checked_add(1)
                .ok_or(AccessError::Forbidden)?;
            c.permission = permission;
            c.acl = acl;
            self.outputs
                .get_mut()
                .filter(|output| output.pending.is_some_and(|(owner, _, _)| owner == id));
            for receipt in &mut self.receipts {
                if receipt.controller == id {
                    receipt.key = None;
                }
            }
        }
        Ok(())
    }

    /// Always check current bearer, complete visibility, ownership, permission
    /// and graph authority before a read, write or disclosure of a replay result.
    pub fn authorize(
        &mut self,
        now: ClockSample,
        bearer: &Secret,
        operation: Operation<'_>,
    ) -> Result<Authorized, AccessError> {
        self.authenticate(now, bearer)?.authorize(operation)
    }

    /// Never accepts the cookie of a browser.
    pub(crate) fn authenticate(
        &mut self,
        now: ClockSample,
        bearer: &Secret,
    ) -> Result<Authenticated<'_>, AccessError> {
        self.authenticate_as(now, bearer, &Kind::Client)
    }

    /// `kind` says how the token came. One that was made for another way, or for
    /// another address, is as good as unknown, and its use does not count.
    pub(crate) fn authenticate_as(
        &mut self,
        now: ClockSample,
        token: &Secret,
        kind: &Kind,
    ) -> Result<Authenticated<'_>, AccessError> {
        self.maintain(now).map_err(|_| AccessError::Unavailable)?;
        let index = find_digest(self.controllers.iter().map(|c| &c.digest), &token.digest())
            .filter(|index| self.controllers[*index].kind().takes(kind))
            .ok_or(AccessError::Unauthenticated)?;
        self.renew(index);
        Ok(Authenticated(&self.controllers[index], &self.outputs))
    }

    /// Counts an open connection as a use, also one on which nothing happens. The
    /// caller has just called `maintain`, so a controller that has ended is gone.
    pub(crate) fn use_binding(&mut self, id: ControllerId, revision: u64) {
        let found = |c: &Controller| c.id == id && c.binding_revision == revision;
        if let Some(index) = self.controllers.iter().position(found) {
            self.renew(index);
        }
    }

    /// Counts by our own time, which never goes back. So a clock that is behind
    /// does not end a pairing in use. This never makes a life shorter. The expiry
    /// hints may now be too early, which they are allowed to be.
    fn renew(&mut self, index: usize) {
        let now = self.last;
        let controller = &mut self.controllers[index];
        if let Some(stored) = controller.stored.as_mut().filter(|stored| !stored.used) {
            // Once in its life, so it need not wait for the daily save.
            stored.used = true;
            self.unsaved = true;
        }
        let expiry = now.unix_seconds.saturating_add(CREDENTIAL_SECS);
        if expiry <= controller.expires_at_unix_seconds || expiry > MAX_WIRE_INTEGER {
            return;
        }
        let Ok(deadline) = deadline(now, CREDENTIAL_SECS) else {
            return;
        };
        controller.expires_at_unix_seconds = expiry;
        controller.deadline = deadline;
        #[cfg(target_os = "linux")]
        if let Some(stored) = &controller.stored {
            self.unsaved |= expiry.saturating_sub(stored.saved_expiry) >= USE_UNSAVED_SECS;
        }
    }

    pub(crate) fn binding_of(&self, id: ControllerId) -> Option<u64> {
        let mut controllers = self.controllers.iter();
        let found = controllers.find(|controller| controller.id == id);
        found.map(|controller| controller.binding_revision)
    }

    pub(crate) fn has_binding(&self, id: ControllerId, revision: u64) -> bool {
        self.controllers
            .iter()
            .any(|c| c.id == id && c.binding_revision == revision)
    }
}

#[cfg(target_os = "linux")]
mod durable {
    //! Keeps the `local_player` controllers of one authority in a `Store`.
    //!
    //! Lock order: the store lock, then the authority lock. Only the store lock
    //! is held during disk I/O. Each snapshot is taken with both held, so saves
    //! happen in snapshot order.

    use super::{
        persist::{self, Identity, Loaded, Record, Store, MAX_RECORDS},
        *,
    };
    use std::{
        os::fd::OwnedFd,
        sync::{Mutex, MutexGuard},
    };

    /// Player controllers that can be stored at once.
    pub const MAX_PAIRINGS: usize = MAX_RECORDS;

    const YEAR_SECS: u64 = 366 * 24 * 60 * 60;
    /// No player was off for longer than this: its clock is wrong.
    const MAX_CLOCK_AHEAD_SECS: u64 = 10 * YEAR_SECS;
    /// A stored time this far ahead came from a wrong clock.
    const MAX_CLOCK_BEHIND_SECS: u64 = YEAR_SECS;
    /// How old the stored time may get while nothing else needs a save.
    const SAVE_TIME_SECS: u64 = 24 * 60 * 60;
    /// The same while only the stored time shows how long the player ran.
    const SAVE_TIME_BEHIND_SECS: u64 = 60 * 60;
    /// A clock behind by no more than this was only corrected a little.
    const SMALL_GAP_SECS: u64 = 60 * 60;
    /// 2026-01-01. A clock before this was never set, as on a machine without
    /// a battery-backed clock, and proves nothing about the stored time.
    const CLOCK_WAS_SET: u64 = 1_767_225_600;

    /// Why the store could not be opened or saved.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct StoreError(Failure);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Failure {
        Store(persist::Error),
        Authority,
        ClockAhead,
        StoredClockAhead,
        OtherRight,
    }

    impl StoreError {
        /// A stable name without private values, for logs and messages.
        pub fn category(&self) -> &'static str {
            match &self.0 {
                Failure::Store(error) => error.category(),
                Failure::Authority => "pairing_authority_unavailable",
                // Correct the system clock. Only if it is right, reset.
                Failure::ClockAhead => "pairing_clock_ahead",
                // The clock was once far ahead, and that time was stored. If
                // the clock is right now, `PairingStore::reset` is the way out.
                Failure::StoredClockAhead => "pairing_stored_clock_ahead",
                Failure::OtherRight => "pairing_right_not_storable",
            }
        }

        /// Whether the content on the disk is certainly the one from before.
        pub(crate) fn left_the_old(&self) -> bool {
            matches!(self.0, Failure::Store(error) if is_old(error))
        }

        /// What a save on a full disk reports.
        #[cfg(test)]
        pub(crate) fn synthetic_no_space() -> Self {
            Self(Failure::Store(persist::Error::Save {
                cause: persist::Cause::NoSpace,
                durable: persist::Durable::Old,
            }))
        }

        /// Whether freeing disk space may help. The category cannot say so
        /// while it is also unknown what the disk holds.
        pub fn no_space(&self) -> bool {
            matches!(
                self.0,
                Failure::Store(persist::Error::Save {
                    cause: persist::Cause::NoSpace,
                    ..
                })
            )
        }
    }

    impl fmt::Display for StoreError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.category())
        }
    }
    impl std::error::Error for StoreError {}
    impl From<persist::Error> for StoreError {
        fn from(error: persist::Error) -> Self {
            Self(Failure::Store(error))
        }
    }
    impl From<PairingError> for StoreError {
        fn from(_: PairingError) -> Self {
            Self(Failure::Authority)
        }
    }

    /// What this module needs from `Store`, so that tests can fail or pause it.
    pub(super) trait Disk: Send {
        fn save(
            &mut self,
            records: &[Record],
            wall: u64,
            next_number: u32,
            ever_paired: bool,
        ) -> Result<(), persist::Error>;
        fn is_directory(&self, dir: &OwnedFd) -> Result<bool, persist::Error>;
    }
    impl Disk for Store {
        fn save(
            &mut self,
            records: &[Record],
            wall: u64,
            next_number: u32,
            ever_paired: bool,
        ) -> Result<(), persist::Error> {
            Store::save(self, records, wall, next_number, ever_paired)
        }
        fn is_directory(&self, dir: &OwnedFd) -> Result<bool, persist::Error> {
            Store::is_directory(self, dir)
        }
    }

    /// Why a redemption returned no credential. The failed call consumed no
    /// grant and gave nobody a token. An earlier call may have done both, if
    /// this one repeats a redeemed grant, for example with another nonce.
    ///
    /// Only `InvalidGrant` is about the request. For `NotSaved`, `ClockBehind`
    /// and `Unavailable`, answer 503, never 401: the client should try again.
    /// Answer `Capacity` like a rate limit, with 429 and `Retry-After`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RedeemError {
        Pairing(PairingError),
        /// Unavailable, because the new controller could not be saved.
        NotSaved(StoreError),
        /// The browser has a greater right than this code gives. The code is still
        /// good.
        WouldShrink,
        /// All 32 stored places are taken. Only an expiry or a revocation
        /// helps. Answer it like `Capacity`.
        NoPlace,
        /// The clock is over 83 days behind our time, so that a new pairing
        /// would last less than 7 days. Correct the clock. If it is right,
        /// reset. In 1970, after a start without a clock battery, a reset does not
        /// help: the new pairings end as soon as the clock is corrected.
        ClockBehind,
    }
    impl RedeemError {
        /// A stable name without private values, for logs and messages.
        pub fn category(&self) -> &'static str {
            match self {
                Self::Pairing(PairingError::InvalidGrant) => "pairing_invalid_grant",
                Self::Pairing(PairingError::Capacity) => "pairing_capacity",
                Self::Pairing(PairingError::Unavailable) => "pairing_authority_unavailable",
                Self::NotSaved(error) => error.category(),
                Self::WouldShrink => "pairing_would_shrink",
                Self::NoPlace => "pairing_no_place",
                Self::ClockBehind => "pairing_clock_behind",
            }
        }
    }
    impl From<PairingError> for RedeemError {
        fn from(error: PairingError) -> Self {
            Self::Pairing(error)
        }
    }
    impl From<StoreError> for RedeemError {
        fn from(error: StoreError) -> Self {
            Self::NotSaved(error)
        }
    }

    /// A revocation that is in effect now.
    #[must_use]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Revocation {
        /// Whether there was a grant or controller to revoke.
        pub found: bool,
        /// After an error, a restart may bring the controller back. Repeating
        /// the revocation saves again, even if `found` is then false.
        pub saved: Result<(), StoreError>,
    }

    /// One stored controller, for the owner's list. Holds no secret.
    #[derive(Clone, PartialEq, Eq)]
    pub struct PairedController {
        /// The short ID for the owner. It never changes, and no other controller
        /// gets it for as long as the store keeps its content. Numbers start
        /// again from an earlier point after a reset, if the file was deleted,
        /// in a new or empty directory, and if an older copy was restored.
        pub number: u32,
        /// What the client calls itself, cleaned. Only to show. Can be empty.
        pub name: String,
        pub controller_id: ControllerId,
        /// Revokes this controller, also after a restart.
        pub grant_id: GrantId,
        pub permission: Permission,
        pub made_for: MadeFor,
        pub claims: Option<Claim>,
        pub used: bool,
        /// The wall clock when it was paired, so wrong if that clock was.
        pub paired_at_unix_seconds: u64,
        pub expires_at_unix_seconds: u64,
    }

    impl fmt::Debug for PairedController {
        /// Without the name, which can be personal.
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("PairedController")
                .field("number", &self.number)
                .field("name", &"[REDACTED]")
                .field("controller_id", &self.controller_id)
                .field("grant_id", &self.grant_id)
                .field("permission", &self.permission)
                .field("paired_at_unix_seconds", &self.paired_at_unix_seconds)
                .field("expires_at_unix_seconds", &self.expires_at_unix_seconds)
                .finish()
        }
    }

    /// The code that a person types into a browser. A secret until it is used or ends.
    pub struct BrowserCode {
        /// Revokes it, and the pairing from it.
        pub id: GrantId,
        /// As `XXXX-XXXX`.
        pub code: Zeroizing<String>,
    }

    /// Why no browser code was made. Nothing has changed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum CodeRefused {
        /// It was wanted only for the first pairing ever, and there was one.
        NotFirst,
        /// It was wanted only for the first pairing ever, and one is being saved now. In
        /// a moment it is known whether that was the first one.
        Saving,
        Pairing(PairingError),
    }
    impl From<PairingError> for CodeRefused {
        fn from(error: PairingError) -> Self {
            Self::Pairing(error)
        }
    }

    pub enum DeviceCode {
        Browser(BrowserCode),
        /// Goes into the long code, with the address and the key.
        Client(IssuedGrant),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum DeviceCodeRefused {
        /// The maker may not do that, or not any more.
        Forbidden,
        /// A code of somebody else waits.
        Waiting,
        Pairing(PairingError),
    }
    impl From<PairingError> for DeviceCodeRefused {
        fn from(error: PairingError) -> Self {
            Self::Pairing(error)
        }
    }

    /// Why the page for administrators in Home Assistant offers a code.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AccessReason {
        /// Nobody was ever paired.
        First,
        /// Anything else, such as a lost device.
        Lost,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AccessState {
        pub reason: AccessReason,
        /// Which code, and for how long. `None` as soon as it is used.
        pub living: Option<(GrantId, Duration)>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AccessRefused {
        /// Another reason holds than the one that the person saw.
        Changed,
        /// A code lives that must not be ended.
        Living,
        /// As `CodeRefused::Saving`.
        Saving,
        Pairing(PairingError),
    }
    impl From<PairingError> for AccessRefused {
        fn from(error: PairingError) -> Self {
            Self::Pairing(error)
        }
    }

    /// Who types a browser code.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Typist {
        /// Somebody at this computer. Nobody in the network can use up these tries.
        Here,
        /// The address, if it is known.
        Network(Option<IpAddr>),
    }

    /// What a browser code is used for, besides the code itself.
    #[derive(Clone)]
    pub struct BrowserAt {
        /// The address at which the browser is, as `https://HOST:PORT`.
        pub at: String,
        /// The pairing that it has there already, and that ends with this one.
        pub replaces: Option<ControllerId>,
    }

    /// 32 characters that are hard to confuse: no 0, 1, I and O.
    const CODE_LETTERS: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    const CODE_LENGTH: usize = 8;
    /// Over all connections from the network, and as many again from this computer. With
    /// 40 random bits and five minutes, somebody who tries all the time finds a code once
    /// in about 114 million of them, or 57 million with both. So wrong tries do not end a
    /// code, or any device at home could stop every pairing.
    pub const CODE_TRIES_PER_SECOND: u32 = 32;
    /// Of these, for one address in the network. Far more than a person types.
    pub const CODE_TRIES_PER_ADDRESS: u32 = 4;

    impl LanAuthority {
        /// Whether a client was ever paired here, also if it is gone.
        pub fn ever_paired(&self) -> bool {
            self.ever_paired
        }

        /// Why somebody at the page in Home Assistant would want a code, and how long
        /// one still lives that this page must not end. A code that a device made does
        /// not count: otherwise a stolen device could keep one waiting for ever.
        pub fn access(&mut self, now: ClockSample) -> Result<AccessState, PairingError> {
            self.maintain(now)?;
            if self.store.is_none() {
                return Err(PairingError::Unavailable);
            }
            let kept = |pending: &&Pending| {
                pending.for_browser && !matches!(pending.code_from, CodeFrom::Client(_))
            };
            let living = self.pending.iter().find(kept);
            Ok(AccessState {
                reason: if self.ever_paired {
                    AccessReason::Lost
                } else {
                    AccessReason::First
                },
                living: living.map(|code| (code.id, code.deadline.duration_since(now.monotonic))),
            })
        }

        /// The code that this page shows, with the right to set up. `reason` is what the
        /// person saw there.
        pub fn issue_access_code(
            &mut self,
            now: ClockSample,
            reason: AccessReason,
        ) -> Result<BrowserCode, AccessRefused> {
            let access = self.access(now)?;
            if access.reason != reason {
                return Err(AccessRefused::Changed);
            }
            if access.living.is_some() {
                return Err(AccessRefused::Living);
            }
            let from = CodeFrom::HomeAssistant;
            let only_first = reason == AccessReason::First;
            self.issue_browser_code(now, Permission::Setup, from, only_first)
                .map_err(|refused| match refused {
                    CodeRefused::NotFirst => AccessRefused::Changed,
                    CodeRefused::Saving => AccessRefused::Saving,
                    CodeRefused::Pairing(error) => AccessRefused::Pairing(error),
                })
        }

        /// Makes a code for a device with the right to set up, which `maker` must still be
        /// in this step. It never gives that right on, and ends with its maker. Only one
        /// code waits then: a new one ends the maker's own, and somebody else's stays.
        pub fn issue_device_code(
            &mut self,
            now: ClockSample,
            maker: ControllerId,
            permission: Permission,
            for_browser: bool,
        ) -> Result<DeviceCode, DeviceCodeRefused> {
            self.maintain(now)?;
            let mut controllers = self.controllers.iter();
            let maker_is = controllers.find(|c| c.id == maker && c.stored.is_some());
            if maker_is.is_none_or(|c| c.permission < Permission::Setup) {
                return Err(DeviceCodeRefused::Forbidden);
            }
            if permission > Permission::Control {
                return Err(DeviceCodeRefused::Forbidden);
            }
            let from = CodeFrom::Client(maker);
            if self.pending.iter().any(|pending| pending.code_from != from) {
                return Err(DeviceCodeRefused::Waiting);
            }
            if for_browser {
                let code = self.issue_browser_code(now, permission, from, false);
                return match code {
                    Ok(code) => {
                        let id = code.id;
                        self.pending.retain(|pending| pending.id == id);
                        Ok(DeviceCode::Browser(code))
                    }
                    Err(CodeRefused::Pairing(error)) => Err(error.into()),
                    Err(CodeRefused::NotFirst | CodeRefused::Saving) => {
                        Err(PairingError::Unavailable.into())
                    }
                };
            }
            let secret = Secret::from_raw(&*random()?);
            self.pending.clear();
            let acl = AccessList::for_local_player();
            let grant = self.add_pending(secret, permission, acl, false, from)?;
            Ok(DeviceCode::Client(grant))
        }

        /// Ends the code that this device made, if it still waits.
        pub fn cancel_device_code(&mut self, maker: ControllerId) -> bool {
            let before = self.pending.len();
            self.pending
                .retain(|pending| pending.code_from != CodeFrom::Client(maker));
            before != self.pending.len()
        }

        /// The device behind this token, also if it was removed but not on the disk.
        pub(crate) fn removed_with(&self, token: &Secret, kind: &Kind) -> Option<ControllerId> {
            let digests = self
                .removed
                .iter()
                .map(|removed| &removed.controller.digest);
            let index = find_digest(digests, &token.digest())?;
            Some(&self.removed[index].controller)
                .filter(|controller| controller.kind().takes(kind))
                .map(|controller| controller.id)
        }

        /// Makes a code for one browser, and ends the browser code before it. With
        /// `only_first`, only if this store never had a pairing, checked in the same
        /// step.
        pub fn issue_browser_code(
            &mut self,
            now: ClockSample,
            permission: Permission,
            code_from: CodeFrom,
            only_first: bool,
        ) -> Result<BrowserCode, CodeRefused> {
            self.maintain(now)?;
            if self.store.is_none() {
                return Err(PairingError::Unavailable.into());
            }
            if only_first && self.ever_paired {
                return Err(CodeRefused::NotFirst);
            }
            if only_first && self.saving_pairing {
                return Err(CodeRefused::Saving);
            }
            // Refused before the earlier code ends.
            if self.pending.iter().filter(|p| !p.for_browser).count() == MAX_GRANTS {
                return Err(PairingError::Capacity.into());
            }
            let raw = random::<CODE_LENGTH>()?;
            // 32 divides 256, so each character is equally likely.
            let letters = raw.map(|byte| CODE_LETTERS[usize::from(byte % 32)]);
            let letters = Zeroizing::new(letters);
            let grant = self.code_grant(&letters);
            self.pending.retain(|pending| !pending.for_browser);
            let acl = AccessList::for_local_player();
            let issued = self.add_pending(grant, permission, acl, true, code_from)?;
            if !matches!(code_from, CodeFrom::Client(_)) {
                self.pending
                    .retain(|pending| !matches!(pending.code_from, CodeFrom::Client(_)));
            }
            if let Some(pending) = self.pending.last_mut() {
                pending.only_first = only_first;
            }
            let mut code = Zeroizing::new(String::with_capacity(CODE_LENGTH + 1));
            for (index, letter) in letters.iter().enumerate() {
                if index == CODE_LENGTH / 2 {
                    code.push('-');
                }
                code.push(char::from(*letter));
            }
            Ok(BrowserCode {
                id: issued.id,
                code,
            })
        }

        fn code_grant(&self, letters: &[u8; CODE_LENGTH]) -> Secret {
            let mut mac = Hmac::<Sha256>::new_from_slice(self.code_key.as_ref())
                .expect("valid HMAC key length");
            mac.update(b"cassist/local-pairing/v1/browser-code\0");
            mac.update(letters);
            let mut raw = Zeroizing::new(Hash::default());
            raw.copy_from_slice(&mac.finalize().into_bytes());
            Secret::from_raw(&raw)
        }

        /// Counts one try, and gives the grant that the typed code stands for. Whether
        /// there is such a grant shows only when it is redeemed, so everything that is
        /// wrong with a code ends in the same place.
        pub fn try_browser_code(
            &mut self,
            now: ClockSample,
            typist: Typist,
            typed: &str,
        ) -> Result<Secret, PairingError> {
            self.maintain(now)?;
            let second = Duration::from_secs(1);
            let (group, address) = match typist {
                Typist::Here => (0, None),
                Typist::Network(address) => (1, address.map(|address| address.to_canonical())),
            };
            self.address_tries
                .retain(|(_, began, _)| now.monotonic.duration_since(*began) < second);
            let own = self
                .address_tries
                .iter()
                .position(|(who, ..)| Some(*who) == address);
            // One guest cannot use up the tries of all others.
            if own.is_some_and(|own| self.address_tries[own].2 == CODE_TRIES_PER_ADDRESS) {
                return Err(PairingError::Capacity);
            }
            let tries = match &mut self.code_tries[group] {
                Some((began, tries)) if now.monotonic.duration_since(*began) < second => tries,
                tries => &mut tries.insert((now.monotonic, 0)).1,
            };
            if *tries == CODE_TRIES_PER_SECOND {
                return Err(PairingError::Capacity);
            }
            *tries += 1;
            match (own, address) {
                (Some(own), _) => self.address_tries[own].2 += 1,
                (None, Some(address)) => self.address_tries.push((address, now.monotonic, 1)),
                (None, None) => {}
            }
            let grant = self.typed_grant(typed);
            grant.ok_or(PairingError::InvalidGrant)
        }

        /// The grant that a typed code stands for, whether or not there is one.
        fn typed_grant(&self, typed: &str) -> Option<Secret> {
            let mut letters = Zeroizing::new([0; CODE_LENGTH]);
            let mut length = 0;
            for byte in typed.bytes().filter(|byte| !matches!(byte, b' ' | b'-')) {
                let letter = byte.to_ascii_uppercase();
                let place = letters.get_mut(length)?;
                if !CODE_LETTERS.contains(&letter) {
                    return None;
                }
                *place = letter;
                length += 1;
            }
            (length == CODE_LENGTH).then(|| self.code_grant(&letters))
        }

        /// The pairing that this code and nonce made within the last minute, for a browser
        /// whose answer was lost. It is no try and has no limit, so a browser that has used
        /// up its tries still gets its answer. Without the nonce, 256 random bits that only
        /// the browser knows, nobody learns here whether the code is right, nor that it was
        /// not even looked at.
        pub(crate) fn lost_answer(
            &mut self,
            now: ClockSample,
            typed: &str,
            nonce: &Secret,
            kind: &Kind,
        ) -> Result<Option<PairingReceipt>, PairingError> {
            self.maintain(now)?;
            let nonces = self.receipts.iter().map(|receipt| &receipt.nonce_digest);
            if find_digest(nonces, &nonce.digest()).is_none() {
                return Ok(None);
            }
            let Some(grant) = self.typed_grant(typed) else {
                return Ok(None);
            };
            // Anything else ends as an ordinary try, with its limit.
            Ok(self.repeated(&grant, nonce, kind).unwrap_or(None))
        }

        /// The pairing again that this grant and nonce made within the last minute, for
        /// a browser whose answer was lost. `None` if the grant can still be used.
        pub(crate) fn repeated(
            &self,
            grant: &Secret,
            nonce: &Secret,
            kind: &Kind,
        ) -> Result<Option<PairingReceipt>, PairingError> {
            let digest = grant.digest();
            let Some(receipt) = self.replay(&digest, grant, nonce)? else {
                return self.pending_index(&digest, true).map(|_| None);
            };
            let mut controllers = self.controllers.iter();
            let made = controllers.find(|controller| controller.id == receipt.controller_id);
            if made.is_none_or(|made| !made.kind().takes(kind)) {
                return Err(PairingError::InvalidGrant);
            }
            Ok(Some(receipt))
        }

        /// The pairing that this browser has now, if it is still there. The code must
        /// not take a right away from it.
        fn replaced(
            &self,
            index: usize,
            browser: Option<&BrowserAt>,
        ) -> Result<Option<ControllerId>, RedeemError> {
            let Some(id) = browser.and_then(|browser| browser.replaces) else {
                return Ok(None);
            };
            let mut controllers = self.controllers.iter();
            let Some(present) = controllers.find(|controller| controller.id == id) else {
                return Ok(None);
            };
            if present.permission > self.pending[index].permission {
                return Err(RedeemError::WouldShrink);
            }
            Ok(Some(id))
        }
    }

    struct Snapshot {
        records: Vec<Record>,
        wall: u64,
        next_number: u32,
        ever_paired: bool,
        /// All of `Removals`. It is without them.
        removed: Vec<ControllerId>,
        /// `LanAuthority::unsaved` before this snapshot.
        unsaved: bool,
        /// `LanAuthority::unsaved_removal` before this snapshot.
        unsaved_removal: bool,
    }

    impl Snapshot {
        /// Only with the store lock held, or an older one could be saved last.
        fn take(authority: &mut LanAuthority) -> Result<Self, StoreError> {
            let records = records(authority)?;
            // From here, a removal during the save sets it again.
            let unsaved = std::mem::take(&mut authority.unsaved);
            let unsaved_removal = std::mem::take(&mut authority.unsaved_removal);
            authority.saving_removal = unsaved_removal;
            authority.saving_since = Some(Instant::now());
            Ok(Self {
                records,
                wall: authority.last.unix_seconds,
                next_number: authority.next_number,
                ever_paired: authority.ever_paired,
                removed: authority.removals.all(),
                unsaved,
                unsaved_removal,
            })
        }

        fn save(&self, disk: &mut dyn Disk) -> Result<(), persist::Error> {
            disk.save(&self.records, self.wall, self.next_number, self.ever_paired)
        }

        fn settle(&self, authority: &mut LanAuthority, result: Result<(), persist::Error>) {
            authority.saving_removal = false;
            authority.saving_since = None;
            authority.save_error = result.err().map(StoreError::from);
            match result {
                Ok(()) => {
                    authority.saved_wall = self.wall;
                    // Not those that were removed meanwhile.
                    authority.removals.saved(&self.removed);
                    for removed in &mut authority.removed {
                        removed.is_saved |= self.removed.contains(&removed.controller.id);
                    }
                    for record in &self.records {
                        let mut stored = authority.controllers.iter_mut();
                        let stored = stored
                            .find_map(|c| c.stored.as_mut().filter(|s| s.number == record.number));
                        if let Some(stored) = stored {
                            stored.saved_expiry = record.expires_at;
                        }
                    }
                }
                Err(error) => {
                    authority.unsaved |= self.unsaved || !is_old(error);
                    authority.unsaved_removal |= self.unsaved_removal;
                }
            }
        }
    }

    /// Whether a failed save certainly left the previous content.
    fn is_old(error: persist::Error) -> bool {
        matches!(
            error,
            persist::Error::Save {
                durable: persist::Durable::Old,
                ..
            }
        )
    }

    fn lock(authority: &Mutex<LanAuthority>) -> Result<MutexGuard<'_, LanAuthority>, PairingError> {
        authority.lock().map_err(|poison| {
            poison.into_inner().close_outputs();
            PairingError::Unavailable
        })
    }

    /// The stored side of one authority. Dropping it releases the directory;
    /// the authority then keeps working from memory, and saves nothing.
    ///
    /// Every method except `instance`, `is_broken` and `clock_behind` may block on the disk,
    /// without holding the authority lock.
    /// Never call one from an async, render or output thread, or while holding
    /// the authority lock. Limit the redemptions that may wait, and keep
    /// separate capacity for revocations, so that these can always start.
    ///
    /// Revoke only through this type. `LanAuthority` can revoke too, but does
    /// not report whether that was saved.
    pub struct PairingStore {
        instance: [u8; 16],
        /// See `moved_with`.
        moved_with: Option<u32>,
        disk: Mutex<Box<dyn Disk>>,
    }

    impl PairingStore {
        /// Restores the controllers stored in `dir`, a private directory. The
        /// content is saved once before this returns, as only that proves that
        /// it is durable.
        ///
        /// They belong to `pin`: with another one this fails. Another `origin`
        /// is taken over with that first save, so a crash leaves the old or the
        /// new one. No client learns the new one from this.
        pub fn open(
            dir: OwnedFd,
            origin: &str,
            pin: [u8; 32],
            now: ClockSample,
        ) -> Result<(LanAuthority, Self), StoreError> {
            Self::open_after(dir, origin, pin, now, &Arc::default())
        }

        /// The same after an earlier one in this process, whose removals these are.
        pub fn open_after(
            dir: OwnedFd,
            origin: &str,
            pin: [u8; 32],
            now: ClockSample,
            removals: &Arc<Removals>,
        ) -> Result<(LanAuthority, Self), StoreError> {
            let (store, loaded) = Store::open(dir, &identity(origin, pin))?;
            LanAuthority::start_with(now, Box::new(store), &loaded, removals)
        }

        /// Discards all stored controllers and the stored time. Only for an
        /// explicit request by the owner. Drop the running `PairingStore` and
        /// its authority first, and correct the clock: a running store makes
        /// this fail as in use, and a wrong clock would be stored again.
        ///
        /// After an error, call `reset` again, never `open`: the old content
        /// may still be there, and `open` would restore it.
        pub fn reset(
            dir: OwnedFd,
            origin: &str,
            pin: [u8; 32],
            now: ClockSample,
        ) -> Result<(LanAuthority, Self), StoreError> {
            let store = Store::reset(dir, &identity(origin, pin))?;
            let empty = Loaded {
                records: Vec::new(),
                wall_high_water: 0,
                next_number: 1,
                ever_paired: false,
                moved: false,
            };
            LanAuthority::start_persistent(now, store, empty)
        }

        /// If this start changed the stored origin while there were controllers:
        /// the highest number given out by then. The clients of those up to it
        /// may look for another origin. This is a hint, not a record: no later
        /// start repeats it, not even if this one fails after its first save.
        pub fn moved_with(&self) -> Option<u32> {
            self.moved_with
        }

        /// Random per start, so clients can tell a restart.
        pub fn instance(&self) -> [u8; 16] {
            self.instance
        }

        /// Whether `dir` is the directory that this store saves to. Open the
        /// path again and pass the result after a save, before reporting a
        /// revocation as saved: a replaced directory never gets the save.
        pub fn is_directory(&self, dir: &OwnedFd) -> Result<bool, StoreError> {
            Ok(self.disk()?.is_directory(dir)?)
        }

        /// Whether the last save is in `dir`, which the next start will open. If so, the
        /// removals in that save are done. Both in one step, so that no other save lies
        /// between them.
        pub fn confirm_removals(
            &self,
            authority: &Mutex<LanAuthority>,
            dir: &OwnedFd,
        ) -> Result<bool, StoreError> {
            let disk = self.disk()?;
            if !disk.is_directory(dir)? {
                return Ok(false);
            }
            self.lock_own(authority)?.forget_saved_removals();
            Ok(true)
        }

        /// Redeems any grant of this authority. A `local_player` controller is
        /// saved before it exists in memory and before its token is returned.
        /// Replaying a receipt, and redeeming any other grant, needs no disk.
        ///
        /// `browser` only for the grant that a browser's code stands for. A pairing
        /// that it replaces ends in the same save, so no restart finds both or
        /// neither.
        ///
        /// `clock` is sampled with the authority locked. Bound the number of
        /// concurrent calls: with a disk that hangs, each one waits.
        pub fn redeem(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
            grant: &Secret,
            nonce: &Secret,
            introduction: &Introduction,
            browser: Option<&BrowserAt>,
        ) -> Result<PairingReceipt, RedeemError> {
            let for_browser = browser.is_some();
            let digest = grant.digest();
            {
                let mut authority = self.lock_own(authority)?;
                let now = clock()?;
                authority.maintain(now)?;
                if let Some(receipt) = authority.replay(&digest, grant, nonce)? {
                    return Ok(receipt);
                }
                let index = authority.pending_index(&digest, for_browser)?;
                if authority.clock_behind(now) {
                    return Err(RedeemError::ClockBehind);
                }
                authority.replaced(index, browser)?;
                if !authority.pending[index].acl.local_player {
                    return Ok(authority.redeem(now, grant, nonce)?);
                }
            }

            let mut disk = self.disk()?;
            let (snapshot, prepared, stored, replaced, removals) = {
                let mut authority = self.lock_own(authority)?;
                let now = clock()?;
                authority.maintain(now)?;
                // Another call may have redeemed it while this one waited.
                if let Some(receipt) = authority.replay(&digest, grant, nonce)? {
                    return Ok(receipt);
                }
                let index = authority.pending_index(&digest, for_browser)?;
                if authority.clock_behind(now) {
                    return Err(RedeemError::ClockBehind);
                }
                let replaced = authority.replaced(index, browser)?;
                if authority
                    .controllers
                    .iter()
                    .filter(|c| c.stored.is_some() && Some(c.id) != replaced)
                    .count()
                    >= MAX_RECORDS
                {
                    return Err(RedeemError::NoPlace);
                }
                let prepared = authority.prepare(now, digest, grant, nonce)?;
                let number = authority.next_number;
                let stored = Stored {
                    number,
                    name: introduction.name.clone(),
                    paired_at: now.unix_seconds,
                    made_for: MadeFor {
                        kind: browser.map_or(Kind::Client, |browser| Kind::Browser {
                            at: browser.at.clone(),
                        }),
                        code_from: authority.pending[index].code_from,
                    },
                    claims: introduction.claims,
                    used: false,
                    saved_expiry: prepared.expires_at_unix_seconds,
                };
                let record = new_record(&authority.pending[index], &prepared, &stored)?;
                // Used up now, whatever becomes of the save. So a number that
                // was ever listed is never given out again.
                authority.next_number = number.checked_add(1).ok_or(PairingError::Unavailable)?;
                let mut snapshot = Snapshot::take(&mut authority)?;
                if let Some(replaced) = replaced.map(ControllerId::wire) {
                    snapshot.records.retain(|r| r.controller_id != replaced);
                }
                snapshot.records.push(record);
                snapshot.ever_paired = true;
                authority.saving_pairing = true;
                let removals = Arc::clone(&authority.removals);
                (snapshot, prepared, stored, replaced, removals)
            };
            let result = snapshot.save(disk.as_mut());

            let id = prepared.id;
            let mut locked = match self.lock_own(authority) {
                Ok(locked) => locked,
                Err(error) => {
                    // Something else broke meanwhile. Nobody gets this token, so the next
                    // start must not list it.
                    if !result.is_err_and(is_old) {
                        removals.add(id);
                    }
                    return Err(error.into());
                }
            };
            snapshot.settle(&mut locked, result);
            // The lock is held until it is known who is paired.
            locked.saving_pairing = false;
            let redeemed: Result<_, RedeemError> = match result {
                Err(error) if is_old(error) => return Err(StoreError::from(error).into()),
                Err(error) => Err(StoreError::from(error).into()),
                // The grant may have been revoked or have expired meanwhile.
                Ok(()) => clock()
                    .and_then(|now| {
                        locked.maintain(now)?;
                        let index = locked.pending_index(&digest, for_browser)?;
                        let now = locked.last;
                        let receipt = locked.commit(now, index, prepared, Some(stored))?;
                        // Only now. If this pairing failed, the save below takes it back.
                        locked.ever_paired = true;
                        // Another device may have been paired while a first code waited.
                        locked.pending.retain(|pending| !pending.only_first);
                        if let Some(replaced) = replaced {
                            // This removal is on the disk already.
                            let due = (locked.unsaved, locked.unsaved_removal);
                            if locked.revoke_controller_immediately(replaced) {
                                locked.removed.pop();
                            }
                            locked.removals.saved(&[replaced]);
                            (locked.unsaved, locked.unsaved_removal) = due;
                        }
                        Ok(receipt)
                    })
                    .map_err(RedeemError::from),
            };
            if redeemed.is_err() {
                // The disk may hold a controller that does not exist. Remove it
                // now, or else at the next save, which `unsaved` makes due.
                locked.removals.add(id);
                locked.unsaved = true;
                locked.unsaved_removal = true;
                drop(locked);
                let _ = self.save(disk.as_mut(), authority);
            }
            redeemed
        }

        /// Revokes a grant, and the controller from it, at once in memory, and
        /// then on disk. `revoked` runs in between, with the authority locked:
        /// close the sockets of revoked controllers there. It must not lock the
        /// authority, call this store, wait, or panic. A clock failure does not
        /// prevent a revocation. An error means that the authority is unusable,
        /// and that nothing was revoked.
        ///
        /// Before reporting it as saved, also check `is_directory`.
        pub fn revoke_grant(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
            id: GrantId,
            revoked: impl FnOnce(&LanAuthority),
        ) -> Result<Revocation, StoreError> {
            self.revoke(authority, clock, revoked, |a| {
                a.revoke_grant_immediately(id)
            })
        }

        /// Like `revoke_grant`, for one controller.
        pub fn revoke_controller(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
            id: ControllerId,
            revoked: impl FnOnce(&LanAuthority),
        ) -> Result<Revocation, StoreError> {
            self.revoke(authority, clock, revoked, |a| {
                a.revoke_controller_immediately(id)
            })
        }

        fn revoke(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
            revoked: impl FnOnce(&LanAuthority),
            remove: impl FnOnce(&mut LanAuthority) -> bool,
        ) -> Result<Revocation, StoreError> {
            let found = {
                // Not behind the store lock, which a slow save may hold.
                let mut authority = self.lock_own(authority)?;
                let found = remove(&mut authority);
                if let Ok(now) = clock() {
                    let _ = authority.maintain(now);
                }
                revoked(&authority);
                found
            };
            // Always a full save. The disk may hold a controller that is not in
            // memory, after a save with an unknown result.
            let saved = self
                .disk()
                .and_then(|mut disk| self.save(disk.as_mut(), authority));
            Ok(Revocation { found, saved })
        }

        /// Saves if a removal is not saved yet, or if the stored time is a day
        /// old, or an hour while the clock is over an hour behind and there is
        /// a controller to expire. Returns whether it saved. Call it about once
        /// a minute.
        ///
        /// A clock failure does not prevent the save, and is returned after it.
        /// If the save fails too, its error is returned instead.
        pub fn maintain(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
        ) -> Result<bool, StoreError> {
            let (clock, due) = {
                let mut authority = self.lock_own(authority)?;
                let clock = authority.observe(clock);
                let hourly = clock.is_ok_and(|now| authority.gap(now) > SMALL_GAP_SECS)
                    && authority.controllers.iter().any(|c| c.stored.is_some());
                let limit = if hourly {
                    SAVE_TIME_BEHIND_SECS
                } else {
                    SAVE_TIME_SECS
                };
                let age = authority.last.unix_seconds - authority.saved_wall;
                (clock.map(|_| ()), authority.unsaved || age >= limit)
            };
            if due {
                self.save(self.disk()?.as_mut(), authority)?;
            } else if self.disk.is_poisoned() {
                // A store that can no longer save must not look healthy.
                return Err(StoreError(Failure::Authority));
            }
            clock?;
            Ok(due)
        }

        /// Saves everything now, whether or not anything is due. For an owner who
        /// repeats a removal that was not saved: the controller is no longer
        /// listed then. An error means that this save failed. A clock that cannot
        /// be read is not an error here: the content is saved all the same.
        pub fn save_now(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
        ) -> Result<(), StoreError> {
            let mut disk = self.disk()?;
            let _ = self.lock_own(authority)?.observe(clock);
            self.save(disk.as_mut(), authority)
        }

        /// Saves the current time, and any removal not saved yet. Call it last
        /// in a clean shutdown: running time since the last save is lost
        /// otherwise. Errors are as for `maintain`.
        ///
        /// This can wait forever, for a disk that hangs or for redemptions that
        /// wait before it. Stop new work first, and limit how long the shutdown
        /// waits for this.
        pub fn stop(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
        ) -> Result<(), StoreError> {
            let mut disk = self.disk()?;
            let clock = self.lock_own(authority)?.observe(clock).map(|_| ());
            self.save(disk.as_mut(), authority)?;
            clock?;
            Ok(())
        }

        /// Whether new pairings are refused because the clock is too far behind,
        /// so that the owner can be told before trying to pair. Never waits for
        /// the disk: it takes only the authority lock.
        pub fn clock_behind(
            &self,
            authority: &Mutex<LanAuthority>,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
        ) -> Result<bool, StoreError> {
            let mut authority = self.lock_own(authority)?;
            let now = authority.observe(clock)?;
            Ok(authority.clock_behind(now))
        }

        fn save(
            &self,
            disk: &mut dyn Disk,
            authority: &Mutex<LanAuthority>,
        ) -> Result<(), StoreError> {
            let snapshot = {
                let mut authority = self.lock_own(authority)?;
                Snapshot::take(&mut authority)?
            };
            // Only the store lock is held here.
            let result = snapshot.save(disk);
            {
                let mut authority = self.lock_own(authority)?;
                snapshot.settle(&mut authority, result);
            }
            Ok(result?)
        }

        fn lock_own<'a>(
            &self,
            authority: &'a Mutex<LanAuthority>,
        ) -> Result<MutexGuard<'a, LanAuthority>, PairingError> {
            let authority = lock(authority)?;
            if authority.store != Some(self.instance) {
                return Err(PairingError::Unavailable);
            }
            Ok(authority)
        }

        /// Whether a save panicked. Then nothing is saved any more until the
        /// process starts again. Never waits for the disk.
        pub fn is_broken(&self) -> bool {
            self.disk.is_poisoned()
        }

        /// Until the result is dropped, the disk seems to hang.
        #[cfg(test)]
        pub(crate) fn hold_disk(&self) -> impl Sized + '_ {
            self.disk().unwrap()
        }

        /// From now on, each save stops before it writes, with its number and
        /// its snapshot taken, until the result is dropped.
        #[cfg(test)]
        pub(crate) fn pause_saves(&self) -> std::sync::mpsc::Sender<()> {
            type Real = std::sync::Arc<Mutex<Option<Box<dyn Disk>>>>;
            struct Paused(Real, std::sync::mpsc::Receiver<()>);
            impl Disk for Paused {
                fn save(
                    &mut self,
                    records: &[Record],
                    wall: u64,
                    next_number: u32,
                    ever_paired: bool,
                ) -> Result<(), persist::Error> {
                    let _ = self.1.recv();
                    let mut real = self.0.lock().unwrap();
                    let real = real.as_mut().unwrap();
                    real.save(records, wall, next_number, ever_paired)
                }
                fn is_directory(&self, dir: &OwnedFd) -> Result<bool, persist::Error> {
                    self.0.lock().unwrap().as_ref().unwrap().is_directory(dir)
                }
            }
            let (go_on, paused) = std::sync::mpsc::channel();
            let real = Real::default();
            let paused = Box::new(Paused(real.clone(), paused));
            let before = std::mem::replace(&mut *self.disk().unwrap(), paused);
            *real.lock().unwrap() = Some(before);
            go_on
        }

        /// A panic during a save leaves the content unknown: save no more.
        fn disk(&self) -> Result<MutexGuard<'_, Box<dyn Disk>>, StoreError> {
            self.disk.lock().map_err(|_| StoreError(Failure::Authority))
        }
    }

    fn identity(origin: &str, pin: [u8; 32]) -> Identity {
        Identity {
            origin: origin.to_owned(),
            pin,
        }
    }

    /// Refuses a controller with any right that the store cannot express.
    fn record(controller: &Controller, stored: &Stored) -> Result<Record, StoreError> {
        if !controller.acl.only_local_player() {
            return Err(StoreError(Failure::OtherRight));
        }
        Ok(Record {
            number: stored.number,
            name: stored.name.to_string(),
            controller_id: controller.id.wire(),
            grant_id: controller.grant.wire(),
            token_digest: controller.digest,
            right: controller.permission,
            made_for: stored.made_for.clone(),
            claims: stored.claims,
            used: stored.used,
            paired_at: stored.paired_at,
            expires_at: controller.expires_at_unix_seconds,
        })
    }

    /// The record of the controller that this grant would become.
    fn new_record(
        pending: &Pending,
        prepared: &Prepared,
        stored: &Stored,
    ) -> Result<Record, StoreError> {
        if !pending.acl.only_local_player() {
            return Err(StoreError(Failure::OtherRight));
        }
        Ok(Record {
            number: stored.number,
            name: stored.name.to_string(),
            controller_id: prepared.id.wire(),
            grant_id: pending.id.wire(),
            token_digest: prepared.verification,
            right: pending.permission,
            made_for: stored.made_for.clone(),
            claims: stored.claims,
            used: stored.used,
            paired_at: stored.paired_at,
            expires_at: prepared.expires_at_unix_seconds,
        })
    }

    fn records(authority: &LanAuthority) -> Result<Vec<Record>, StoreError> {
        let controllers = authority.controllers.iter();
        let stored = controllers.filter_map(|c| Some(record(c, c.stored.as_ref()?)));
        stored.collect()
    }

    /// A record names no right, because only `local_player` is ever stored. So
    /// a restored controller has exactly that one, to read or to control.
    fn restore(record: &Record, now: ClockSample) -> Result<Controller, StoreError> {
        let damaged = |_| StoreError::from(persist::Error::Damaged);
        let left = record.expires_at.saturating_sub(now.unix_seconds);
        Ok(Controller {
            id: ControllerId::parse(&record.controller_id).map_err(damaged)?,
            grant: GrantId::parse(&record.grant_id).map_err(damaged)?,
            digest: record.token_digest,
            deadline: deadline(now, left.min(CREDENTIAL_SECS))?,
            expires_at_unix_seconds: record.expires_at,
            permission: record.right,
            acl: AccessList::for_local_player(),
            binding_revision: 0,
            stored: Some(Stored {
                number: record.number,
                name: record.name.as_str().into(),
                paired_at: record.paired_at,
                made_for: record.made_for.clone(),
                claims: record.claims,
                used: record.used,
                saved_expiry: record.expires_at,
            }),
        })
    }

    /// The higher of the current and the stored time, if both are plausible.
    fn restored_wall(now: u64, stored: u64) -> Result<u64, StoreError> {
        let latest = MAX_WIRE_INTEGER - CREDENTIAL_SECS;
        if now > latest
            || (stored >= CLOCK_WAS_SET && now > stored.saturating_add(MAX_CLOCK_AHEAD_SECS))
        {
            return Err(StoreError(Failure::ClockAhead));
        }
        if stored > latest
            || (now >= crate::BUILT && stored > now.saturating_add(MAX_CLOCK_BEHIND_SECS))
        {
            return Err(StoreError(Failure::StoredClockAhead));
        }
        Ok(now.max(stored))
    }

    /// The grants that a store has saved, sorted. `None` if it cannot be read. Says
    /// nothing about whether they are valid.
    pub(crate) fn stored_grants(bytes: &[u8]) -> Option<Vec<String>> {
        let mut grants = persist::grants(bytes)?;
        grants.sort_unstable();
        Some(grants)
    }

    /// Where a store was last found. `None` if it cannot be read.
    pub(crate) fn stored_origin(bytes: &[u8]) -> Option<String> {
        persist::origin(bytes)
    }

    /// Reads what a store has saved, for example from a backup. Returns the
    /// controllers, newest first, also expired ones, and the latest time that it
    /// names. Fails if it is damaged or belongs to another `pin`.
    pub(crate) fn check_stored(
        bytes: &[u8],
        pin: [u8; 32],
    ) -> Result<(Vec<PairedController>, u64), StoreError> {
        // Any address will do. The next start replaces the stored one.
        let loaded = persist::decode(bytes, &identity("https://127.0.0.1:1", pin))?;
        let damaged = |_| StoreError::from(persist::Error::Damaged);
        let mut list = Vec::with_capacity(loaded.records.len());
        for record in &loaded.records {
            list.push(PairedController {
                number: record.number,
                name: record.name.clone(),
                controller_id: ControllerId::parse(&record.controller_id).map_err(damaged)?,
                grant_id: GrantId::parse(&record.grant_id).map_err(damaged)?,
                permission: record.right,
                made_for: record.made_for.clone(),
                claims: record.claims,
                used: record.used,
                paired_at_unix_seconds: record.paired_at,
                expires_at_unix_seconds: record.expires_at,
            });
        }
        list.sort_by_key(|entry| std::cmp::Reverse(entry.number));
        Ok((list, loaded.wall_high_water))
    }

    impl LanAuthority {
        /// Whether the disk may still hold a controller that was removed here
        /// before its expiry, also while the save that is to change that runs.
        pub fn removal_unsaved(&self) -> bool {
            self.unsaved_removal || self.saving_removal
        }

        /// When the save that runs now began. Stays set if that save panicked.
        pub fn saving_since(&self) -> Option<Instant> {
            self.saving_since
        }

        /// Why the last save failed, until one succeeds.
        pub fn save_error(&self) -> Option<StoreError> {
            self.save_error
        }

        /// From now on, a save seems to run, until a real one has ended.
        #[cfg(test)]
        pub(crate) fn pretend_to_save(&mut self) {
            self.saving_since = Some(Instant::now());
        }

        /// The highest number that a pairing was ever given, or 0. Counts one
        /// whose save failed or still runs, until a restart forgets it.
        pub fn last_pairing_number(&self) -> u32 {
            self.next_number.saturating_sub(1)
        }

        /// Whether removals are saved, and only the place of that save has to be checked.
        pub(crate) fn has_saved_removals(&self) -> bool {
            self.removed.iter().any(|removed| removed.is_saved) || self.removals.has_saved()
        }

        fn forget_saved_removals(&mut self) {
            self.removed.retain(|removed| !removed.is_saved);
            self.removals.forget_saved();
        }

        /// Removed ones without any access, which a restart may bring back. Newest first.
        pub fn removed_controllers(&self) -> Vec<PairedController> {
            Self::listed(self.removed.iter().map(|removed| &removed.controller))
        }

        /// The stored controllers, newest first. From memory, not the disk.
        pub fn paired_controllers(&self) -> Vec<PairedController> {
            Self::listed(self.controllers.iter())
        }

        fn listed<'a>(controllers: impl Iterator<Item = &'a Controller>) -> Vec<PairedController> {
            let mut list: Vec<_> = controllers
                .filter_map(|c| {
                    let stored = c.stored.as_ref()?;
                    Some(PairedController {
                        number: stored.number,
                        name: stored.name.to_string(),
                        controller_id: c.id,
                        grant_id: c.grant,
                        permission: c.permission,
                        made_for: stored.made_for.clone(),
                        claims: stored.claims,
                        used: stored.used,
                        paired_at_unix_seconds: stored.paired_at,
                        expires_at_unix_seconds: c.expires_at_unix_seconds,
                    })
                })
                .collect();
            // Numbers only rise. The clock might have been set back.
            list.sort_by_key(|c| std::cmp::Reverse(c.number));
            list
        }

        /// Takes a clock sample, expires what is due, and returns the sample.
        fn observe(
            &mut self,
            clock: impl Fn() -> Result<ClockSample, PairingError>,
        ) -> Result<ClockSample, PairingError> {
            let now = clock()?;
            self.maintain_idle(now)?;
            Ok(now)
        }

        /// Starts from stored controllers, with their original expiry. Grants
        /// and receipts are never stored, so none exist after a restart.
        pub(super) fn start_persistent(
            now: ClockSample,
            store: Store,
            loaded: Loaded,
        ) -> Result<(Self, PairingStore), StoreError> {
            Self::start_with(now, Box::new(store), &loaded, &Arc::default())
        }

        pub(super) fn start_with(
            now: ClockSample,
            mut disk: Box<dyn Disk>,
            loaded: &Loaded,
            removals: &Arc<Removals>,
        ) -> Result<(Self, PairingStore), StoreError> {
            let now = ClockSample {
                monotonic: now.monotonic,
                unix_seconds: restored_wall(now.unix_seconds, loaded.wall_high_water)?,
            };
            let mut authority = Self::start(now)?;
            authority.next_number = loaded.next_number;
            authority.ever_paired = loaded.ever_paired;
            authority.removals = Arc::clone(removals);
            // Taken before the records are chosen: only these are surely not in the save below.
            let left_out = removals.all();
            for stored in &loaded.records {
                if stored.expires_at <= now.unix_seconds || removals.has(&stored.controller_id) {
                    continue;
                }
                let controller = restore(stored, now)?;
                lower_expiry(&mut authority.next_record_expiry, controller.deadline);
                lower_expiry(
                    &mut authority.next_controller_wall_expiry,
                    controller.expires_at_unix_seconds,
                );
                authority.controllers.push(controller);
            }
            let instance = *random()?;
            authority.store = Some(instance);
            // Opening does not prove that the content is durable. This does.
            disk.save(
                &records(&authority)?,
                now.unix_seconds,
                authority.next_number,
                authority.ever_paired,
            )?;
            authority.saved_wall = now.unix_seconds;
            removals.saved(&left_out);
            let store = PairingStore {
                instance,
                moved_with: (loaded.moved && !authority.controllers.is_empty())
                    .then(|| authority.last_pairing_number()),
                disk: Mutex::new(disk),
            };
            Ok((authority, store))
        }
    }
}
#[cfg(target_os = "linux")]
pub(crate) use durable::{check_stored, stored_grants, stored_origin};
#[cfg(target_os = "linux")]
pub use durable::{
    AccessReason, AccessRefused, AccessState, BrowserAt, BrowserCode, CodeRefused, DeviceCode,
    DeviceCodeRefused, PairedController, PairingStore, RedeemError, Revocation, StoreError, Typist,
    CODE_TRIES_PER_ADDRESS, CODE_TRIES_PER_SECOND, MAX_PAIRINGS,
};

/// When a pairing was last used. After a power cut the real time can be about a week
/// later. A pairing from before uses counted has a shorter life, and gives the time
/// of pairing until it is used.
pub(crate) fn last_used(paired_at: u64, expires_at: u64) -> u64 {
    paired_at.max(expires_at.saturating_sub(CREDENTIAL_SECS))
}

/// Valid only under the same authority lock and clock sample as authentication.
pub(crate) struct Authenticated<'a>(&'a Controller, &'a RefCell<OutputIndex>);

impl Drop for LanAuthority {
    fn drop(&mut self) {
        self.close_outputs();
    }
}

#[test]
fn local_wave_requires_exact_read_and_dies_with_redeemed_grant() {
    let now = ClockSample::now().unwrap();
    let mut authority = LanAuthority::start(now).unwrap();
    let instance = [1; 16];
    let nonce = Secret::from_raw(&[7; 32]);
    for (permission, acl, allowed) in [
        (Permission::Read, AccessList::for_local_wave(instance), true),
        (
            Permission::Control,
            AccessList::for_local_wave(instance),
            false,
        ),
        (Permission::Read, AccessList::for_local_wave([2; 16]), false),
        (
            Permission::Read,
            AccessList::new(&[], &[], &[], &[])
                .unwrap()
                .with_library_accounts(&["local-wave"])
                .unwrap(),
            false,
        ),
    ] {
        let grant = authority.issue(now, permission, acl).unwrap();
        let receipt = authority.redeem(now, &grant.secret, &nonce).unwrap();
        assert_eq!(
            authority
                .authenticate(now, &receipt.access_token)
                .unwrap()
                .local_wave(instance),
            allowed
        );
        assert!(authority.revoke_grant_immediately(grant.id));
        assert!(authority.authenticate(now, &receipt.access_token).is_err());
    }
}

impl Authenticated<'_> {
    pub(crate) fn controller_id(&self) -> ControllerId {
        self.0.id
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn permission(&self) -> Permission {
        self.0.permission
    }

    /// No stream can publish before this exact precommit reservation has
    /// transferred to resource ownership. Credential expiry applies only
    /// to the pending phase; the immutable resource deadline applies to both.
    #[allow(dead_code)] // private transaction has no production dispatcher
    pub(crate) fn register_output(
        &self,
        fence: &Arc<HandoffFence>,
        pending_deadline: Instant,
        resource_deadline: Instant,
    ) -> Result<(), AccessError> {
        let mut index = self
            .1
            .try_borrow_mut()
            .map_err(|_| AccessError::Unavailable)?;
        if index.closed {
            return Err(AccessError::Unavailable);
        }
        index.filter(|_| false);
        if fence.revoked()
            || index
                .slots
                .iter()
                .flatten()
                .any(|o| std::ptr::eq(o.fence.as_ptr(), Arc::as_ptr(fence)))
        {
            return Err(AccessError::Unavailable);
        }
        let slot = index
            .slots
            .iter_mut()
            .find(|s| s.is_none())
            .ok_or(AccessError::Unavailable)?;
        *slot = Some(Output {
            fence: Arc::downgrade(fence),
            pending: Some((
                self.0.id,
                self.0.binding_revision,
                pending_deadline.min(self.0.deadline),
            )),
            resource_deadline,
        });
        index.wake_alarm();
        Ok(())
    }

    #[allow(dead_code)] // private transaction has no production dispatcher
    pub(crate) fn commit_output(
        &self,
        fence: &Arc<HandoffFence>,
        now: Instant,
    ) -> Result<(), AccessError> {
        let mut index = self
            .1
            .try_borrow_mut()
            .map_err(|_| AccessError::Unavailable)?;
        if index.closed || fence.revoked() {
            return Err(AccessError::Unavailable);
        }
        let output = index
            .slots
            .iter_mut()
            .flatten()
            .find(|o| std::ptr::eq(o.fence.as_ptr(), Arc::as_ptr(fence)))
            .ok_or(AccessError::Unavailable)?;
        if now >= output.deadline()
            || !output
                .pending
                .is_some_and(|(id, view, _)| self.0.id == id && self.0.binding_revision == view)
        {
            return Err(AccessError::Unavailable);
        }
        let changed = output.deadline() < output.resource_deadline;
        output.pending = None;
        if changed {
            index.wake_alarm();
        }
        Ok(())
    }
    pub(crate) fn deadline(&self) -> Instant {
        self.0.deadline
    }

    pub(crate) fn library_account(&self, alias: &str) -> bool {
        includes(&self.0.acl.library_accounts, alias)
    }

    pub(crate) fn local_wave(&self, instance: [u8; 16]) -> bool {
        self.0.permission == Permission::Read && self.0.acl.local_wave == Some(instance)
    }

    pub(crate) fn binding_revision(&self) -> u64 {
        self.0.binding_revision
    }

    pub(crate) fn authorize(&self, operation: Operation<'_>) -> Result<Authorized, AccessError> {
        let c = self.0;
        let (visible, write_allowed, write) = match operation {
            Operation::ReadLocalPlayer => (c.acl.only_local_player(), false, false),
            Operation::ControlLocalPlayer => (c.acl.only_local_player(), true, true),
            // Otherwise an empty scope would be visible to this right too.
            _ if c.acl.local_player => (false, false, false),
            Operation::ReadEngine => (true, false, false),
            Operation::ReadResources(scope) => (c.acl.visible(scope), false, false),
            Operation::CreateSession(scope) => (c.acl.visible(scope), true, true),
            Operation::ReadSession { authority, scope } => (
                authority.visible(c.id) && c.acl.visible(scope),
                false,
                false,
            ),
            Operation::WriteSession { authority, scope } => (
                authority.visible(c.id) && c.acl.visible(scope),
                authority.owner == c.id,
                true,
            ),
            Operation::ReadGraph { graph, scope } => (
                includes(&c.acl.graphs, graph) && c.acl.visible(scope),
                false,
                false,
            ),
            Operation::WriteGraph { graph, full_effect } => (
                includes(&c.acl.graphs, graph) && c.acl.visible(full_effect),
                c.acl.editable(graph, full_effect),
                true,
            ),
        };
        if !visible {
            return Err(AccessError::NotFound);
        }
        if write && (!write_allowed || c.permission < Permission::Control) {
            return Err(AccessError::Forbidden);
        }
        Ok(Authorized {
            controller_id: c.id,
            permission: c.permission,
        })
    }
}
