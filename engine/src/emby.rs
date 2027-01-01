//! Engine-local, authenticated Emby catalogue reads. Not a playback or LAN API.

use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use hyper::StatusCode;
use serde::{de::DeserializeOwned, Deserialize};
use tokio::sync::{Semaphore, SemaphorePermit};
use url::Url;

use crate::url_source::{self, HttpsTrust, OriginRule, PrivateHeaders};

mod music;
mod wire;
pub(crate) use music::{NestedAudio, PhysicalMusic};
// Private qualification, deliberately not wired to LAN selection or playback.
#[allow(
    dead_code,
    reason = "private original-audio qualification has no runtime owner or dispatch"
)]
mod original;

const MAX_BODY: u64 = 1024 * 1024;
const MAX_IDENTITY_BODY: u64 = 16 * 1024;
const MAX_VIEWS: usize = 256;
const MAX_PAGE: u32 = 100;
const MAX_OFFSET: u32 = 100_000;
const MAX_SEARCH_SCALARS: usize = 128;
/// A scoped search performs one extra verifiable read per returned row.
pub const MAX_SEARCH_PAGE: u32 = 8;
const MAX_ANCESTOR_BODY: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Identifier,
    Scope,
    Input,
    Busy,
    IdentityChanged,
    Unauthorized,
    Unavailable,
    Unsupported,
    RateLimited,
    Redirect,
    Malformed,
    CatalogChanged,
    Limit,
    Response(u16),
    Transport(url_source::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}
impl std::error::Error for Error {}

impl From<url_source::Error> for Error {
    fn from(error: url_source::Error) -> Self {
        Self::Transport(error)
    }
}

/// Engine-local provider identifier. Not a path or an application ID.
#[derive(Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Id(String);

impl Id {
    pub fn new(value: &str) -> Result<Self, Error> {
        Self::validate(value)?;
        Ok(Self(value.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    fn validate(value: &str) -> Result<(), Error> {
        if value.is_empty() || value.len() > 128 || !value.bytes().all(segment_byte) {
            return Err(Error::Identifier);
        }
        Ok(())
    }
}
impl TryFrom<String> for Id {
    type Error = Error;
    fn try_from(value: String) -> Result<Self, Error> {
        Self::validate(&value)?;
        Ok(Self(value))
    }
}

fn segment_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Audio,
    /// Literal server item type only. No audiobook capability or collection
    /// classifier is inferred from an ordinary Audio or Book item.
    AudioBook,
    MusicAlbum,
    MusicArtist,
    MusicVideo,
    Movie,
    Series,
    Season,
    Episode,
    Video,
    Folder,
    CollectionFolder,
    BoxSet,
    Playlist,
    #[serde(other)]
    Other,
}
impl ItemKind {
    fn container(self) -> bool {
        matches!(
            self,
            Self::MusicAlbum
                | Self::MusicArtist
                | Self::Series
                | Self::Season
                | Self::Folder
                | Self::CollectionFolder
                | Self::BoxSet
                | Self::Playlist
        )
    }

    fn child_query_type(self) -> Option<&'static str> {
        match self {
            Self::Series => Some("Season"),
            Self::Season => Some("Episode"),
            Self::MusicAlbum => Some("Audio"),
            _ => None,
        }
    }
}

/// Provider media class, independent of item kind and playback capabilities.
#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
pub enum MediaType {
    Audio,
    Video,
    Photo,
    Book,
    #[serde(other)]
    Other,
}

/// A selected view or item and the exact in-process binding it came from.
/// It does not carry a token and may not be serialized to control clients.
#[derive(Clone)]
pub struct ItemRef {
    scope: Arc<()>,
    id: Id,
    kind: ItemKind,
    container: bool,
    /// Original authorized view retained across nested physical references.
    search_root: Option<Arc<Id>>,
    /// Set only when a typed series listing proves a season's series.
    verified_series: Option<Arc<Id>>,
}
impl ItemRef {
    pub fn id(&self) -> &Id {
        &self.id
    }
    pub fn kind(&self) -> ItemKind {
        self.kind
    }
    pub fn is_container(&self) -> bool {
        self.container
    }
}

pub struct Library {
    pub reference: ItemRef,
    pub name: Option<String>,
    pub collection_type: Option<String>,
}

pub struct Item {
    pub reference: ItemRef,
    pub name: Option<String>,
    pub media_type: Option<MediaType>,
    /// Physical parent; not necessarily the logical browse container.
    pub parent_id: Option<Id>,
    pub series_id: Option<Id>,
    pub season_id: Option<Id>,
    pub album_id: Option<Id>,
    pub runtime_ticks: Option<u64>,
    /// Capabilities and values are independent: a marker is not a seek grant.
    pub supports_resume: Option<bool>,
    pub resume: Option<Resume>,
}

pub struct Resume {
    pub position_ticks: Option<u64>,
    pub played: Option<bool>,
}

pub struct Detail {
    pub item: Item,
    pub overview: Option<String>,
    pub album: Option<String>,
    pub index_number: Option<i32>,
    pub chapters: Vec<Chapter>,
    /// Unscoped item-level stream summaries, not usable as variant track keys.
    pub audio_tracks: Vec<AudioTrack>,
    /// Metadata only; not a capability check or negotiated playback plan.
    pub variants: Vec<Variant>,
}

/// A direct Audio child admitted using the physical parent, not a virtual
/// membership edge. Both references belong to the same configured client.
#[derive(Clone)]
pub(crate) struct DirectAudio {
    root: ItemRef,
    item: ItemRef,
}

pub(crate) struct AudioDisplay {
    pub(crate) title: Option<String>,
    pub(crate) overview: Option<String>,
    pub(crate) runtime_ticks: Option<u64>,
}

impl DirectAudio {
    pub(crate) fn from_child(root: &ItemRef, item: &Item) -> Option<Self> {
        let reference = &item.reference;
        (matches!(root.kind, ItemKind::Folder | ItemKind::CollectionFolder)
            && root.container
            && root.search_root.as_deref() == Some(&root.id)
            && Arc::ptr_eq(&root.scope, &reference.scope)
            && reference.kind == ItemKind::Audio
            && !reference.container
            && matches!(item.media_type, None | Some(MediaType::Audio))
            && item.parent_id.as_ref() == Some(&root.id)
            && root.id != reference.id
            && !["latest", "resume", "root"]
                .iter()
                .any(|id| reference.id.as_str().eq_ignore_ascii_case(id)))
        .then(|| Self {
            root: root.clone(),
            item: reference.clone(),
        })
    }

    pub(crate) fn root_id(&self) -> &Id {
        &self.root.id
    }
    pub(crate) fn item_id(&self) -> &Id {
        &self.item.id
    }
}

pub struct Chapter {
    pub index: Option<u32>,
    pub name: Option<String>,
    pub start_ticks: u64,
}

pub struct Variant {
    pub id: Id,
    pub container: Option<String>,
    pub runtime_ticks: Option<u64>,
    pub chapters: Vec<Chapter>,
    pub audio_tracks: Vec<AudioTrack>,
    pub default_audio_index: Option<u32>,
}

pub struct AudioTrack {
    pub index: u32,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub channels: Option<u32>,
    pub sample_rate: Option<u32>,
    pub is_default: Option<bool>,
}

#[derive(Clone, Copy)]
pub struct PageRequest {
    offset: u32,
    limit: u32,
}
impl PageRequest {
    pub fn new(offset: u32, limit: u32) -> Result<Self, Error> {
        if !(1..=MAX_PAGE).contains(&limit) || offset > MAX_OFFSET {
            return Err(Error::Input);
        }
        Ok(Self { offset, limit })
    }
}

pub struct Page {
    pub items: Vec<Item>,
    /// The upstream count at the time of this request, not a snapshot guarantee.
    pub reported_total: u32,
    pub next_offset: Option<u32>,
    /// Upstream indicated more rows, but further offset navigation is bounded.
    pub navigation_limited: bool,
}

impl wire::Envelope {
    fn end_offset(&self, page: PageRequest) -> Result<u32, Error> {
        let count = u32::try_from(self.items.len()).map_err(|_| Error::Limit)?;
        if count > page.limit {
            return Err(Error::Limit);
        }
        let end = page.offset + count;
        if end > self.total_record_count || (count == 0 && end < self.total_record_count) {
            return Err(Error::CatalogChanged);
        }
        Ok(end)
    }
}

/// One privately provisioned endpoint and Emby user. The trusted caller must
/// supply the previously established server/user IDs and a per-user token.
/// Do not provision from unchecked LAN input. A client has one in-flight read,
/// with no queue, cache, worker, retries or calls on the render path.
pub struct Client {
    base: Url,
    rule: OriginRule,
    tls: HttpsTrust,
    server: Id,
    user: Id,
    token: PrivateHeaders,
    wait: Duration,
    scope: Arc<()>,
    active: Semaphore,
    revoked: AtomicBool,
}

#[derive(Clone, Copy)]
enum Listing<'a> {
    Children(&'a ItemRef),
    Collections(&'a Id),
    Resume,
}

impl Listing<'_> {
    fn validate(self, row: &wire::Entry) -> Result<(), Error> {
        fn logical(actual: Option<&Id>, expected: &Id) -> Result<(), Error> {
            match actual {
                None => Err(Error::Unsupported),
                Some(id) if id == expected => Ok(()),
                Some(_) => Err(Error::Malformed),
            }
        }
        fn require(ok: bool) -> Result<(), Error> {
            ok.then_some(()).ok_or(Error::Malformed)
        }
        match self {
            Self::Children(parent) => match parent.kind {
                ItemKind::Series => {
                    require(row.kind == Some(ItemKind::Season))?;
                    logical(row.series_id.as_ref(), &parent.id)
                }
                ItemKind::Season => {
                    require(row.kind == Some(ItemKind::Episode))?;
                    let series = parent
                        .verified_series
                        .as_deref()
                        .ok_or(Error::Unsupported)?;
                    let season_link = logical(row.season_id.as_ref(), &parent.id);
                    let series_link = logical(row.series_id.as_ref(), series);
                    if [season_link, series_link].contains(&Err(Error::Malformed)) {
                        return Err(Error::Malformed);
                    }
                    season_link.and(series_link)
                }
                ItemKind::MusicAlbum => {
                    require(
                        row.kind == Some(ItemKind::Audio)
                            && matches!(row.media_type, None | Some(MediaType::Audio)),
                    )?;
                    logical(row.album_id.as_ref(), &parent.id)
                }
                _ => require(row.parent_id.as_ref() == Some(&parent.id)),
            },
            Self::Collections(parent) => require(
                row.kind == Some(ItemKind::BoxSet) && row.parent_id.as_ref() == Some(parent),
            ),
            Self::Resume => Ok(()),
        }
    }
}

impl Client {
    pub fn authorize(
        base: &str,
        rule: OriginRule,
        tls: HttpsTrust,
        server: Id,
        user: Id,
        token: &str,
        wait: Duration,
    ) -> Result<Self, Error> {
        let raw_path = base
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .map_or("", |(_, path)| path);
        if raw_path.len() > 256
            || !raw_path.trim_end_matches('/').split('/').all(|segment| {
                segment
                    .bytes()
                    .all(|byte| segment_byte(byte) || byte == b'.')
                    && !matches!(segment, "." | "..")
            })
            || raw_path.contains("//")
            || wait.is_zero()
            || wait > Duration::from_secs(15)
        {
            return Err(Error::Configuration);
        }
        let base = url_source::parse_absolute(base).map_err(|_| Error::Configuration)?;
        if base.scheme() != "https" || base.query().is_some() || rule.destination(&base).is_none() {
            return Err(Error::Configuration);
        }
        let token = PrivateHeaders::emby(token).map_err(|_| Error::Configuration)?;
        Ok(Self {
            base,
            rule,
            tls,
            server,
            user,
            token,
            wait,
            scope: Arc::new(()),
            active: Semaphore::new(1),
            revoked: AtomicBool::new(false),
        })
    }

    /// Emby's views endpoint has no documented offset/limit. Fetch once,
    /// reject over-capacity or incomplete results rather than truncate silently.
    pub async fn libraries(&self) -> Result<Vec<Library>, Error> {
        let mut url = self.user_route(&["Views"]);
        url.query_pairs_mut()
            .append_pair("IncludeExternalContent", "false");
        let _permit = self.enter()?;
        let wire::Envelope {
            items,
            total_record_count,
        } = self.read(url).await?;
        if items.len() > MAX_VIEWS {
            return Err(Error::Limit);
        }
        if usize::try_from(total_record_count).ok() != Some(items.len()) {
            return Err(Error::CatalogChanged);
        }
        wire::validate_items(&items, &self.server)?;
        Ok(items
            .into_iter()
            .map(|item| Library {
                reference: ItemRef {
                    scope: self.scope.clone(),
                    search_root: matches!(
                        item.kind,
                        Some(ItemKind::Folder | ItemKind::CollectionFolder)
                    )
                    .then(|| Arc::new(item.id.clone())),
                    id: item.id,
                    kind: item.kind.unwrap_or(ItemKind::Other),
                    container: true,
                    verified_series: None,
                },
                name: item.name,
                collection_type: item.collection_type,
            })
            .collect())
    }

    pub async fn children(&self, parent: &ItemRef, page: PageRequest) -> Result<Page, Error> {
        self.check_ref(parent, true)?;
        if matches!(
            parent.kind,
            ItemKind::BoxSet | ItemKind::Playlist | ItemKind::MusicArtist
        ) || (parent.kind == ItemKind::Season && parent.verified_series.is_none())
        {
            return Err(Error::Unsupported);
        }
        self.list(Listing::Children(parent), page).await
    }

    pub async fn search(
        &self,
        parent: &ItemRef,
        term: &str,
        page: PageRequest,
    ) -> Result<Page, Error> {
        self.check_ref(parent, true)?;
        // Match the v1 library-search contract: Unicode scalar count,
        // non-blank, no C0 or DEL. C1 is not reserved by that contract.
        if page.limit > MAX_SEARCH_PAGE
            || term.trim().is_empty()
            || term.chars().take(MAX_SEARCH_SCALARS + 1).count() > MAX_SEARCH_SCALARS
            || term.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        {
            return Err(Error::Input);
        }
        let root = parent.search_root.as_deref().ok_or(Error::Unsupported)?;
        let _permit = self.enter()?;
        let mut url = self.user_route(&["Items"]);
        url.query_pairs_mut()
            .append_pair("ParentId", parent.id.as_str())
            .append_pair("SearchTerm", term)
            .append_pair("Recursive", "true")
            .append_pair("StartIndex", &page.offset.to_string())
            .append_pair("Limit", &page.limit.to_string())
            .append_pair("Fields", "ParentId")
            .append_pair("EnableImages", "false")
            .append_pair("EnableUserData", "true")
            .append_pair("GroupItemsIntoCollections", "false")
            .append_pair("SortBy", "SortName")
            .append_pair("SortOrder", "Ascending");
        tokio::time::timeout(self.wait, async {
            self.check_identity().await?;
            let mut views_url = self.user_route(&["Views"]);
            views_url
                .query_pairs_mut()
                .append_pair("IncludeExternalContent", "false");
            let views: wire::Envelope = self.get(&views_url, &self.token, MAX_BODY).await?;
            if usize::try_from(views.total_record_count).ok() != Some(views.items.len()) {
                return Err(Error::CatalogChanged);
            }
            wire::validate_items(&views.items, &self.server)?;
            if !views.items.iter().any(|item| {
                &item.id == root
                    && matches!(
                        item.kind,
                        Some(ItemKind::Folder | ItemKind::CollectionFolder)
                    )
            }) {
                return Err(Error::Scope);
            }
            let result = self
                .get_with(&url, &self.token, MAX_BODY, |body| {
                    wire::Envelope::decode_page(body, page.limit as usize)
                })
                .await?;
            let end = result.end_offset(page)?;
            wire::validate_items(&result.items, &self.server)?;
            if result.items.is_empty() && &parent.id != root {
                self.ancestors(&parent.id).await?.prove(
                    &parent.id,
                    None,
                    root,
                    root,
                    &self.server,
                )?;
            }
            for row in &result.items {
                if row.id == parent.id || &row.id == root {
                    return Err(Error::Scope);
                }
                self.ancestors(&row.id).await?.prove(
                    &row.id,
                    row.parent_id.as_ref(),
                    &parent.id,
                    root,
                    &self.server,
                )?;
            }
            let extra = end < result.total_record_count;
            Ok(Page {
                items: result
                    .items
                    .into_iter()
                    .map(|item| {
                        let mut item = item.project(&self.scope);
                        if item.reference.kind == ItemKind::Folder {
                            item.reference.search_root = parent.search_root.clone();
                        }
                        item
                    })
                    .collect(),
                reported_total: result.total_record_count,
                next_offset: (extra && end <= MAX_OFFSET).then_some(end),
                navigation_limited: extra && end > MAX_OFFSET,
            })
        })
        .await
        .map_err(|_| Error::Transport(url_source::Error::Timeout))?
    }

    async fn ancestors(&self, id: &Id) -> Result<wire::Ancestors, Error> {
        let mut url = self.route(&["Items", id.as_str(), "Ancestors"]);
        url.query_pairs_mut()
            .append_pair("UserId", self.user.as_str());
        self.get(&url, &self.token, MAX_ANCESTOR_BODY).await
    }

    /// Discover BoxSet records with a proven direct physical parent.
    /// Member browsing is unsupported without separate membership evidence.
    pub async fn collections(&self, parent: &ItemRef, page: PageRequest) -> Result<Page, Error> {
        self.check_ref(parent, true)?;
        self.list(Listing::Collections(&parent.id), page).await
    }

    /// Recent provider resume records for this user. Re-read `detail` before
    /// making any later playback decision.
    pub async fn resume(&self, page: PageRequest) -> Result<Page, Error> {
        self.list(Listing::Resume, page).await
    }

    pub async fn detail(&self, item: &ItemRef) -> Result<Detail, Error> {
        self.check_ref(item, false)?;
        // Literal actions share this upstream namespace with item IDs.
        if ["latest", "resume", "root"]
            .iter()
            .any(|a| item.id.as_str().eq_ignore_ascii_case(a))
        {
            return Err(Error::Identifier);
        }
        let url = self.user_route(&["Items", item.id.as_str()]);
        let _permit = self.enter()?;
        let detail: wire::Detail = self.read(url).await?;
        if detail.id != item.id {
            return Err(Error::Malformed);
        }
        let mut detail = detail.project(self)?;
        if detail.item.reference.kind == item.kind {
            detail.item.reference.search_root = item.search_root.clone();
        }
        if let Some(series) = &item.verified_series {
            if detail.item.reference.kind != ItemKind::Season {
                return Err(Error::Malformed);
            }
            let returned_series = detail.item.series_id.as_ref().ok_or(Error::Unsupported)?;
            if returned_series != series.as_ref() {
                return Err(Error::Malformed);
            }
            detail.item.reference.verified_series = Some(series.clone());
        }
        Ok(detail)
    }

    pub(crate) async fn direct_audio_detail(
        &self,
        target: &DirectAudio,
    ) -> Result<AudioDisplay, Error> {
        self.check_ref(&target.root, true)?;
        self.check_ref(&target.item, false)?;
        let _permit = self.enter()?;
        tokio::time::timeout(self.wait, async {
            self.check_identity().await?;
            self.check_direct_root(target).await?;
            self.audio_display(&target.item.id, &target.root.id).await
        })
        .await
        .map_err(|_| Error::Transport(url_source::Error::Timeout))?
    }

    async fn audio_display(&self, item: &Id, parent: &Id) -> Result<AudioDisplay, Error> {
        let mut url = self.user_route(&["Items", item.as_str()]);
        url.query_pairs_mut()
            .append_pair("Fields", "ParentId,Overview")
            .append_pair("EnableImages", "false")
            .append_pair("EnableUserData", "false");
        let detail: wire::AudioDetail = self.get(&url, &self.token, MAX_BODY).await?;
        detail.project(self, item, parent)
    }

    async fn check_direct_root(&self, target: &DirectAudio) -> Result<(), Error> {
        let mut views = self.user_route(&["Views"]);
        views
            .query_pairs_mut()
            .append_pair("IncludeExternalContent", "false");
        let views: wire::Envelope = self.get(&views, &self.token, MAX_BODY).await?;
        if usize::try_from(views.total_record_count).ok() != Some(views.items.len()) {
            return Err(Error::CatalogChanged);
        }
        wire::validate_items(&views.items, &self.server)?;
        if !views
            .items
            .iter()
            .any(|root| root.id == target.root.id && root.kind == Some(target.root.kind))
        {
            return Err(Error::Scope);
        }
        Ok(())
    }

    fn check_ref(&self, item: &ItemRef, container: bool) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.scope, &item.scope) || (container && !item.container) {
            return Err(Error::Scope);
        }
        Ok(())
    }

    async fn list(&self, listing: Listing<'_>, page: PageRequest) -> Result<Page, Error> {
        let resume = matches!(listing, Listing::Resume);
        let mut url = self.user_route(if resume {
            &["Items", "Resume"]
        } else {
            &["Items"]
        });
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("StartIndex", &page.offset.to_string())
                .append_pair("Limit", &page.limit.to_string())
                .append_pair("Fields", "ParentId")
                .append_pair("EnableImages", "false")
                .append_pair("EnableUserData", "true")
                .append_pair("GroupItemsIntoCollections", "false")
                .append_pair("SortBy", if resume { "DatePlayed" } else { "SortName" })
                .append_pair("SortOrder", if resume { "Descending" } else { "Ascending" });
            match listing {
                Listing::Children(parent) => {
                    q.append_pair("ParentId", parent.id.as_str())
                        .append_pair("Recursive", "false");
                    if let Some(kind) = parent.kind.child_query_type() {
                        q.append_pair("IncludeItemTypes", kind);
                    }
                }
                Listing::Collections(id) => {
                    q.append_pair("ParentId", id.as_str())
                        .append_pair("Recursive", "false")
                        .append_pair("IncludeItemTypes", "BoxSet");
                }
                Listing::Resume => (),
            }
        }
        let _permit = self.enter()?;
        let result = self
            .read_with(url, |body| {
                wire::Envelope::decode_page(body, page.limit as usize)
            })
            .await?;
        let end = result.end_offset(page)?;
        let wire::Envelope {
            items,
            total_record_count,
        } = result;
        wire::validate_items(&items, &self.server)?;
        let mut unsupported = false;
        for row in &items {
            match listing.validate(row) {
                Err(Error::Unsupported) => unsupported = true,
                result => result?,
            }
        }
        if unsupported {
            return Err(Error::Unsupported);
        }
        let verified_series = match listing {
            Listing::Children(parent) if parent.kind == ItemKind::Series && !items.is_empty() => {
                Some(Arc::new(parent.id.clone()))
            }
            _ => None,
        };
        let extra = end < total_record_count;
        Ok(Page {
            items: items
                .into_iter()
                .map(|item| {
                    let mut item = item.project(&self.scope);
                    if let Listing::Children(parent) = listing {
                        if item.reference.kind == ItemKind::Folder {
                            item.reference.search_root = parent.search_root.clone();
                        }
                    }
                    item.reference.verified_series = verified_series.clone();
                    item
                })
                .collect(),
            reported_total: total_record_count,
            next_offset: (extra && end <= MAX_OFFSET).then_some(end),
            navigation_limited: extra && end > MAX_OFFSET,
        })
    }

    fn route(&self, parts: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("validated HTTPS base")
            .pop_if_empty()
            .extend(parts.iter().copied());
        url
    }

    fn user_route(&self, parts: &[&str]) -> Url {
        let mut url = self.route(&["Users", self.user.as_str()]);
        url.path_segments_mut()
            .expect("validated HTTPS base")
            .extend(parts.iter().copied());
        url
    }

    fn enter(&self) -> Result<SemaphorePermit<'_>, Error> {
        let permit = self.active.try_acquire().map_err(|_| Error::Busy)?;
        if self.revoked.load(Ordering::Relaxed) {
            return Err(Error::Unauthorized);
        }
        Ok(permit)
    }

    async fn read<T: DeserializeOwned>(&self, url: Url) -> Result<T, Error> {
        self.read_with(url, |body| {
            serde_json::from_slice(body).map_err(|_| Error::Malformed)
        })
        .await
    }

    async fn read_with<T>(
        &self,
        url: Url,
        decode: impl FnOnce(&[u8]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Limit the whole operation, not one timeout per hop. Never follow
        // addresses reported by the server, even in this public response.
        tokio::time::timeout(self.wait, async {
            self.check_identity().await?;
            self.get_with(&url, &self.token, MAX_BODY, decode).await
        })
        .await
        .map_err(|_| Error::Transport(url_source::Error::Timeout))?
    }

    async fn check_identity(&self) -> Result<(), Error> {
        let info: wire::Identity = self
            .get(
                &self.route(&["System", "Info", "Public"]),
                &PrivateHeaders::default(),
                MAX_IDENTITY_BODY,
            )
            .await?;
        if info.id != self.server {
            self.revoked.store(true, Ordering::Relaxed);
            return Err(Error::IdentityChanged);
        }
        Ok(())
    }

    async fn get<T: DeserializeOwned>(
        &self,
        url: &Url,
        private: &PrivateHeaders,
        limit: u64,
    ) -> Result<T, Error> {
        self.get_with(url, private, limit, |body| {
            serde_json::from_slice(body).map_err(|_| Error::Malformed)
        })
        .await
    }

    async fn get_with<T>(
        &self,
        url: &Url,
        private: &PrivateHeaders,
        limit: u64,
        decode: impl FnOnce(&[u8]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let (status, body) = url_source::provider_json(
            url,
            &self.rule,
            Some(&self.tls),
            private,
            None,
            self.wait,
            limit,
        )
        .await?;
        match status {
            StatusCode::OK => decode(&body),
            StatusCode::UNAUTHORIZED => {
                self.revoked.store(true, Ordering::Relaxed);
                Err(Error::Unauthorized)
            }
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Err(Error::Unavailable),
            StatusCode::TOO_MANY_REQUESTS => Err(Error::RateLimited),
            _ if status.is_redirection() => Err(Error::Redirect),
            _ => Err(Error::Response(status.as_u16())),
        }
    }
}
