use super::{
    http::{Problem, Reply},
    State,
};
use crate::{
    lan::{
        Authenticated, ClockSample, ControllerId, InvalidScope, Operation, Permission, Scope,
        Secret, SessionAuthority,
    },
    session_control::{self as core, Control, Edit, Session, MAX_AGE},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, sync::Arc, time::Instant};

const MAX_SOURCE_SCOPES: usize = u128::BITS as usize;

/// An immutable ACL index, never a queue object or renderer identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SourceScope(u8);

#[derive(Clone, Copy, Default)]
struct SourceScopes(u128);

impl SourceScopes {
    fn insert(&mut self, scope: SourceScope) {
        self.0 |= 1 << scope.0;
    }

    fn includes(self, requested: Self) -> bool {
        (self.0 & requested.0) == requested.0
    }

    fn indices(self) -> impl Iterator<Item = usize> {
        let mut bits = self.0;
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let index = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(index)
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SourceRef(Arc<SourceIdentity>);

#[derive(Debug)]
struct SourceIdentity {
    id: Box<str>,
    scope: SourceScope,
}

impl SourceRef {
    fn id(&self) -> &str {
        &self.0.id
    }

    fn scope(&self) -> SourceScope {
        self.0.scope
    }

    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Instance-local stable references supplied by trusted engine composition.
/// These are opaque IDs, not paths or provider URLs. No target is opened and
/// no source is resolved on the LAN control thread. Replace by restarting.
pub struct SessionCatalog {
    targets: Vec<Box<str>>,
    sources: Vec<SourceRef>,
}

impl SessionCatalog {
    pub fn new(targets: &[&str], sources: &[&str]) -> Result<Self, InvalidScope> {
        fn collect(list: &[&str], max: usize) -> Result<Vec<Box<str>>, InvalidScope> {
            if list.len() > max {
                return Err(InvalidScope);
            }
            let mut ids = list
                .iter()
                .map(|id| {
                    if core::valid_id(id) {
                        Ok(Box::from(*id))
                    } else {
                        Err(InvalidScope)
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            ids.sort_unstable();
            if ids.windows(2).any(|w| w[0] == w[1]) {
                return Err(InvalidScope);
            }
            Ok(ids)
        }
        Ok(Self {
            targets: collect(targets, 64)?,
            sources: collect(sources, MAX_SOURCE_SCOPES)?
                .into_iter()
                .enumerate()
                .map(|(i, id)| {
                    SourceRef(Arc::new(SourceIdentity {
                        id,
                        scope: SourceScope(i as u8),
                    }))
                })
                .collect(),
        })
    }

    fn source(&self, id: &str) -> Option<&SourceRef> {
        self.sources
            .binary_search_by(|source| source.id().cmp(id))
            .ok()
            .map(|i| &self.sources[i])
    }

    fn source_for_scope(&self, scope: SourceScope) -> Option<&SourceRef> {
        self.sources.get(usize::from(scope.0))
    }
}

#[derive(Debug)]
pub(super) enum Route {
    List,
    Create,
    Get(String),
    Status(String),
    Changes(String, Option<String>),
    Edit(String),
    Delete(String),
}

impl Route {
    pub(super) fn parse(method: Option<&str>, path: &str) -> Option<Self> {
        let method = method?;
        if path == "/v1/sessions" {
            return match method {
                "GET" => Some(Self::List),
                "POST" => Some(Self::Create),
                _ => None,
            };
        }
        let route = path.strip_prefix("/v1/sessions/")?;
        let (id, suffix) = route.split_once('/').unwrap_or((route, ""));
        if !core::valid_id(id) {
            return None;
        }
        let id = id.to_owned();
        match (method, suffix) {
            ("GET", "") => Some(Self::Get(id)),
            ("POST", "") => Some(Self::Edit(id)),
            ("DELETE", "") => Some(Self::Delete(id)),
            ("GET", "now-playing") => Some(Self::Status(id)),
            ("GET", suffix) if suffix == "changes" || suffix.starts_with("changes?") => Some(
                Self::Changes(id, suffix.strip_prefix("changes?after=").map(str::to_owned)),
            ),
            _ => None,
        }
    }
    pub(super) fn has_body(&self) -> bool {
        matches!(self, Self::Create | Self::Edit(_))
    }
}

#[derive(Default)]
pub(super) struct Preconditions {
    pub(super) key: Option<String>,
    pub(super) revision: Option<String>,
    pub(super) instance: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    target_set_id: String,
}

// The wrapper makes an omitted anchor an error without rejecting explicit null.
#[derive(Serialize, Deserialize)]
struct Anchor(Option<String>);

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Command {
    Enqueue {
        source_id: String,
        before_entry_id: Anchor,
    },
    Move {
        entry_id: String,
        before_entry_id: Anchor,
    },
    Remove {
        entry_id: String,
    },
    Play {
        entry_id: String,
    },
    Pause,
    Stop,
    Seek {
        position_ms: u64,
    },
}

fn parse_command(body: &[u8]) -> Result<Command, Problem> {
    match parse(body) {
        Ok(command) => Ok(command),
        Err(problem) => {
            // Only a closed, syntactically valid kind-only envelope may be
            // interpreted here. Never fall back for errors in known commands.
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Kind {
                kind: String,
            }
            let Ok(Kind { kind }) = parse(body) else {
                return Err(problem);
            };
            if core::valid_id(&kind)
                && !matches!(
                    kind.as_str(),
                    "enqueue" | "move" | "remove" | "play" | "pause" | "stop" | "seek"
                )
            {
                Err(Problem::UnsupportedCommand)
            } else {
                Err(problem)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct References {
    target: usize,
    // Receipts and watches retain authorization provenance, not queue objects.
    // These provisioned scope indices must never be reassigned in this instance.
    sources: SourceScopes,
}

struct Receipt {
    at: Instant,
    controller: ControllerId,
    key: [u8; 16],
    binding: [u8; 32],
    id: String,
    refs: References,
    kind: Committed,
    view: u64,
    socket: Option<[u8; 16]>,
    graph: Option<Box<str>>,
}

const _: () = assert!(std::mem::size_of::<Receipt>() + 32 <= 4096);

#[derive(Clone, Copy)]
enum Committed {
    Created,
    Edited(u64),
    /// Private stream acceptance is never a wire receipt.
    #[allow(dead_code)] // Internal start is composed by the owner fixture only.
    Started(u64),
    Deleted,
    /// An admitted WSS key is consumed even if CAS or staging rejects it.
    Rejected,
}

struct WriteResult {
    id: String,
    kind: Committed,
    view: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AppCommand {
    session_id: String,
    if_match: String,
    idempotency_key: String,
    command: Command,
}

pub(super) struct AppReceipt {
    pub(super) body: serde_json::Value,
    pub(super) fence: CommandFence,
}

pub(super) struct CommandFence {
    id: String,
    refs: References,
}

impl CommandFence {
    pub(super) fn check(&self, state: &State, user: &Authenticated<'_>) -> Result<(), Problem> {
        let sessions = state
            .sessions
            .as_ref()
            .ok_or(Problem::NotFound)?
            .try_lock()
            .map_err(|_| Problem::Unavailable)?;
        let session =
            &sessions.control.sessions[sessions.index(&self.id).ok_or(Problem::NotFound)?];
        sessions.authorize(user, self.refs, Some(&session.authority), true)?;
        sessions.authorize(
            user,
            Sessions::refs(session),
            Some(&session.authority),
            true,
        )
    }
}

pub(super) struct Sessions {
    catalog: SessionCatalog,
    cursor_key: zeroize::Zeroizing<[u8; 32]>,
    control: Control,
    receipts: VecDeque<Receipt>,
    watches: watch::Registry,
}

pub(super) mod watch;
// Private owner only; no inbound dispatcher can start a stream.
mod intent;

impl Sessions {
    fn authorize_receipt_refs(
        &self,
        user: &Authenticated<'_>,
        old: &Receipt,
    ) -> Result<(), Problem> {
        self.authorize(user, old.refs, None, true)?;
        if let Some(graph) = old.graph.as_deref() {
            user.authorize(Operation::ReadGraph {
                graph,
                scope: Scope {
                    targets: &[],
                    sources: &[],
                    graphs: &[graph],
                },
            })?;
        }
        Ok(())
    }
    pub(super) fn new(catalog: SessionCatalog, instance: [u8; 16]) -> std::io::Result<Self> {
        let mut cursor_key = zeroize::Zeroizing::new([0; 32]);
        getrandom::fill(&mut *cursor_key)
            .map_err(|_| std::io::Error::other("local entropy unavailable"))?;
        Ok(Self {
            catalog,
            cursor_key,
            control: Control::new(instance),
            receipts: VecDeque::new(),
            watches: watch::Registry::default(),
        })
    }

    fn authorize(
        &self,
        user: &Authenticated<'_>,
        refs: References,
        session: Option<&SessionAuthority>,
        write: bool,
    ) -> Result<(), Problem> {
        let target = [&*self.catalog.targets[refs.target]];
        let mut sources = [""; MAX_SOURCE_SCOPES];
        let mut n = 0;
        for (dst, index) in sources.iter_mut().zip(refs.sources.indices()) {
            *dst = self.catalog.sources[index].id();
            n += 1;
        }
        let scope = Scope {
            targets: &target,
            sources: &sources[..n],
            graphs: &[],
        };
        user.authorize(match (session, write) {
            (Some(authority), true) => Operation::WriteSession { authority, scope },
            (Some(authority), false) => Operation::ReadSession { authority, scope },
            (None, true) => Operation::CreateSession(scope),
            (None, false) => Operation::ReadResources(scope),
        })?;
        Ok(())
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.control.sessions.iter().position(|s| s.id == id)
    }

    pub(super) fn set_read_share(
        &mut self,
        id: &str,
        reader: ControllerId,
        shared: bool,
    ) -> Result<(), crate::lan::AccessError> {
        use crate::lan::AccessError;
        let index = self.index(id).ok_or(AccessError::NotFound)?;
        let refs = Self::refs(&self.control.sessions[index]);
        let authority = &mut self.control.sessions[index].authority;
        let before = authority.visible(reader);
        if shared {
            authority
                .share_read(reader)
                .map_err(|_| AccessError::Unavailable)?;
        } else {
            authority.unshare(reader);
        }
        if before != authority.visible(reader) {
            self.watches.changed(
                id,
                authority,
                Some((reader, shared)),
                Some(refs),
                Some(refs),
            );
        }
        Ok(())
    }
    fn refs(session: &Session) -> References {
        References {
            target: session.target,
            sources: session
                .queue
                .iter()
                .fold(SourceScopes::default(), |mut scopes, e| {
                    scopes.insert(e.source.scope());
                    scopes
                }),
        }
    }
    fn receipt(&self, controller: ControllerId, key: [u8; 16]) -> Option<&Receipt> {
        self.receipts
            .iter()
            .find(|r| r.controller == controller && r.key == key)
    }
    fn tombstone(&self, id: &str) -> Option<&Receipt> {
        self.receipts
            .iter()
            .find(|r| r.id == id && matches!(r.kind, Committed::Deleted))
    }

    fn authorize_existing(
        &self,
        user: &Authenticated<'_>,
        controller: ControllerId,
        id: &str,
        extra: Option<SourceScope>,
        replay: bool,
    ) -> Result<(Option<usize>, References), Problem> {
        if let Some(i) = self.index(id) {
            let s = &self.control.sessions[i];
            let mut refs = Self::refs(s);
            if let Some(extra) = extra {
                refs.sources.insert(extra);
            }
            self.authorize(user, refs, Some(&s.authority), true)?;
            Ok((Some(i), refs))
        } else if replay {
            let tombstone = self
                .tombstone(id)
                .filter(|r| r.controller == controller)
                .ok_or(Problem::NotFound)?;
            let mut refs = tombstone.refs;
            if let Some(extra) = extra {
                refs.sources.insert(extra);
            }
            self.authorize(user, refs, None, true)?;
            Ok((None, refs))
        } else {
            Err(Problem::NotFound)
        }
    }

    fn read(
        &self,
        user: &Authenticated<'_>,
        controller: ControllerId,
        route: Route,
        now: Instant,
    ) -> Result<Reply, Problem> {
        if matches!(route, Route::List) {
            return Reply::json("200 OK", String::new(), &self.list_projection(user));
        }
        let id = match &route {
            Route::Get(id) | Route::Status(id) | Route::Changes(id, _) => id,
            _ => unreachable!(),
        };
        let s = &self.control.sessions[self.index(id).ok_or(Problem::NotFound)?];
        let refs = Self::refs(s);
        self.authorize(user, refs, Some(&s.authority), false)?;
        let hint = self.authorize(user, refs, Some(&s.authority), true).is_ok();
        let view = user.binding_revision();
        let revision = tag(id, controller, s.revision, view, hint);
        match route {
            Route::Get(_) => Reply::json(
                "200 OK",
                format!("ETag: {revision}\r\n"),
                &self.session_projection(s, controller, hint),
            ),
            Route::Status(_) => Reply::json(
                "200 OK",
                String::new(),
                &Self::status_projection(s, &revision),
            ),
            Route::Changes(_, after) => {
                let after = after
                    .filter(|s| {
                        (1..=128).contains(&s.len())
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                    .ok_or(Problem::Invalid)?;
                let r = cursor_revision(&after).ok_or(Problem::CursorExpired)?;
                use subtle::ConstantTimeEq as _;
                if !bool::from(
                    cursor(&self.cursor_key, &s.id, controller, r)
                        .as_bytes()
                        .ct_eq(after.as_bytes()),
                ) {
                    return Err(Problem::CursorExpired);
                }
                let boundary = s
                    .changes
                    .iter()
                    .position(|&(candidate, at)| {
                        candidate == r
                            && (r == s.revision || now.saturating_duration_since(at) < MAX_AGE)
                    })
                    .ok_or(Problem::CursorExpired)?;
                let mut next = after;
                let events: Vec<_> = s
                    .changes
                    .iter()
                    .skip(boundary + 1)
                    .take(32)
                    .map(|&(r, _)| {
                        next = cursor(&self.cursor_key, &s.id, controller, r);
                        json!({"cursor":next,"revision":tag(&s.id, controller, r, view, hint)})
                    })
                    .collect();
                Reply::json(
                    "200 OK",
                    String::new(),
                    &json!({"events":events,"nextCursor":next,"hasMore":s.changes.len() > boundary + 33}),
                )
            }
            _ => unreachable!(),
        }
    }

    fn list_projection(&self, user: &Authenticated<'_>) -> serde_json::Value {
        let ids: Vec<_> = self
            .control
            .sessions
            .iter()
            .filter(|s| {
                self.authorize(user, Self::refs(s), Some(&s.authority), false)
                    .is_ok()
            })
            .map(|s| &s.id)
            .collect();
        json!({"sessionIds":ids})
    }

    fn session_projection(
        &self,
        s: &Session,
        controller: ControllerId,
        hint: bool,
    ) -> serde_json::Value {
        let entries: Vec<_> = s
            .queue
            .iter()
            .map(|e| json!({"id":e.id,"sourceId":e.source.id()}))
            .collect();
        let (state, entry, generation) = Self::commanded(s);
        json!({"id":s.id,"targetSetId":self.catalog.targets[s.target],"commandedState":state,"activeEntryId":entry,"contentGeneration":generation,"controlAllowed":hint && s.active.is_none(),"queue":entries,"cursor":cursor(&self.cursor_key, &s.id, controller, s.revision)})
    }

    fn status_projection(s: &Session, revision: &str) -> serde_json::Value {
        let (state, entry, generation) = Self::commanded(s);
        json!({"sessionId":s.id,"controlRevision":revision,"commandedState":state,"activeEntryId":entry,"contentGeneration":generation,"presentation":{"state":"unknown"}})
    }

    fn commanded(s: &Session) -> (&'static str, Option<&str>, Option<&str>) {
        s.active.as_ref().map_or(("stopped", None, None), |a| {
            ("playing", Some(&a.entry), Some(&a.generation))
        })
    }

    fn write(&mut self, ctx: &Request<'_>, write: Write<'_>) -> Result<WriteResult, Problem> {
        let Request {
            user,
            controller,
            now,
            instance,
            pre,
            app,
        } = *ctx;
        while self
            .receipts
            .front()
            .is_some_and(|r| now.saturating_duration_since(r.at) >= MAX_AGE)
        {
            self.receipts.pop_front();
        }
        let key = pre.key.as_deref().and_then(uuid).ok_or(Problem::Invalid)?;
        let (id, index, refs, edit, encode) = match write {
            Write::Create(create) => {
                if !core::valid_id(&create.target_set_id) {
                    return Err(Problem::Invalid);
                }
                let target = self
                    .catalog
                    .targets
                    .binary_search_by(|id| id.as_ref().cmp(&create.target_set_id))
                    .map_err(|_| Problem::NotFound)?;
                let refs = References {
                    target,
                    sources: SourceScopes::default(),
                };
                self.authorize(user, refs, None, true)?;
                let supplied = pre
                    .instance
                    .as_deref()
                    .filter(|id| core::valid_id(id))
                    .ok_or(Problem::Invalid)?;
                (
                    None,
                    None,
                    refs,
                    None,
                    serde_json::to_vec(&("create", supplied, create)),
                )
            }
            Write::Edit(id, command) => {
                let extra = if let Command::Enqueue { source_id, .. } = command {
                    if !core::valid_id(source_id) {
                        return Err(Problem::Invalid);
                    }
                    Some(self.catalog.source(source_id).ok_or(Problem::NotFound)?)
                } else {
                    None
                };
                let (index, refs) = self.authorize_existing(
                    user,
                    controller,
                    id,
                    extra.map(SourceRef::scope),
                    self.receipt(controller, key).is_some(),
                )?;
                let revision = pre.revision.as_deref().ok_or(Problem::Precondition)?;
                if !valid_revision(revision) {
                    return Err(Problem::Invalid);
                }
                let edit = command.edit(extra)?;
                (
                    Some(id),
                    index,
                    refs,
                    edit,
                    serde_json::to_vec(&("edit", id, revision, command)),
                )
            }
            Write::Delete(id) => {
                let (index, refs) = self.authorize_existing(
                    user,
                    controller,
                    id,
                    None,
                    self.receipt(controller, key).is_some(),
                )?;
                let revision = pre.revision.as_deref().ok_or(Problem::Precondition)?;
                if !valid_revision(revision) {
                    return Err(Problem::Invalid);
                }
                (
                    Some(id),
                    index,
                    refs,
                    None,
                    serde_json::to_vec(&("delete", id, revision)),
                )
            }
        };
        let digest: [u8; 32] = Sha256::digest(encode.map_err(|_| Problem::Unavailable)?).into();
        if let Some(old) = self.receipt(controller, key) {
            self.authorize_existing(user, controller, &old.id, None, true)?;
            self.authorize_receipt_refs(user, old)?;
            return if app.is_none() && old.socket.is_none() && old.binding == digest {
                Ok(WriteResult {
                    id: old.id.clone(),
                    kind: old.kind,
                    view: old.view,
                })
            } else {
                Err(Problem::IdempotencyConflict)
            };
        }
        if id.is_none() && pre.instance.as_deref() != Some(instance) {
            return Err(Problem::EngineChanged);
        }
        let view = user.binding_revision();
        let replay_full = self.receipts.len() >= 1024
            || self
                .receipts
                .iter()
                .filter(|r| r.controller == controller)
                .count()
                >= 64;
        if let Some((socket, _, _)) = app {
            if replay_full {
                return Err(Problem::ReplayCapacity);
            }
            self.receipts.push_back(Receipt {
                at: now,
                controller,
                key,
                binding: digest,
                id: id.expect("app edit ID").to_owned(),
                refs,
                kind: Committed::Rejected,
                view,
                socket: Some(socket),
                graph: None,
            });
        }
        if let Some(index) = index {
            let s = &self.control.sessions[index];
            if pre.revision.as_deref()
                != Some(tag(&s.id, controller, s.revision, view, true).as_str())
            {
                return Err(Problem::StaleRevision);
            }
        }
        if replay_full {
            return Err(Problem::ReplayCapacity);
        }
        let before = index.map(|i| Self::refs(&self.control.sessions[i]));
        let now = if let Some((_, deadline, state)) = app {
            let fresh = ClockSample::now()?;
            if fresh.monotonic >= user.deadline() || !state.identity.valid_at(fresh.unix_seconds) {
                return Err(Problem::Unauthenticated);
            }
            if fresh.monotonic >= deadline {
                return Err(Problem::Unavailable);
            }
            fresh.monotonic
        } else {
            now
        };
        // No awaits or recoverable fallible allocations between commit and receipt.
        let (id, kind) = match write {
            Write::Create(_) => (
                self.control
                    .create(refs.target, SessionAuthority::new(controller), now)?
                    .id
                    .clone(),
                Committed::Created,
            ),
            Write::Edit(..) => {
                let edit = edit.ok_or(Problem::CapabilityUnsupported)?;
                let s = self
                    .control
                    .edit(index.ok_or(Problem::NotFound)?, edit, now)?;
                (s.id.clone(), Committed::Edited(s.revision))
            }
            Write::Delete(_) => {
                if self.control.sessions[index.ok_or(Problem::NotFound)?]
                    .active
                    .is_some()
                {
                    return Err(Problem::InvalidState);
                }
                let deleted = self
                    .control
                    .sessions
                    .remove(index.ok_or(Problem::NotFound)?);
                self.watches
                    .changed(&deleted.id, &deleted.authority, None, before, None);
                (deleted.id, Committed::Deleted)
            }
        };
        if let Some(i) = self.index(&id) {
            let session = &self.control.sessions[i];
            self.watches.changed(
                &id,
                &session.authority,
                None,
                before,
                Some(Self::refs(session)),
            );
        }
        let receipt = Receipt {
            at: now,
            controller,
            key,
            binding: digest,
            id: id.clone(),
            refs,
            kind,
            view,
            socket: app.map(|(socket, _, _)| socket),
            graph: None,
        };
        if app.is_some() {
            *self.receipts.back_mut().expect("reserved key") = receipt;
        } else {
            self.receipts.push_back(receipt);
        }
        Ok(WriteResult { id, kind, view })
    }
}

impl Command {
    fn edit<'a>(&'a self, source: Option<&'a SourceRef>) -> Result<Option<Edit<'a>>, Problem> {
        fn id(value: &str) -> Result<&str, Problem> {
            if core::valid_id(value) {
                Ok(value)
            } else {
                Err(Problem::Invalid)
            }
        }
        fn anchor(value: &Anchor) -> Result<Option<&str>, Problem> {
            value.0.as_deref().map(id).transpose()
        }
        Ok(match self {
            Self::Enqueue {
                source_id,
                before_entry_id,
            } => {
                id(source_id)?;
                Some(Edit::Enqueue {
                    source: source.ok_or(Problem::NotFound)?,
                    before: anchor(before_entry_id)?,
                })
            }
            Self::Move {
                entry_id,
                before_entry_id,
            } => Some(Edit::Move {
                entry: id(entry_id)?,
                before: anchor(before_entry_id)?,
            }),
            Self::Remove { entry_id } => Some(Edit::Remove {
                entry: id(entry_id)?,
            }),
            Self::Play { entry_id } => {
                id(entry_id)?;
                None
            }
            Self::Seek { position_ms } if *position_ms > 9_007_199_254_740_991 => {
                return Err(Problem::Invalid)
            }
            _ => None,
        })
    }
}

enum Write<'a> {
    Create(&'a Create),
    Edit(&'a str, &'a Command),
    Delete(&'a str),
}
struct Request<'a> {
    user: &'a Authenticated<'a>,
    controller: ControllerId,
    instance: &'a str,
    now: Instant,
    pre: &'a Preconditions,
    app: Option<([u8; 16], Instant, &'a State)>,
}

impl Committed {
    fn reply(
        self,
        key: &[u8; 32],
        id: &str,
        controller: ControllerId,
        view: u64,
    ) -> Result<Reply, Problem> {
        let (status, headers, revision) = match self {
            Self::Created => ("201 Created", format!("Location: /v1/sessions/{id}\r\n"), 0),
            Self::Edited(rev) => ("200 OK", String::new(), rev),
            Self::Deleted => {
                return Ok(Reply {
                    status: "204 No Content",
                    headers: String::new(),
                    body: Vec::new(),
                })
            }
            Self::Rejected | Self::Started(_) => return Err(Problem::IdempotencyConflict),
        };
        Reply::json(
            status,
            headers,
            &json!({"sessionId":id,"cursor":cursor(key, id, controller, revision),"revision":tag(id, controller, revision, view, true)}),
        )
    }
}

fn cursor(key: &[u8; 32], id: &str, controller: ControllerId, rev: u64) -> String {
    use hmac::Mac as _;
    let mut mac = hmac::Hmac::<Sha256>::new_from_slice(key).expect("32-byte HMAC key");
    mac.update(b"cassist/v1/session-cursor\0");
    mac.update(&rev.to_be_bytes());
    mac.update(controller.wire().as_bytes());
    mac.update(id.as_bytes());
    format!(
        "{:016x}{}",
        rev,
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    )
}
fn cursor_revision(cursor: &str) -> Option<u64> {
    if cursor.len() != 59 {
        return None;
    }
    u64::from_str_radix(cursor.get(..16)?, 16).ok()
}
fn tag(id: &str, controller: ControllerId, rev: u64, view: u64, hint: bool) -> String {
    let mut hash = Sha256::new();
    hash.update([u8::from(hint)]);
    hash.update(rev.to_be_bytes());
    hash.update(view.to_be_bytes());
    hash.update(controller.wire());
    hash.update(id);
    format!("\"{}\"", URL_SAFE_NO_PAD.encode(hash.finalize()))
}
fn valid_revision(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .is_some_and(core::valid_id)
}
fn uuid(value: &str) -> Option<[u8; 16]> {
    let s = value.as_bytes();
    if s.len() != 36 || s[14] != b'4' || !matches!(s[19], b'8' | b'9' | b'a' | b'b') {
        return None;
    }
    let mut result = [0; 16];
    let mut n = 0;
    for (i, &c) in s.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return None;
            }
            continue;
        }
        let byte = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => return None,
        };
        result[n / 2] = (result[n / 2] << 4) | byte;
        n += 1;
    }
    Some(result)
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Problem> {
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(Problem::Invalid);
    }
    serde_json::from_slice(body).map_err(|_| Problem::Invalid)
}

pub(super) fn dispatch(
    state: &State,
    bearer: &Secret,
    route: Route,
    pre: Preconditions,
    body: &[u8],
) -> Result<Reply, Problem> {
    let mut authority = state.authority()?;
    let now = ClockSample::now()?;
    if !state.identity.valid_at(now.unix_seconds) {
        return Err(Problem::Unavailable);
    }
    let user = authority.authenticate(now, bearer)?;
    let auth = user.authorize(Operation::ReadEngine)?;
    let mut sessions = state
        .sessions
        .as_ref()
        .ok_or(Problem::NotFound)?
        .lock()
        .map_err(|_| Problem::Unavailable)?;
    let ctx = Request {
        user: &user,
        controller: auth.controller_id,
        instance: &state.instance,
        now: now.monotonic,
        pre: &pre,
        app: None,
    };
    let result = match route {
        Route::Create => sessions.write(&ctx, Write::Create(&parse(body)?)),
        Route::Edit(id) => sessions.write(&ctx, Write::Edit(&id, &parse_command(body)?)),
        Route::Delete(id) => sessions.write(&ctx, Write::Delete(&id)),
        route => return sessions.read(&user, auth.controller_id, route, now.monotonic),
    }?;
    result.kind.reply(
        &sessions.cursor_key,
        &result.id,
        auth.controller_id,
        result.view,
    )
}

/// Call under the exact upgraded authority lock. The nonblocking sessions
/// acquisition is the mutation reservation; no task waits or detaches.
pub(super) fn app_command(
    state: &State,
    user: &Authenticated<'_>,
    controller: ControllerId,
    socket: [u8; 16],
    deadline: Instant,
    body: AppCommand,
) -> Result<AppReceipt, Problem> {
    use std::sync::TryLockError;
    if !core::valid_id(&body.session_id)
        || !valid_revision(&body.if_match)
        || uuid(&body.idempotency_key).is_none()
    {
        return Err(Problem::Invalid);
    }
    if !matches!(
        body.command,
        Command::Enqueue { .. } | Command::Move { .. } | Command::Remove { .. }
    ) {
        return Err(Problem::CapabilityUnsupported);
    }
    let mut sessions = state
        .sessions
        .as_ref()
        .ok_or(Problem::CapabilityUnsupported)?
        .try_lock()
        .map_err(|e| match e {
            TryLockError::WouldBlock => Problem::RateLimited,
            TryLockError::Poisoned(_) => Problem::Unavailable,
        })?;
    let now = ClockSample::now()?;
    if !state.identity.valid_at(now.unix_seconds) || now.monotonic >= user.deadline() {
        return Err(Problem::Unauthenticated);
    }
    let pre = Preconditions {
        revision: Some(body.if_match),
        key: Some(body.idempotency_key),
        instance: None,
    };
    let ctx = Request {
        user,
        controller,
        instance: &state.instance,
        now: now.monotonic,
        pre: &pre,
        app: Some((socket, deadline, state)),
    };
    let result = sessions.write(&ctx, Write::Edit(&body.session_id, &body.command))?;
    let Committed::Edited(rev) = result.kind else {
        unreachable!("only app edit")
    };
    let refs = sessions
        .receipts
        .back()
        .expect("commit inserted receipt")
        .refs;
    let body = json!({"outcome":"accepted","receipt":{"sessionId":result.id,
        "revision":tag(&result.id, controller, rev, result.view, true),
        "cursor":cursor(&sessions.cursor_key, &result.id, controller, rev)}});
    Ok(AppReceipt {
        body,
        fence: CommandFence {
            id: result.id,
            refs,
        },
    })
}

pub(super) struct CapabilityScope {
    pub(super) permission: Permission,
    /// False also for a player controller, so that its reply does not tell
    /// whether this engine has sessions.
    pub(super) sessions: bool,
    pub(super) targets: Vec<Box<str>>,
    pub(super) provider_library: Option<&'static str>,
}

pub(super) fn capabilities(state: &State, bearer: &Secret) -> Result<CapabilityScope, Problem> {
    let mut authority = state.authority()?;
    let now = ClockSample::now()?;
    if !state.identity.valid_at(now.unix_seconds) {
        return Err(Problem::Unavailable);
    }
    let user = authority.authenticate(now, bearer)?;
    let auth = super::app_client(&user)?;
    if super::only_player(&user) {
        return Ok(CapabilityScope {
            permission: auth.permission,
            sessions: false,
            targets: Vec::new(),
            provider_library: None,
        });
    }
    let mut targets = Vec::new();
    if let Some(sessions) = &state.sessions {
        let sessions = sessions.lock().map_err(|_| Problem::Unavailable)?;
        for (index, id) in sessions.catalog.targets.iter().enumerate() {
            if sessions
                .authorize(
                    &user,
                    References {
                        target: index,
                        sources: SourceScopes::default(),
                    },
                    None,
                    false,
                )
                .is_ok()
            {
                targets.push(id.clone());
            }
        }
    }
    Ok(CapabilityScope {
        permission: auth.permission,
        sessions: state.sessions.is_some(),
        targets,
        provider_library: state
            .library
            .as_ref()
            .map(|library| library.capability(&user)),
    })
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn catalog_order_pins_instance_identity_and_last_acl_bit() {
        let ids: Vec<_> = (0..MAX_SOURCE_SCOPES)
            .rev()
            .map(|i| format!("source{i:03}"))
            .collect();
        let names: Vec<_> = ids.iter().map(String::as_str).collect();
        let catalog = SessionCatalog::new(&[], &names).unwrap();
        let other = SessionCatalog::new(&[], &names).unwrap();
        let source = catalog.source("source127").unwrap();
        assert_eq!(source.scope(), SourceScope(127));
        assert!(source.same(catalog.source_for_scope(source.scope()).unwrap()));
        assert!(!source.same(other.source_for_scope(source.scope()).unwrap()));
        let mut scopes = SourceScopes::default();
        scopes.insert(source.scope());
        assert_eq!(scopes.indices().collect::<Vec<_>>(), [127]);
        assert!(scopes.includes(scopes));
        assert!(!SourceScopes::default().includes(scopes));
    }

    #[test]
    fn queue_pins_do_not_grow_rows_or_retain_removed_entries() {
        use std::mem::size_of;

        assert_eq!(size_of::<SourceRef>(), size_of::<usize>());
        assert_eq!(size_of::<core::Entry>(), size_of::<(String, usize)>());
        assert_eq!(size_of::<SourceScopes>(), size_of::<u128>());
        let catalog = SessionCatalog::new(&[], &["synthetic-source"]).unwrap();
        let source = catalog.source("synthetic-source").unwrap();
        let mut queue = Vec::with_capacity(core::MAX_QUEUE * core::MAX_SESSIONS);
        for _ in 0..core::MAX_QUEUE * core::MAX_SESSIONS {
            queue.push(core::Entry {
                id: String::new(),
                source: source.clone(),
            });
        }
        assert_eq!(Arc::strong_count(&source.0), 1 + queue.len());
        let mut scopes = SourceScopes::default();
        scopes.insert(source.scope());
        drop(queue);
        assert_eq!(Arc::strong_count(&source.0), 1);
        assert!(scopes.includes(scopes));
        println!(
            "entry={} B identity={} B queue cap={} B scope mask={} B",
            size_of::<core::Entry>(),
            size_of::<SourceIdentity>(),
            core::MAX_QUEUE * core::MAX_SESSIONS * size_of::<core::Entry>(),
            size_of::<SourceScopes>()
        );
    }

    #[test]
    #[ignore = "manual constrained release-mode queue lock measurement"]
    fn full_queue_scope_and_pin_lock_cost() {
        use std::{hint::black_box, sync::Mutex};

        const ITERATIONS: u32 = 200_000;
        let catalog = SessionCatalog::new(&[], &["synthetic-source"]).unwrap();
        let source = catalog.source("synthetic-source").unwrap();
        let rows = Mutex::new(
            (0..core::MAX_QUEUE)
                .map(|_| core::Entry {
                    id: String::new(),
                    source: source.clone(),
                })
                .collect::<Vec<_>>(),
        );
        let old_rows = Mutex::new(
            (0..core::MAX_QUEUE)
                .map(|_| (String::new(), 0usize))
                .collect::<Vec<_>>(),
        );
        let start = Instant::now();
        for _ in 0..ITERATIONS {
            let queue = old_rows.lock().unwrap();
            let bits = queue
                .iter()
                .fold(0u128, |bits, entry| bits | (1 << entry.1));
            black_box(bits);
            black_box(queue[0].1);
        }
        let old = start.elapsed() / ITERATIONS;
        let start = Instant::now();
        for _ in 0..ITERATIONS {
            let queue = rows.lock().unwrap();
            let scopes = queue
                .iter()
                .fold(SourceScopes::default(), |mut scopes, entry| {
                    scopes.insert(entry.source.scope());
                    scopes
                });
            black_box(scopes);
            black_box(queue[0].source.clone());
        }
        let pinned = start.elapsed() / ITERATIONS;
        println!(
            "128-row mask + one copy/clone/drop, uncontended lock: index={old:?} pin={pinned:?}"
        );
    }
}
