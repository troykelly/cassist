//! Internal root-only provider browsing. Provider calls never hold LAN authority.
use super::{http::Problem, State};
use crate::{
    audiobookshelf as abs, emby,
    lan::{Authenticated, ClockSample, ControllerId, InvalidScope, Operation, Secret},
    session_control::valid_id,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac as _};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

const PAGE: usize = 32;
const MAX_ROOTS: usize = 64;
const UPSTREAM_WINDOW: u32 = 100;
const CURSOR_AGE: u64 = 300;
pub(super) const PROVIDER_DEADLINE: Duration = Duration::from_secs(3);
const MAX_BROWSES: usize = 2;

pub enum LibraryAdapter {
    Audiobookshelf {
        client: Arc<abs::Client>,
        roots: Vec<abs::Id>,
    },
    Emby {
        client: Arc<emby::Client>,
        roots: Vec<emby::Id>,
    },
}

pub struct LibraryAccount {
    alias: Box<str>,
    label: Box<str>,
    adapter: LibraryAdapter,
}

impl LibraryAccount {
    /// The alias names this private account in LAN ACLs; it never goes on the wire.
    /// Every allowlisted upstream root must be expressly provisioned for this mapping.
    pub fn new(alias: &str, label: &str, adapter: LibraryAdapter) -> Result<Self, InvalidScope> {
        let count = match &adapter {
            LibraryAdapter::Audiobookshelf { roots, .. } => roots.len(),
            LibraryAdapter::Emby { roots, .. } => roots.len(),
        };
        if !(1..=MAX_ROOTS).contains(&count) {
            return Err(InvalidScope);
        }
        let roots: Vec<&str> = match &adapter {
            LibraryAdapter::Audiobookshelf { roots, .. } => {
                roots.iter().map(abs::Id::as_str).collect()
            }
            LibraryAdapter::Emby { roots, .. } => roots.iter().map(emby::Id::as_str).collect(),
        };
        if !valid_id(alias)
            || !display(label)
            || label == alias
            || roots
                .iter()
                .enumerate()
                .any(|(i, id)| label == *id || roots[..i].contains(id))
        {
            return Err(InvalidScope);
        }
        Ok(Self {
            alias: alias.into(),
            label: label.into(),
            adapter,
        })
    }

    fn kind(&self) -> &'static str {
        match self.adapter {
            LibraryAdapter::Audiobookshelf { .. } => "audiobookshelf",
            LibraryAdapter::Emby { .. } => "emby",
        }
    }

    async fn roots(&self) -> Result<Vec<Root>, Problem> {
        match &self.adapter {
            LibraryAdapter::Audiobookshelf { client, roots } => Ok(client
                .libraries()
                .await
                .map_err(abs_error)?
                .into_iter()
                .filter(|library| roots.contains(&library.id))
                .map(Root::Abs)
                .collect()),
            LibraryAdapter::Emby { client, roots } => Ok(client
                .libraries()
                .await
                .map_err(emby_error)?
                .into_iter()
                .filter(|library| roots.contains(library.reference.id()))
                .map(Root::Emby)
                .collect()),
        }
    }

    async fn children(&self, root: &Root, detail: bool, nested: bool) -> Result<Vec<Row>, Problem> {
        match (&self.adapter, root) {
            (LibraryAdapter::Audiobookshelf { client, .. }, Root::Abs(root)) => {
                if root.media_type == abs::MediaType::Other {
                    return Err(Problem::CapabilityUnsupported);
                }
                let page = client
                    .items(&root.id, 0, UPSTREAM_WINDOW)
                    .await
                    .map_err(abs_error)?;
                if page.next_page.is_some() || page.total as usize != page.items.len() {
                    return Err(Problem::Unavailable);
                }
                if page
                    .items
                    .iter()
                    .any(|item| item.media_type != root.media_type)
                {
                    return Err(Problem::Unavailable);
                }
                Ok(page
                    .items
                    .into_iter()
                    .map(|item| {
                        let navigation = (nested
                            && item.media_type == abs::MediaType::Podcast
                            && item.availability_confirmed
                            && item.id.as_str() != "batch"
                            && item.id != root.id)
                            .then(|| Navigation::Podcast {
                                root: root.id.clone(),
                                item: item.id.clone(),
                            });
                        Row {
                            raw: item.id.as_str().into(),
                            kind: match item.media_type {
                                abs::MediaType::Book => "audiobook",
                                abs::MediaType::Podcast => "podcast",
                                abs::MediaType::Other => "other",
                            },
                            // The enclosing provider library ID is private on
                            // both transports, regardless of item kind or
                            // whether nested navigation is negotiated.
                            title: item.title.filter(|title| !title.contains(root.id.as_str())),
                            duration: None,
                            children: if navigation.is_some() {
                                "available"
                            } else {
                                "unsupported"
                            },
                            detail: None,
                            navigation,
                        }
                    })
                    .collect())
            }
            (LibraryAdapter::Emby { client, .. }, Root::Emby(root)) => {
                let page = client
                    .children(
                        &root.reference,
                        emby::PageRequest::new(0, UPSTREAM_WINDOW).map_err(emby_error)?,
                    )
                    .await
                    .map_err(emby_error)?;
                if page.next_offset.is_some()
                    || page.navigation_limited
                    || page.reported_total as usize != page.items.len()
                {
                    return Err(Problem::Unavailable);
                }
                Ok(page
                    .items
                    .into_iter()
                    .map(|item| {
                        let music = nested
                            .then(|| emby::PhysicalMusic::from_root(&root.reference, &item))
                            .flatten();
                        Row {
                            detail: detail
                                .then(|| emby::DirectAudio::from_child(&root.reference, &item))
                                .flatten()
                                .map(DetailTarget::Direct),
                            raw: item.reference.id().as_str().into(),
                            kind: emby_kind(item.reference.kind()),
                            // Match nested browse and detail: even short opaque root IDs
                            // can suppress incidental text; don't infer token boundaries.
                            title: item
                                .name
                                .filter(|name| !name.contains(root.reference.id().as_str())),
                            duration: item
                                .runtime_ticks
                                .map(|n| n / 10_000)
                                .filter(|&n| n <= 9_007_199_254_740_991),
                            children: if music.is_some() {
                                "available"
                            } else {
                                "unsupported"
                            },
                            navigation: music.map(Navigation::Music),
                        }
                    })
                    .collect())
            }
            _ => Err(Problem::Unavailable),
        }
    }
}

pub struct LibraryCatalog(Library);
impl LibraryCatalog {
    pub fn new(mut accounts: Vec<LibraryAccount>) -> io::Result<Self> {
        if !(1..=16).contains(&accounts.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid library account count",
            ));
        }
        accounts.sort_unstable_by(|a, b| a.alias.cmp(&b.alias));
        if accounts
            .windows(2)
            .any(|pair| pair[0].alias == pair[1].alias)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid library accounts",
            ));
        }
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *key).map_err(|_| io::Error::other("local entropy unavailable"))?;
        Ok(Self(Library {
            key,
            accounts,
            epoch: Instant::now(),
            active: tokio::sync::Semaphore::new(MAX_BROWSES),
        }))
    }
    pub(super) fn into_inner(self) -> Library {
        self.0
    }
}

pub(super) struct Library {
    key: Zeroizing<[u8; 32]>,
    accounts: Vec<LibraryAccount>,
    epoch: Instant,
    active: tokio::sync::Semaphore,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    controller: ControllerId,
    revision: u64,
    connection: Option<[u8; 16]>,
}

impl View {
    fn new(user: &Authenticated<'_>, connection: Option<[u8; 16]>) -> Result<Self, Problem> {
        Ok(Self {
            controller: user.authorize(Operation::ReadEngine)?.controller_id,
            revision: user.binding_revision(),
            connection,
        })
    }
}

impl Library {
    pub(super) fn detail_available(&self, user: &Authenticated<'_>) -> bool {
        self.accounts.iter().any(|a| {
            matches!(a.adapter, LibraryAdapter::Emby { .. }) && user.library_account(&a.alias)
        })
    }

    pub(super) fn capability(&self, user: &Authenticated<'_>) -> &'static str {
        if self.accounts.iter().any(|a| user.library_account(&a.alias)) {
            "available"
        } else {
            "unavailable"
        }
    }

    fn tag(&self, purpose: &[u8], view: View, fields: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(&*self.key).expect("valid key");
        mac.update(purpose);
        mac.update(&view.revision.to_be_bytes());
        mac.update(view.controller.wire().as_bytes());
        if let Some(connection) = view.connection {
            mac.update(b"app-wss-v1");
            mac.update(&connection);
        }
        for f in fields {
            mac.update(&(f.len() as u32).to_be_bytes());
            mac.update(f);
        }
        mac.finalize().into_bytes().into()
    }

    fn reference(
        &self,
        view: View,
        account: usize,
        kind: RefKind,
        parent: &str,
        raw: &str,
    ) -> String {
        // Index is an internal routing hint covered by the MAC, not authority.
        // It only selects a candidate in the local configuration, never a URL.
        let mut id = [0u8; 18];
        id[0] = account as u8;
        id[1] = kind as u8;
        let tag = self.tag(b"ref", view, &[&id[..2], parent.as_bytes(), raw.as_bytes()]);
        id[2..].copy_from_slice(&tag[..16]);
        URL_SAFE_NO_PAD.encode(id)
    }

    fn account(
        &self,
        user: &Authenticated<'_>,
        view: View,
        id: &str,
        kind: RefKind,
    ) -> Result<usize, Problem> {
        let mut bytes = [0; 18];
        if id.len() != 24
            || URL_SAFE_NO_PAD.decode_slice(id, &mut bytes).ok() != Some(18)
            || bytes[1] != kind as u8
        {
            return Err(Problem::NotFound);
        }
        let index = usize::from(bytes[0]);
        let account = self
            .accounts
            .get(index)
            .filter(|a| user.library_account(&a.alias))
            .ok_or(Problem::NotFound)?;
        let matches = |raw: &str| {
            bool::from(
                id.as_bytes()
                    .ct_eq(self.reference(view, index, kind, "", raw).as_bytes()),
            )
        };
        let found = match (&account.adapter, kind) {
            (_, RefKind::Provider) => matches(&account.alias),
            (LibraryAdapter::Audiobookshelf { roots, .. }, RefKind::Root) => {
                roots.iter().any(|r| matches(r.as_str()))
            }
            (LibraryAdapter::Emby { roots, .. }, RefKind::Root) => {
                roots.iter().any(|r| matches(r.as_str()))
            }
            (_, RefKind::Child) => false,
        };
        if !found {
            return Err(Problem::NotFound);
        }
        Ok(index)
    }

    fn providers(&self, user: &Authenticated<'_>, view: View) -> serde_json::Value {
        let rows: Vec<_> = self.accounts.iter().enumerate().filter(|(_, a)| user.library_account(&a.alias)).map(|(i, a)| json!({
            "id":self.reference(view,i,RefKind::Provider,"",&a.alias),"kind":a.kind(),"label":a.label,
            "features":{"browse":"available","search":"unsupported","continueListening":"unsupported","artwork":"unsupported","resolve":"unsupported"}
        })).collect();
        json!({"providers":rows})
    }

    // Reject only impossible continuations. These untrusted fields cannot select
    // provider work or authorize a page. Use public ceilings, not account sizes.
    fn admit_page(
        &self,
        after: Option<&str>,
        at: Instant,
        limit: usize,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, Problem> {
        if let Some(after) = after {
            let mut raw = [0; 42];
            if after.len() != 56 || URL_SAFE_NO_PAD.decode_slice(after, &mut raw).ok() != Some(42) {
                return Err(Problem::CursorExpired);
            }
            let issued = u64::from_be_bytes(raw[..8].try_into().expect("fixed cursor"));
            let start = usize::from(u16::from_be_bytes([raw[8], raw[9]]));
            let now = at.saturating_duration_since(self.epoch).as_secs();
            if issued > now
                || now - issued >= CURSOR_AGE
                || start == 0
                || start >= limit
                || !start.is_multiple_of(PAGE)
            {
                return Err(Problem::CursorExpired);
            }
        }
        self.active.try_acquire().map_err(|_| Problem::RateLimited)
    }

    fn page(
        &self,
        query: PageQuery<'_>,
        mut rows: Vec<Projected>,
    ) -> Result<LibraryReply, Problem> {
        rows.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        if rows.windows(2).any(|w| w[0].id == w[1].id) {
            return Err(Problem::Unavailable);
        }
        let data = serde_json::to_vec(&rows).map_err(|_| Problem::Unavailable)?;
        let mut fingerprint = Sha256::new();
        fingerprint.update(data);
        if query.detail {
            fingerprint.update(
                rows.iter()
                    .map(|row| u8::from(row.detail.is_some()))
                    .collect::<Vec<_>>(),
            );
        }
        let fingerprint = fingerprint.finalize();
        let (start, issued) = if let Some(after) = query.after {
            let mut work = [0; 42];
            if after.len() != 56 || URL_SAFE_NO_PAD.decode_slice(after, &mut work).ok() != Some(42)
            {
                return Err(Problem::CursorExpired);
            }
            let issued = u64::from_be_bytes(work[..8].try_into().expect("fixed cursor"));
            let start = usize::from(u16::from_be_bytes([work[8], work[9]]));
            if issued > query.now
                || query.now - issued >= CURSOR_AGE
                || start == 0
                || start >= rows.len()
                || !bool::from(work[10..].ct_eq(&self.tag(
                    b"page",
                    query.view,
                    &[query.scope.as_bytes(), &work[..10], &fingerprint],
                )))
            {
                return Err(Problem::CursorExpired);
            }
            (start, issued)
        } else {
            (0, query.now)
        };
        let end = rows.len().min(start + PAGE);
        let next = (end < rows.len()).then(|| {
            let mut raw = [0u8; 42];
            raw[..8].copy_from_slice(&issued.to_be_bytes());
            raw[8..10].copy_from_slice(&(end as u16).to_be_bytes());
            let mac = self.tag(
                b"page",
                query.view,
                &[query.scope.as_bytes(), &raw[..10], &fingerprint],
            );
            raw[10..].copy_from_slice(&mac);
            URL_SAFE_NO_PAD.encode(raw)
        });
        let page = &rows[start..end];
        let mut body = json!({"providerId":query.provider,"items":page,"nextCursor":next});
        if query.provider != query.scope {
            body["itemId"] = json!(query.scope);
        }
        let mut locators = Vec::new();
        if query.detail {
            body["detailItemIds"] = json!(page
                .iter()
                .filter(|row| row.detail.is_some())
                .map(|row| &row.id)
                .collect::<Vec<_>>());
        }
        for row in rows.drain(start..end) {
            let target = row
                .navigation
                .map(LocatorTarget::Navigation)
                .or_else(|| row.detail.map(LocatorTarget::Audio));
            if let Some(target) = target {
                locators.push(Locator {
                    view: query.view,
                    account: query.account,
                    id: row.id,
                    target,
                });
            }
        }
        Ok(LibraryReply {
            body,
            locators,
            fence: query.view.connection.is_some().then_some(query.account),
        })
    }
}

struct PageQuery<'a> {
    view: View,
    provider: &'a str,
    scope: &'a str,
    after: Option<&'a str>,
    now: u64,
    detail: bool,
    account: usize,
}

pub(super) struct LibraryReply {
    pub(super) body: serde_json::Value,
    pub(super) locators: Vec<Locator>,
    pub(super) fence: Option<usize>,
}

#[derive(Clone)]
pub(super) struct Locator {
    view: View,
    account: usize,
    pub(super) id: String,
    target: LocatorTarget,
}

impl Locator {
    pub(super) fn is_podcast(&self) -> bool {
        matches!(
            self.target,
            LocatorTarget::Navigation(Navigation::Podcast { .. })
        )
    }
}

#[test]
fn cursor_admission_checks_grid_before_permits_and_page_rechecks_age() {
    let library = Library {
        key: Zeroizing::new([0; 32]),
        accounts: Vec::new(),
        epoch: Instant::now(),
        active: tokio::sync::Semaphore::new(1),
    };
    let view = View {
        controller: ControllerId::parse("AAAAAAAAAAAAAAAAAAAAAA").unwrap(),
        revision: 1,
        connection: None,
    };
    let page = |after: Option<&str>, now| {
        let rows = (0..33)
            .map(|i| {
                Row {
                    raw: i.to_string(),
                    title: None,
                    kind: "library",
                    duration: None,
                    children: "available",
                    detail: None,
                    navigation: None,
                }
                .project(i.to_string(), "provider", "alias")
            })
            .collect();
        library.page(
            PageQuery {
                view,
                provider: "provider",
                scope: "provider",
                after,
                now,
                detail: false,
                account: 0,
            },
            rows,
        )
    };
    let first = page(None, 1).unwrap();
    let after = first.body["nextCursor"].as_str();
    assert!(after.is_some());
    let at = |seconds| library.epoch + Duration::from_secs(seconds);
    let _held = library.admit_page(after, at(300), MAX_ROOTS).unwrap();
    assert!(page(after, 300).is_ok());
    assert!(matches!(page(after, 301), Err(Problem::CursorExpired)));
    for now in [0, 301] {
        assert!(matches!(
            library.admit_page(after, at(now), MAX_ROOTS),
            Err(Problem::CursorExpired)
        ));
    }
    for (limit, allowed) in [
        (MAX_ROOTS, &[32u16][..]),
        (UPSTREAM_WINDOW as usize, &[32, 64, 96][..]),
    ] {
        for start in 0u16..=128 {
            let mut raw = [0; 42];
            raw[8..10].copy_from_slice(&start.to_be_bytes());
            let token = URL_SAFE_NO_PAD.encode(raw);
            let result = library.admit_page(Some(&token), at(0), limit);
            if allowed.contains(&start) {
                assert!(matches!(result, Err(Problem::RateLimited)));
            } else {
                assert!(matches!(result, Err(Problem::CursorExpired)));
            }
        }
    }
}

#[test]
fn abs_podcast_locator_expires_without_renewal_on_read() {
    let mut locators = super::ws_library::Locators::default();
    let start = tokio::time::Instant::now();
    let controller = ControllerId::parse("AAAAAAAAAAAAAAAAAAAAAA").expect("valid fixture ID");
    let locator = Locator {
        view: View {
            controller,
            revision: 1,
            connection: Some([7; 16]),
        },
        account: 0,
        id: "synthetic-locator".into(),
        target: LocatorTarget::Navigation(Navigation::Podcast {
            root: abs::Id::new("podcast-root").unwrap(),
            item: abs::Id::new("podcast-item").unwrap(),
        }),
    };
    locators.publish(vec![locator], start);
    let expiry = start + std::time::Duration::from_secs(300);
    let (_, deadline) = locators
        .get(
            "synthetic-locator",
            expiry - std::time::Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(deadline, expiry);
    assert!(locators.get("synthetic-locator", expiry).is_none());
}

#[derive(Clone)]
enum LocatorTarget {
    Audio(DetailTarget),
    Navigation(Navigation),
}

#[derive(Clone)]
enum Navigation {
    Music(emby::PhysicalMusic),
    Podcast { root: abs::Id, item: abs::Id },
}

#[derive(Clone)]
enum DetailTarget {
    Direct(emby::DirectAudio),
    Nested(emby::NestedAudio),
}

impl DetailTarget {
    fn root_id(&self) -> &emby::Id {
        match self {
            Self::Direct(item) => item.root_id(),
            Self::Nested(item) => item.root_id(),
        }
    }

    fn item_id(&self) -> &emby::Id {
        match self {
            Self::Direct(item) => item.item_id(),
            Self::Nested(item) => item.item_id(),
        }
    }

    fn contains_ancestor(&self, value: &str) -> bool {
        match self {
            Self::Direct(item) => value.contains(item.root_id().as_str()),
            Self::Nested(item) => item.contains_reference(value),
        }
    }
}

pub(super) fn check_account(
    state: &State,
    user: &Authenticated<'_>,
    index: usize,
) -> Result<(), Problem> {
    state
        .library
        .as_ref()
        .and_then(|library| library.accounts.get(index))
        .filter(|account| user.library_account(&account.alias))
        .ok_or(Problem::NotFound)
        .map(|_| ())
}

pub(super) async fn detail(
    state: &State,
    bearer: &Secret,
    binding: (ControllerId, u64, [u8; 16]),
    locator: Locator,
    deadline: tokio::time::Instant,
) -> Result<LibraryReply, Problem> {
    let library = state.library.as_ref().ok_or(Problem::NotFound)?;
    let view = View {
        controller: binding.0,
        revision: binding.1,
        connection: Some(binding.2),
    };
    if locator.view != view {
        return Err(Problem::NotFound);
    }
    let LocatorTarget::Audio(target) = locator.target else {
        return Err(Problem::NotFound);
    };
    let configured = library
        .accounts
        .get(locator.account)
        .ok_or(Problem::NotFound)?;
    recheck(state, bearer, view, configured)?;
    let LibraryAdapter::Emby { client, roots } = &configured.adapter else {
        return Err(Problem::NotFound);
    };
    if !roots.contains(target.root_id()) {
        return Err(Problem::NotFound);
    }
    let _permit = library
        .active
        .try_acquire()
        .map_err(|_| Problem::RateLimited)?;
    let result = tokio::time::timeout_at(deadline, async {
        match &target {
            DetailTarget::Direct(item) => client.direct_audio_detail(item).await,
            DetailTarget::Nested(item) => client.nested_audio_detail(item).await,
        }
    })
    .await;
    recheck(state, bearer, view, configured)?;
    if tokio::time::Instant::now() >= deadline {
        return Err(Problem::Unavailable);
    }
    let detail = result
        .map_err(|_| Problem::Unavailable)?
        .map_err(|err| match err {
            emby::Error::Scope => Problem::NotFound,
            _ => emby_error(err),
        })?;
    let provider = library.reference(
        view,
        locator.account,
        RefKind::Provider,
        "",
        &configured.alias,
    );
    let raw = target.item_id().as_str();
    let description = detail.overview.filter(|value| {
        display(value)
            && !value.contains(raw)
            && !target.contains_ancestor(value)
            && !value.contains(configured.alias.as_ref())
    });
    let item = Row {
        raw: raw.into(),
        title: detail
            .title
            .filter(|value| !target.contains_ancestor(value)),
        kind: "song",
        duration: detail
            .runtime_ticks
            .map(|n| n / 10_000)
            .filter(|&n| n <= 9_007_199_254_740_991),
        children: "unsupported",
        detail: None,
        navigation: None,
    }
    .project(locator.id, &provider, &configured.alias);
    Ok(LibraryReply {
        body: json!({"kind":"emby","item":item,"description":description,"resume":{"state":"unavailable"},"chapters":"unsupported","versions":"unsupported","productionYear":null,"seriesTitle":null,"seasonNumber":null,"episodeNumber":null,"artists":[]}),
        locators: Vec::new(),
        fence: Some(locator.account),
    })
}

pub(super) async fn nested_children(
    state: &State,
    bearer: &Secret,
    binding: (ControllerId, u64, [u8; 16]),
    locator: Locator,
    after: Option<&str>,
    deadline: tokio::time::Instant,
    detail: bool,
) -> Result<LibraryReply, Problem> {
    let library = state.library.as_ref().ok_or(Problem::NotFound)?;
    let view = View {
        controller: binding.0,
        revision: binding.1,
        connection: Some(binding.2),
    };
    if locator.view != view {
        return Err(Problem::NotFound);
    }
    let configured = library
        .accounts
        .get(locator.account)
        .ok_or(Problem::NotFound)?;
    let at = recheck(state, bearer, view, configured)?;
    let LocatorTarget::Navigation(navigation) = &locator.target else {
        return Err(Problem::NotFound);
    };
    let Navigation::Music(path) = navigation else {
        let Navigation::Podcast { root, item } = navigation else {
            unreachable!()
        };
        return podcast_page(
            state, bearer, view, library, configured, &locator, root, item, after, at, deadline,
            detail,
        )
        .await;
    };
    let LibraryAdapter::Emby { client, roots } = &configured.adapter else {
        return Err(Problem::NotFound);
    };
    if !roots.contains(path.root_id()) {
        return Err(Problem::NotFound);
    }
    let _permit = library.admit_page(after, at, UPSTREAM_WINDOW as usize)?;
    let deadline = deadline.min(tokio::time::Instant::now() + PROVIDER_DEADLINE);
    if tokio::time::Instant::now() >= deadline {
        return Err(Problem::Unavailable);
    }
    let result = tokio::time::timeout_at(
        deadline,
        client.physical_music_children(
            path,
            emby::PageRequest::new(0, UPSTREAM_WINDOW).map_err(emby_error)?,
        ),
    )
    .await;
    recheck(state, bearer, view, configured)?;
    if tokio::time::Instant::now() >= deadline {
        return Err(Problem::Unavailable);
    }
    let page = result
        .map_err(|_| Problem::Unavailable)?
        .map_err(|error| match error {
            emby::Error::Scope => Problem::NotFound,
            _ => emby_error(error),
        })?;
    if page.next_offset.is_some()
        || page.navigation_limited
        || page.reported_total as usize != page.items.len()
    {
        return Err(Problem::Unavailable);
    }
    let provider = library.reference(
        view,
        locator.account,
        RefKind::Provider,
        "",
        &configured.alias,
    );
    let path = std::sync::Arc::new(path.clone());
    let rows = page
        .items
        .into_iter()
        .map(|item| {
            let music = path.extend(&item);
            let hint = if detail {
                emby::NestedAudio::from_child(&path, &item).map(DetailTarget::Nested)
            } else {
                None
            };
            let id = library.reference(
                view,
                locator.account,
                RefKind::Child,
                &locator.id,
                item.reference.id().as_str(),
            );
            Row {
                raw: item.reference.id().as_str().into(),
                title: item.name.filter(|name| !path.contains_reference(name)),
                kind: emby_kind(item.reference.kind()),
                duration: item
                    .runtime_ticks
                    .map(|n| n / 10_000)
                    .filter(|&n| n <= 9_007_199_254_740_991),
                children: if music.is_some() {
                    "available"
                } else {
                    "unsupported"
                },
                detail: hint,
                navigation: music.map(Navigation::Music),
            }
            .project(id, &provider, &configured.alias)
        })
        .collect();
    let now = ClockSample::now()?;
    library.page(
        PageQuery {
            view,
            provider: &provider,
            scope: &locator.id,
            after,
            now: now
                .monotonic
                .saturating_duration_since(library.epoch)
                .as_secs(),
            detail,
            account: locator.account,
        },
        rows,
    )
}

#[allow(clippy::too_many_arguments)]
async fn podcast_page(
    state: &State,
    bearer: &Secret,
    view: View,
    library: &Library,
    configured: &LibraryAccount,
    locator: &Locator,
    root: &abs::Id,
    item: &abs::Id,
    after: Option<&str>,
    at: Instant,
    deadline: tokio::time::Instant,
    detail: bool,
) -> Result<LibraryReply, Problem> {
    let LibraryAdapter::Audiobookshelf { client, roots } = &configured.adapter else {
        return Err(Problem::NotFound);
    };
    if !roots.contains(root) {
        return Err(Problem::NotFound);
    }
    // The bounded episode decoder also caps this listing at 100 rows.
    let _permit = library.admit_page(after, at, UPSTREAM_WINDOW as usize)?;
    let check = || -> Result<(), Problem> {
        recheck(state, bearer, view, configured)?;
        if tokio::time::Instant::now() >= deadline {
            return Err(Problem::Unavailable);
        }
        Ok(())
    };
    check()?;
    let result =
        tokio::time::timeout_at(deadline, client.scoped_podcast_episodes(root, item, check)).await;
    check()?;
    let episodes = result.map_err(|_| Problem::Unavailable)??;
    let provider = library.reference(
        view,
        locator.account,
        RefKind::Provider,
        "",
        &configured.alias,
    );
    let rows = episodes
        .into_iter()
        .map(|episode| {
            let raw = episode.id.as_str();
            let id = library.reference(view, locator.account, RefKind::Child, &locator.id, raw);
            Row {
                raw: raw.into(),
                title: episode.title.filter(|title| {
                    !title.contains(root.as_str()) && !title.contains(item.as_str())
                }),
                kind: "episode",
                duration: None,
                children: "unsupported",
                detail: None,
                navigation: None,
            }
            .project(id, &provider, &configured.alias)
        })
        .collect();
    let now = ClockSample::now()?;
    library.page(
        PageQuery {
            view,
            provider: &provider,
            scope: &locator.id,
            after,
            now: now
                .monotonic
                .saturating_duration_since(library.epoch)
                .as_secs(),
            detail,
            account: locator.account,
        },
        rows,
    )
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Provider = 1,
    Root,
    Child,
}

pub(super) enum Browse {
    Providers,
    Roots(String, Option<String>),
    Children(String, Option<String>),
}
impl Browse {
    pub(super) fn parse_http(method: Option<&str>, path: &str) -> Option<Result<Self, Problem>> {
        if method != Some("GET") {
            return None;
        }
        let (path, query) = path
            .split_once('?')
            .map_or((path, None), |(p, q)| (p, Some(q)));
        if path == "/v1/providers" {
            return Some(if query.is_none() {
                Ok(Self::Providers)
            } else {
                Err(Problem::Invalid)
            });
        }
        let (id, ctor): (_, fn(String, Option<String>) -> Self) = if let Some(id) = path
            .strip_prefix("/v1/providers/")
            .and_then(|t| t.strip_suffix("/libraries"))
        {
            (id, Self::Roots)
        } else {
            (
                path.strip_prefix("/v1/library/items/")?
                    .strip_suffix("/children")?,
                Self::Children,
            )
        };
        if !(22..=43).contains(&id.len()) || !valid_id(id) {
            return Some(Err(Problem::Invalid));
        }
        let after = match query {
            Some(q) => match q.strip_prefix("after=").filter(|c| {
                (1..=128).contains(&c.len())
                    && c.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            }) {
                Some(c) => Some(c.into()),
                None => return Some(Err(Problem::Invalid)),
            },
            None => None,
        };
        Some(Ok(ctor(id.into(), after)))
    }
}

enum Root {
    Abs(abs::Library),
    Emby(emby::Library),
}
impl Root {
    fn raw(&self) -> &str {
        match self {
            Self::Abs(r) => r.id.as_str(),
            Self::Emby(r) => r.reference.id().as_str(),
        }
    }
    fn children_hint(&self) -> &'static str {
        // This is a support hint from the already verified root record, not
        // a probe or a promise that the next bounded provider read succeeds.
        match self {
            Self::Abs(r) => match r.media_type {
                abs::MediaType::Book | abs::MediaType::Podcast => "available",
                abs::MediaType::Other => "unsupported",
            },
            Self::Emby(r) => match r.reference.kind() {
                emby::ItemKind::Folder
                | emby::ItemKind::CollectionFolder
                | emby::ItemKind::MusicAlbum
                | emby::ItemKind::Series => "available",
                emby::ItemKind::BoxSet
                | emby::ItemKind::Playlist
                | emby::ItemKind::MusicArtist
                | emby::ItemKind::Season => "unsupported",
                _ => "unavailable",
            },
        }
    }

    fn row(self) -> Row {
        let raw = self.raw().into();
        let children = self.children_hint();
        let title = match self {
            Self::Abs(r) => Some(r.name),
            Self::Emby(r) => r.name,
        };
        Row {
            raw,
            title,
            kind: "library",
            duration: None,
            children,
            detail: None,
            navigation: None,
        }
    }
}
struct Row {
    raw: String,
    title: Option<String>,
    kind: &'static str,
    duration: Option<u64>,
    children: &'static str,
    detail: Option<DetailTarget>,
    navigation: Option<Navigation>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Projected {
    id: String,
    provider_id: String,
    kind: &'static str,
    title: String,
    subtitle: Option<()>,
    duration_ms: Option<u64>,
    artwork_id: Option<()>,
    children: &'static str,
    selection: &'static str,
    #[serde(skip)]
    detail: Option<DetailTarget>,
    #[serde(skip)]
    navigation: Option<Navigation>,
}
impl Row {
    fn project(self, id: String, provider_id: &str, alias: &str) -> Projected {
        let title = self
            .title
            .filter(|title| display(title) && !title.contains(&self.raw) && !title.contains(alias))
            .unwrap_or_else(|| "Untitled".into());
        Projected {
            id,
            provider_id: provider_id.into(),
            kind: self.kind,
            title,
            subtitle: None,
            duration_ms: self.duration,
            artwork_id: None,
            children: self.children,
            selection: "unsupported",
            detail: self.detail,
            navigation: self.navigation,
        }
    }
}

// Display allowlist, intentionally conservative: no URL scheme delimiters,
// filesystem separators, addresses, credentials, markup or control characters.
fn display(value: &str) -> bool {
    let mut chars = value.chars();
    value.trim() == value
        && !value.is_empty()
        && chars.by_ref().take(160).all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    ' ' | '\'' | '’' | '!' | '?' | ',' | '(' | ')' | '-' | '–' | '—' | '&'
                )
        })
        && chars.next().is_none()
}
fn emby_kind(kind: emby::ItemKind) -> &'static str {
    use emby::ItemKind::*;
    match kind {
        Audio => "song",
        AudioBook => "audiobook",
        MusicAlbum => "album",
        MusicArtist => "artist",
        MusicVideo | Video => "video",
        Movie => "movie",
        Series => "series",
        Season => "season",
        Episode => "episode",
        Folder | CollectionFolder => "folder",
        BoxSet => "collection",
        Playlist => "playlist",
        Other => "other",
    }
}
fn abs_error(error: abs::Error) -> Problem {
    match error {
        abs::Error::RateLimited | abs::Error::Busy => Problem::RateLimited,
        _ => Problem::Unavailable,
    }
}
impl From<abs::Error> for Problem {
    fn from(error: abs::Error) -> Self {
        match error {
            abs::Error::NotFound => Self::NotFound,
            error => abs_error(error),
        }
    }
}
fn emby_error(error: emby::Error) -> Problem {
    match error {
        emby::Error::Busy | emby::Error::RateLimited => Problem::RateLimited,
        emby::Error::Unsupported => Problem::CapabilityUnsupported,
        _ => Problem::Unavailable,
    }
}

pub(super) async fn dispatch(
    state: &State,
    bearer: &Secret,
    request: Result<Browse, Problem>,
) -> Result<serde_json::Value, Problem> {
    Ok(dispatch_scoped(state, bearer, request, None, None, false)
        .await?
        .body)
}

pub(super) async fn dispatch_scoped(
    state: &State,
    bearer: &Secret,
    request: Result<Browse, Problem>,
    binding: Option<(ControllerId, u64, [u8; 16])>,
    deadline: Option<tokio::time::Instant>,
    detail: bool,
) -> Result<LibraryReply, Problem> {
    let (library, view, account, scope, after, children, at) = {
        let mut authority = state.authority()?;
        let now = ClockSample::now()?;
        if !state.identity.valid_at(now.unix_seconds) {
            return Err(Problem::Unavailable);
        }
        let user = authority.authenticate(now, bearer)?;
        let view = View::new(&user, binding.map(|(_, _, connection)| connection))?;
        if binding.is_some_and(|(controller, revision, _)| {
            view.controller != controller || view.revision != revision
        }) {
            return Err(Problem::Unauthenticated);
        }
        let request = request?;
        let library = state
            .library
            .as_ref()
            .ok_or(Problem::CapabilityUnsupported)?;
        let (id, after, kind) = match request {
            Browse::Providers => {
                return Ok(LibraryReply {
                    body: library.providers(&user, view),
                    locators: Vec::new(),
                    fence: None,
                })
            }
            Browse::Roots(id, after) => (id, after, RefKind::Provider),
            Browse::Children(id, after) => (id, after, RefKind::Root),
        };
        (
            library,
            view,
            library.account(&user, view, &id, kind)?,
            id,
            after,
            kind == RefKind::Root,
            now.monotonic,
        )
    };
    let limit = if children {
        UPSTREAM_WINDOW as usize
    } else {
        MAX_ROOTS
    };
    let _permit = library.admit_page(after.as_deref(), at, limit)?;
    let configured = &library.accounts[account];
    let provider = library.reference(view, account, RefKind::Provider, "", &configured.alias);
    let check_deadline = || {
        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
            Err(Problem::Unavailable)
        } else {
            Ok(())
        }
    };
    let rows = tokio::time::timeout(PROVIDER_DEADLINE, async {
        check_deadline()?;
        let roots = configured.roots().await?;
        if children {
            let root = roots
                .into_iter()
                .find(|r| {
                    bool::from(
                        scope.as_bytes().ct_eq(
                            library
                                .reference(view, account, RefKind::Root, "", r.raw())
                                .as_bytes(),
                        ),
                    )
                })
                .ok_or(Problem::NotFound)?;
            // Recheck after root lookup before the second provider operation.
            recheck(state, bearer, view, configured)?;
            check_deadline()?;
            Ok::<Vec<Projected>, Problem>(
                configured
                    .children(&root, detail, view.connection.is_some())
                    .await?
                    .into_iter()
                    .map(|row| {
                        let id = library.reference(view, account, RefKind::Child, &scope, &row.raw);
                        row.project(id, &provider, &configured.alias)
                    })
                    .collect(),
            )
        } else {
            Ok(roots
                .into_iter()
                .map(|root| {
                    let id = library.reference(view, account, RefKind::Root, "", root.raw());
                    root.row().project(id, &provider, &configured.alias)
                })
                .collect())
        }
    })
    .await
    .map_err(|_| Problem::Unavailable);
    let mut authority = state.authority()?;
    let now = ClockSample::now()?;
    if !state.identity.valid_at(now.unix_seconds) {
        return Err(Problem::Unavailable);
    }
    let user = authority.authenticate(now, bearer)?;
    check_view(&user, view, configured)?;
    check_deadline()?;
    library.page(
        PageQuery {
            view,
            provider: &provider,
            scope: &scope,
            after: after.as_deref(),
            now: now
                .monotonic
                .saturating_duration_since(library.epoch)
                .as_secs(),
            detail: detail && children,
            account,
        },
        rows??,
    )
}

fn recheck(
    state: &State,
    bearer: &Secret,
    view: View,
    configured: &LibraryAccount,
) -> Result<Instant, Problem> {
    let mut authority = state.authority()?;
    let now = ClockSample::now()?;
    if !state.identity.valid_at(now.unix_seconds) {
        return Err(Problem::Unavailable);
    }
    check_view(&authority.authenticate(now, bearer)?, view, configured)?;
    Ok(now.monotonic)
}
fn check_view(
    user: &Authenticated<'_>,
    view: View,
    configured: &LibraryAccount,
) -> Result<(), Problem> {
    if View::new(user, view.connection)? == view && user.library_account(&configured.alias) {
        Ok(())
    } else {
        Err(Problem::NotFound)
    }
}
