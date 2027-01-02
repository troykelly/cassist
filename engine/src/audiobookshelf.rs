//! Engine-local Audiobookshelf control adapter. No work on the render path.

use std::{
    collections::HashSet,
    num::NonZeroU32,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use hyper::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, SemaphorePermit};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    abs_progress::{self, Cursor, Decision, Layout, Position, Progress, Remote, Span},
    url_source::{self, HttpSource, HttpsTrust, Limits, OriginRule, PrivateHeaders},
    ContentEpoch, Programme,
};

mod browse;
mod wire;
pub use browse::*;

const MAX_PAGE_SIZE: u32 = 100;
const MAX_BODY_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Identifier,
    Page,
    Malformed,
    Unauthorized,
    Forbidden,
    NotFound,
    Unplayable,
    Unsupported,
    Redirect,
    RateLimited,
    Busy,
    SelectionChanged,
    WriteUncertain,
    Response(u16),
    Transport(crate::url_source::Error),
    Progress(abs_progress::Error),
}

impl From<url_source::Error> for Error {
    fn from(value: url_source::Error) -> Self {
        Self::Transport(value)
    }
}

impl From<abs_progress::Error> for Error {
    fn from(value: abs_progress::Error) -> Self {
        Self::Progress(value)
    }
}

/// An opaque provider identifier, never a URI or arbitrary path segment.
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
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(Error::Identifier);
        }
        Ok(())
    }
}

impl TryFrom<String> for Id {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::validate(&value).map_err(|_| "invalid provider identifier")?;
        Ok(Self(value))
    }
}

/// Internal queue key. A queue owner must keep this with its authorized provider
/// account, and resolve it fresh using that account at playback time.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    item: Id,
    episode: Option<Id>,
}

impl Target {
    pub fn book(item: Id) -> Self {
        Self {
            item,
            episode: None,
        }
    }

    pub fn episode(item: Id, episode: Id) -> Self {
        Self {
            item,
            episode: Some(episode),
        }
    }

    pub fn item_id(&self) -> &Id {
        &self.item
    }

    pub fn episode_id(&self) -> Option<&Id> {
        self.episode.as_ref()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaType {
    Book,
    Podcast,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Library {
    pub id: Id,
    pub name: String,
    pub media_type: MediaType,
}

pub struct Item {
    pub id: Id,
    pub title: Option<String>,
    pub media_type: MediaType,
    pub unavailable: bool,
    pub(crate) availability_confirmed: bool,
}

pub struct Page {
    pub items: Vec<Item>,
    pub total: u32,
    pub next_page: Option<u32>,
}

pub struct Episode {
    pub id: Id,
    pub title: Option<String>,
}

pub struct Track {
    pub id: Id,
    pub title: Option<String>,
    pub mime_type: Option<String>,
}

pub struct Chapter {
    pub id: u64,
    pub title: Option<String>,
}

struct Metadata {
    rate: NonZeroU32,
    tracks: Vec<Track>,
    chapters: Vec<Chapter>,
    track_spans: Vec<Span>,
    chapter_spans: Vec<Span>,
}

impl Metadata {
    fn layout(&self) -> Layout<'_> {
        // Constructed only from validated wire metadata.
        Layout::new(self.rate, &self.track_spans, &self.chapter_spans)
            .expect("validated immutable layout")
    }
}

/// The same item frame and its track-/chapter-local coordinates. The chapter
/// can start in an earlier track or be absent in an uncovered interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coordinates {
    pub item_frame: u64,
    pub track: (usize, u64),
    pub chapter: Option<(usize, u64)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressPatch {
    current_time: f64,
    duration: f64,
    progress: f64,
    mark_as_finished_time_remaining: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_finished: Option<bool>,
}

impl From<abs_progress::Write> for ProgressPatch {
    fn from(value: abs_progress::Write) -> Self {
        Self {
            current_time: value.current_seconds,
            duration: value.duration_seconds,
            progress: value.fraction,
            mark_as_finished_time_remaining: 0,
            is_finished: value.finished.then_some(true),
        }
    }
}

// Reserve the full batch route (which is not part of this adapter).
fn check_target(target: &Target) -> Result<(), Error> {
    if target.item.as_str() == "batch" {
        return Err(Error::Identifier);
    }
    Ok(())
}

fn coordinates(layout: Layout<'_>, position: Position) -> Result<Coordinates, Error> {
    let frame = layout.frame(position)?;
    Ok(Coordinates {
        item_frame: frame,
        track: layout.track(frame).ok_or(abs_progress::Error::Layout)?,
        chapter: layout.chapter(frame),
    })
}

/// One trusted, provisioned server/account. Call on a Tokio I/O and timer
/// runtime, outside render. There is one in-flight control operation, no queue,
/// and no timers or automatic retries. Do not construct from LAN requests.
pub struct Client {
    base: Url,
    rule: OriginRule,
    /// `None` if the owner agreed to plain HTTP.
    tls: Option<HttpsTrust>,
    headers: PrivateHeaders,
    wait: Duration,
    active: Semaphore,
    publisher: Semaphore,
    write_uncertain: AtomicBool,
}

impl Client {
    /// `base` is HTTPS with an optional literal deployment prefix, not an API
    /// route. The approved `rule` must pin this exact origin to a trusted IP.
    /// Accept a provisioned API key or access token, never a login password.
    pub fn authorize(
        base: &str,
        rule: OriginRule,
        tls: HttpsTrust,
        bearer: &str,
        wait: Duration,
    ) -> Result<Self, Error> {
        let url = url_source::parse_absolute(base).map_err(|_| Error::Configuration)?;
        if url.scheme() != "https" {
            return Err(Error::Configuration);
        }
        Self::build(base, url, rule, Some(tls), bearer, wait)
    }

    /// The same without encryption: everybody on the way can read the key and what is
    /// played. Only for an owner who agreed to that, and only for a private address.
    pub fn authorize_plain_http(
        base: &str,
        rule: OriginRule,
        bearer: &str,
        wait: Duration,
    ) -> Result<Self, Error> {
        let url = url_source::parse_absolute(base).map_err(|_| Error::Configuration)?;
        if url.scheme() != "http" || !rule.allows_plain_http() {
            return Err(Error::Configuration);
        }
        Self::build(base, url, rule, None, bearer, wait)
    }

    fn build(
        base: &str,
        url: Url,
        rule: OriginRule,
        tls: Option<HttpsTrust>,
        bearer: &str,
        wait: Duration,
    ) -> Result<Self, Error> {
        let path = base
            .split_once("://")
            .and_then(|(_, authority)| authority.find('/').map(|split| &authority[split..]))
            .unwrap_or("/");
        if rule.destination(&url).is_none()
            || url.query().is_some()
            || url.path() != path
            || path.len() > 512
            || path.contains("//")
            || !path.trim_matches('/').split('/').all(|part| {
                part.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            || bearer.is_empty()
            || bearer.len() > 2041
            || !bearer.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
            })
            || wait.is_zero()
            || wait > Duration::from_secs(30)
        {
            return Err(Error::Configuration);
        }
        let authorization = Zeroizing::new(format!("Bearer {bearer}"));
        Ok(Self {
            base: url,
            rule,
            tls,
            headers: PrivateHeaders::new(Some(&authorization), None)
                .map_err(|_| Error::Configuration)?,
            wait,
            active: Semaphore::new(1),
            publisher: Semaphore::new(1),
            write_uncertain: AtomicBool::new(false),
        })
    }

    fn acquire(&self) -> Result<SemaphorePermit<'_>, Error> {
        self.active.try_acquire().map_err(|_| Error::Busy)
    }

    fn endpoint(&self, path: &str, query: Option<&str>) -> Url {
        let mut url = self.base.clone();
        url.set_path(&format!(
            "{}/api/{path}",
            self.base.path().trim_end_matches('/')
        ));
        url.set_query(query);
        url
    }

    async fn request(&self, url: Url, patch: Option<Vec<u8>>) -> Result<Vec<u8>, Error> {
        let read = patch.is_none();
        let (status, body) = url_source::provider_json(
            &url,
            &self.rule,
            self.tls.as_ref(),
            &self.headers,
            patch,
            self.wait,
            MAX_BODY_BYTES,
        )
        .await?;
        match status {
            StatusCode::OK => Ok(body),
            StatusCode::NO_CONTENT if !read => Ok(body),
            code if code.is_redirection() => Err(Error::Redirect),
            StatusCode::UNAUTHORIZED => Err(Error::Unauthorized),
            StatusCode::FORBIDDEN => Err(Error::Forbidden),
            StatusCode::NOT_FOUND => Err(Error::NotFound),
            StatusCode::TOO_MANY_REQUESTS => Err(Error::RateLimited),
            code => Err(Error::Response(code.as_u16())),
        }
    }

    pub async fn libraries(&self) -> Result<Vec<Library>, Error> {
        let _permit = self.acquire()?;
        let bytes = self.request(self.endpoint("libraries", None), None).await?;
        wire::libraries(&bytes)
    }

    /// Bounded read-only navigation; this does not construct a playback target.
    pub(crate) async fn scoped_podcast_episodes<E: From<Error>>(
        &self,
        root: &Id,
        podcast: &Id,
        check_authority: impl FnOnce() -> Result<(), E>,
    ) -> Result<Vec<Episode>, E> {
        if podcast.as_str() == "batch" || podcast == root {
            return Err(Error::NotFound.into());
        }
        let _permit = self.acquire()?;
        tokio::time::timeout(self.wait, async {
            let bytes = self.request(self.endpoint("libraries", None), None).await?;
            let roots = wire::libraries(&bytes)?;
            if !roots
                .iter()
                .any(|library| &library.id == root && library.media_type == MediaType::Podcast)
            {
                return Err(Error::NotFound.into());
            }
            check_authority()?;
            let path = format!("items/{}", podcast.as_str());
            let bytes = self
                .request(self.endpoint(&path, Some("expanded=1")), None)
                .await?;
            Ok(wire::scoped_episodes(&bytes, root, podcast)?)
        })
        .await
        .map_err(|_| E::from(Error::Transport(url_source::Error::Timeout)))?
    }

    /// Fetch exactly one upstream page, never an implicit multi-page traversal.
    /// Offset pages are not snapshots when the provider's library changes.
    pub async fn items(&self, library: &Id, page: u32, limit: u32) -> Result<Page, Error> {
        if !(1..=MAX_PAGE_SIZE).contains(&limit) || page > i32::MAX as u32 / limit {
            return Err(Error::Page);
        }
        let _permit = self.acquire()?;
        let path = format!("libraries/{}/items", library.as_str());
        let query = format!("limit={limit}&page={page}&minified=1");
        let bytes = self
            .request(self.endpoint(&path, Some(&query)), None)
            .await?;
        wire::page(&bytes, library, page, limit)
    }

    pub async fn episodes(&self, item: &Id) -> Result<Vec<Episode>, Error> {
        let _permit = self.acquire()?;
        let bytes = self
            .request(
                self.endpoint(&format!("items/{}", item.as_str()), Some("expanded=1")),
                None,
            )
            .await?;
        wire::episodes(&bytes, item)
    }

    async fn snapshot(
        &self,
        target: &Target,
        rate: NonZeroU32,
    ) -> Result<(Metadata, Option<Remote>), Error> {
        let path = format!("items/{}", target.item.as_str());
        let mut url = self.endpoint(&path, Some("expanded=1&include=progress"));
        if let Some(episode) = &target.episode {
            url.query_pairs_mut()
                .append_pair("episode", episode.as_str());
        }
        let bytes = self.request(url, None).await?;
        wire::selection(&bytes, target, rate)
    }

    /// The original files of a target, in playing order. Unlike `select`, this
    /// needs neither usable chapters nor a usable position.
    pub async fn originals(&self, target: Target) -> Result<Originals<'_>, Error> {
        self.list_originals(target, false).await
    }

    /// The same, with the place at which the account stopped, if there is a usable one.
    pub async fn resumable(&self, target: Target) -> Result<Originals<'_>, Error> {
        self.list_originals(target, true).await
    }

    async fn list_originals(&self, target: Target, resume: bool) -> Result<Originals<'_>, Error> {
        check_target(&target)?;
        let _permit = self.acquire()?;
        let path = format!("items/{}", target.item.as_str());
        let mut url = self.endpoint(&path, Some("expanded=1"));
        if resume {
            let mut query = url.query_pairs_mut();
            query.append_pair("include", "progress");
            if let Some(episode) = &target.episode {
                query.append_pair("episode", episode.as_str());
            }
        }
        let bytes = self.request(url, None).await?;
        let wire::Files {
            tracks,
            spans,
            bytes,
            start,
            title,
        } = wire::originals(&bytes, &target)?;
        Ok(Originals {
            tracks,
            spans,
            bytes,
            start,
            title,
            client: self,
            target,
        })
    }

    /// Follows no redirect, and ignores every URL that the provider names.
    fn file(&self, target: &Target, id: &Id, limits: Limits) -> Result<HttpSource, Error> {
        let path = format!("items/{}/file/{}", target.item.as_str(), id.as_str());
        let (url, headers) = (self.endpoint(&path, None), self.headers.clone());
        let rule = self.rule.clone();
        let Some(tls) = self.tls.clone() else {
            let source = HttpSource::authorize_in_the_clear(url.as_str(), rule, headers, limits);
            return Ok(source?);
        };
        let source = HttpSource::authorize(url.as_str(), vec![rule], Some(tls), headers, limits)?;
        Ok(source.without_redirects())
    }

    /// Resolve a queued target just before playback. A finished cursor is not
    /// restarted implicitly; use the reconciler's checkpoint to report it.
    pub async fn select(&self, target: Target, rate: NonZeroU32) -> Result<Selection<'_>, Error> {
        check_target(&target)?;
        let _permit = self.acquire()?;
        let (meta, baseline) = self.snapshot(&target, rate).await?;
        Ok(Selection {
            client: self,
            target,
            meta,
            baseline,
            started: false,
        })
    }
}

/// A file's offset in the item and its length, both in seconds when known.
type FileSpan = (Option<f64>, Option<f64>);

/// Files to copy, optionally with a place to begin playback.
pub struct Originals<'a> {
    client: &'a Client,
    target: Target,
    tracks: Vec<Track>,
    /// In track order, item offset and length in seconds, independent of progress.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) spans: Vec<FileSpan>,
    bytes: Option<u64>,
    start: Option<Start>,
    title: Option<String>,
}

/// A place in one of the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    /// Counted from 0.
    pub file: usize,
    pub milliseconds: u64,
}

impl Originals<'_> {
    /// Where the account stopped. `None` at the beginning, after the end, and if this
    /// was not asked for or cannot be told.
    pub fn start(&self) -> Option<Start> {
        self.start
    }

    /// Of the book or the episode.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// What the server says, which nobody has checked.
    pub fn bytes(&self) -> Option<u64> {
        self.bytes
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn source(&self, index: usize, limits: Limits) -> Result<HttpSource, Error> {
        let track = self.tracks.get(index).ok_or(Error::Unplayable)?;
        self.client.file(&self.target, &track.id, limits)
    }
}

/// Selection pinned to one client, target and validated track/chapter layout.
/// Neither access tokens nor provider URLs are exported from it.
pub struct Selection<'a> {
    client: &'a Client,
    target: Target,
    meta: Metadata,
    baseline: Option<Remote>,
    started: bool,
}

impl Selection<'_> {
    pub fn tracks(&self) -> &[Track] {
        &self.meta.tracks
    }

    pub fn chapters(&self) -> &[Chapter] {
        &self.meta.chapters
    }

    pub fn coordinates(&self, position: Position) -> Result<Coordinates, Error> {
        coordinates(self.meta.layout(), position)
    }

    /// Authorize exactly one file as an engine ingest source. Ignore provider
    /// `contentUrl`, paths and enclosures, and follow no redirects. The engine
    /// owner must revoke/drop the grant on source teardown.
    pub fn track_source(&self, index: usize, limits: Limits) -> Result<HttpSource, Error> {
        let track = self.meta.tracks.get(index).ok_or(Error::Unplayable)?;
        self.client.file(&self.target, &track.id, limits)
    }

    /// Start one reconciler for this selection. The exclusive borrow prevents
    /// duplicate publishers from one selection. Do not start another until the
    /// owner explicitly reselects from a fresh remote snapshot.
    pub fn progress(&mut self) -> Result<Playback<'_>, Error> {
        if self.started {
            return Err(Error::SelectionChanged);
        }
        let publisher = self
            .client
            .publisher
            .try_acquire()
            .map_err(|_| Error::Busy)?;
        if self.client.write_uncertain.load(Ordering::Acquire) {
            return Err(Error::WriteUncertain);
        }
        self.started = true;
        Ok(Playback {
            progress: Progress::new(self.meta.layout(), self.baseline)?,
            selection: self,
            state: FlushState::Clean,
            _publisher: publisher,
        })
    }
}

enum FlushState {
    Clean,
    AwaitingReadback(PatchStatus),
    Invalidated,
}

/// The status of the one PATCH attempt. Convergence means the intended values
/// are present, not that ABS attributes them to this request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchStatus {
    Accepted,
    Failed(Error),
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flush {
    Idle,
    Converged(PatchStatus),
    Conflict(Option<Remote>),
}

pub struct Playback<'a> {
    selection: &'a Selection<'a>,
    progress: Progress<'a>,
    state: FlushState,
    _publisher: SemaphorePermit<'a>,
}

impl Playback<'_> {
    fn check(&self) -> Result<(), Error> {
        if matches!(self.state, FlushState::Invalidated) {
            return Err(Error::SelectionChanged);
        }
        Ok(())
    }

    pub fn checkpoint(&self) -> Cursor {
        self.progress.checkpoint()
    }

    pub fn selection(&self) -> &Selection<'_> {
        self.selection
    }

    pub fn observe(&mut self, programme: &Programme) -> Result<bool, Error> {
        self.check()?;
        Ok(self.progress.observe(programme)?)
    }

    pub fn seek(
        &mut self,
        programme: &mut Programme,
        position: Position,
    ) -> Result<ContentEpoch, Error> {
        self.check()?;
        Ok(self.progress.seek(programme, position)?)
    }

    pub fn pause(&mut self, programme: &Programme) -> Result<(), Error> {
        self.check()?;
        Ok(self.progress.pause(programme)?)
    }

    pub fn resume(&mut self, programme: &mut Programme) -> Result<ContentEpoch, Error> {
        self.check()?;
        Ok(self.progress.resume(programme)?)
    }

    async fn read_snapshot(&mut self) -> Result<Option<Remote>, Error> {
        let (fresh, remote) = match self
            .selection
            .client
            .snapshot(&self.selection.target, self.selection.meta.rate)
            .await
        {
            Err(error @ (Error::NotFound | Error::Unplayable | Error::Unsupported)) => {
                self.state = FlushState::Invalidated;
                return Err(error);
            }
            result => result?,
        };
        let old = &self.selection.meta;
        if old.track_spans != fresh.track_spans
            || old.chapter_spans != fresh.chapter_spans
            || !old
                .tracks
                .iter()
                .map(|v| &v.id)
                .eq(fresh.tracks.iter().map(|v| &v.id))
            || !old
                .chapters
                .iter()
                .map(|v| v.id)
                .eq(fresh.chapters.iter().map(|v| v.id))
        {
            self.state = FlushState::Invalidated;
            return Err(Error::SelectionChanged);
        }
        Ok(remote)
    }

    /// Poll only at a bounded control cadence. A cancelled/failed PATCH is not
    /// replayed. If its read-back fails, the next flush can only read back.
    pub async fn flush(&mut self) -> Result<Flush, Error> {
        self.check()?;
        let client = self.selection.client;
        let _permit = client.acquire()?;
        if matches!(self.state, FlushState::Clean) {
            let fresh = self.read_snapshot().await?;
            match self.progress.prepare(fresh)? {
                Decision::Idle => return Ok(Flush::Idle),
                Decision::Conflict(remote) => {
                    self.state = FlushState::Invalidated;
                    return Ok(Flush::Conflict(remote));
                }
                Decision::Write(write) => {
                    let payload = serde_json::to_vec(&ProgressPatch::from(write))
                        .expect("finite fixed projection");
                    let target = &self.selection.target;
                    let mut path = format!("me/progress/{}", target.item.as_str());
                    if let Some(episode) = &target.episode {
                        path.push('/');
                        path.push_str(episode.as_str());
                    }
                    self.state = FlushState::AwaitingReadback(PatchStatus::OutcomeUnknown);
                    // Cancellation or a failure can leave work outstanding on
                    // the server even when the desired values are read back.
                    // Keep a client-wide write fence until explicit recovery.
                    client.write_uncertain.store(true, Ordering::Release);
                    let status = match client
                        .request(client.endpoint(&path, None), Some(payload))
                        .await
                    {
                        Ok(_) => {
                            client.write_uncertain.store(false, Ordering::Release);
                            PatchStatus::Accepted
                        }
                        Err(error) => PatchStatus::Failed(error),
                    };
                    self.state = FlushState::AwaitingReadback(status);
                }
            }
        }
        let FlushState::AwaitingReadback(status) = self.state else {
            unreachable!()
        };
        let fresh = self.read_snapshot().await?;
        self.state = if client.write_uncertain.load(Ordering::Acquire) {
            FlushState::Invalidated
        } else {
            FlushState::Clean
        };
        match self.progress.verify(fresh) {
            Ok(_) => Ok(Flush::Converged(status)),
            Err(abs_progress::Error::Conflict) => {
                self.state = FlushState::Invalidated;
                Ok(Flush::Conflict(fresh))
            }
            Err(error) => Err(error.into()),
        }
    }
}
