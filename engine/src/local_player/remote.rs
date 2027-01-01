// SPDX-License-Identifier: Apache-2.0
//! The player as the network side of this process may use it.
//!
//! Nothing here gives out a path, an open file or a lock. Titles are single
//! names. Identifiers, page cursors, rights, deadlines and limits for each
//! controller belong to the caller.
#![allow(
    dead_code,
    reason = "the LAN service uses most of it, and tests the rest"
)]

use super::{
    audio::{Changes, Command, Completion, Error, Percent, Refusal, State, Tags, MAX_POSITION_MS},
    library::{
        self, displayable, natural_order, Library, Listing, Selection, COPIES, MAX_LISTED, MAX_NAME,
    },
    preparing,
    server::{lock_player, Shared},
    source::{
        service,
        shelf::{self, Rows},
    },
};
use std::{collections::HashSet, fmt, sync::Arc, time::Instant};
use tokio::sync::{watch, OwnedSemaphorePermit};

/// The one player of this process. Clones share it. None of them keeps the
/// player alive, so shutdown need not wait for them. Its futures can be awaited
/// on any Tokio runtime.
#[derive(Clone)]
pub(crate) struct RemotePlayer {
    shared: Arc<Shared>,
}

/// The player is shutting down, or its thread has ended. It does not come back
/// in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gone;

impl RemotePlayer {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }

    /// All of it from one step. Only a short lock.
    pub(crate) fn snapshot(&self) -> Result<Snapshot, Gone> {
        let (sampled_at, status, preparing) = {
            let preparing = self.shared.preparing.look();
            let player = lock_player(&self.shared);
            let player = player
                .as_ref()
                .filter(|player| !player.has_ended())
                .ok_or(Gone)?;
            let (sampled_at, status) = (Instant::now(), player.status());
            let preparing = preparing.view(status.instance);
            (sampled_at, status, preparing)
        };
        Ok(Snapshot {
            sampled_at,
            state: match status.state {
                State::Stopped => RemoteState::Stopped,
                State::Playing => RemoteState::Playing,
                State::Paused => RemoteState::Paused,
                State::Failed => RemoteState::Failed,
            },
            track: status
                .instance
                .zip(status.track)
                .map(|(instance, path)| TrackView {
                    instance,
                    title: title_of_track(&path).to_owned(),
                    position_ms: status.rendered_position_ms.min(MAX_POSITION_MS),
                    duration_ms: status.duration_ms,
                }),
            queue: status.queue.map(|queue| QueueView {
                position: queue.position,
                length: queue.length,
                truncated: queue.truncated,
            }),
            skipped: status.last_skipped.map(|(path, error)| SkippedView {
                count: status.skipped,
                last_title: title_of_track(&path).to_owned(),
                last_error: error,
            }),
            error: status.error,
            volume: status.volume.get(),
            modes: ModesView {
                repeat: match status.modes.repeat {
                    Repeat::Off => "off",
                    Repeat::All => "all",
                    Repeat::One => "one",
                },
                shuffle: status.modes.shuffle,
                applies: !status.queue.is_some_and(|queue| queue.fixed),
            },
            tags: Some(status.tags).filter(|tags| *tags != Tags::NONE),
            jumps: status.seeks + status.clock_breaks,
            preparing,
        })
    }

    /// Subscribe first, then take the snapshot that the first wait starts from.
    pub(crate) fn changes(&self) -> Result<RemoteChanges, Gone> {
        lock_player(&self.shared)
            .as_ref()
            .filter(|player| !player.has_ended())
            .map(|player| RemoteChanges(player.changes(), self.shared.preparing.changes()))
            .ok_or(Gone)
    }

    /// Never waits for storage or the player. Check the right and the time left
    /// in the same step, right before this.
    pub(crate) fn hand_over(&self, command: RemoteCommand) -> Result<Handed, NotTaken> {
        let command = match command {
            RemoteCommand::Next => Command::Next,
            RemoteCommand::Previous => Command::Previous,
            RemoteCommand::Pause => Command::Pause,
            RemoteCommand::Resume => Command::Resume,
            RemoteCommand::Stop => Command::Stop,
            RemoteCommand::Seek {
                position_ms,
                instance,
            } => Command::Seek {
                position_ms,
                instance: Some(instance),
            },
            RemoteCommand::Repeat(repeat) => Command::Repeat(repeat),
            RemoteCommand::Shuffle(on) => Command::Shuffle(on),
            RemoteCommand::Volume(percent) => {
                Command::Volume(percent.try_into().unwrap_or(Percent::FULL))
            }
        };
        self.give(command).map_err(|(reason, _)| reason)
    }

    /// Like `hand_over`, for what was prepared. Gives `held` back in any case and
    /// never drops it, so this can be called under a lock that dropping it takes.
    #[must_use = "dropping `held` may take a lock"]
    pub(crate) fn play<H>(&self, mut prepared: Prepared<H>) -> (Result<Handed, NotTaken>, H) {
        const ONCE: &str = "only taken here or on drop";
        let held = prepared.held.take().expect(ONCE);
        if let Some((entry, press)) = prepared.later.take().zip(prepared.press.as_ref()) {
            let result = if self.is_gone() {
                Err(NotTaken::Gone)
            } else if preparing::begin(&self.shared, entry, press) {
                Ok(Handed(Answer::Now(Outcome::Done)))
            } else {
                Err(NotTaken::Full)
            };
            return (result, held);
        }
        let mut opened = prepared.opened.take().expect(ONCE);
        let result = match self.give(opened.command) {
            Ok(handed) => Ok(handed),
            Err((reason, command)) => {
                opened.command = command;
                opened.close();
                Err(reason)
            }
        };
        (result, held)
    }

    fn give(&self, command: Command) -> Result<Handed, (NotTaken, Command)> {
        preparing::hand_over(&self.shared, command)
            .map(|completion| Handed(Answer::Player(completion)))
            .map_err(|(refusal, command)| (refusal.map_or(NotTaken::Gone, NotTaken::from), command))
    }

    /// Ends only the waiting for a copy, and says whether there was any.
    pub(crate) fn stop_waiting(&self) -> Handed {
        Handed(Answer::Now(match self.shared.preparing.forget() {
            true => Outcome::Done,
            false => Outcome::NotActive,
        }))
    }

    fn is_gone(&self) -> bool {
        lock_player(&self.shared)
            .as_ref()
            .is_none_or(|player| player.has_ended())
    }

    /// Reads one folder, once, in playing order. Waits for storage. `held` is
    /// dropped only when storage has really answered, also if this call is given
    /// up: put the controller's own permit in it. That can happen on any thread,
    /// and right here if nothing is read. So hold no lock that dropping it takes,
    /// neither while this future is polled nor when it is dropped.
    pub(crate) async fn browse(
        &self,
        folder: &Entry,
        held: impl Send + 'static,
    ) -> Result<FolderList, LibraryError> {
        let folder = folder.clone();
        self.read(held, move |shared, _slot, _held| {
            if folder.is_of_server() {
                let rows = service::browse(&folder.path())?;
                return Ok(FolderList::of_server(folder, rows));
            }
            let listing = shared.library.browse(&folder.path())?;
            let mut list = FolderList::new(folder, listing);
            if list.path.is_empty() && shared.library.has_copies() {
                list.add_server();
            }
            Ok(list)
        })
        .await
    }

    /// Opens a file, or reads the names of a folder afresh, and checks that it is
    /// still the kind the entry says. Waits for storage; `held` as for `browse`.
    /// Nothing plays until the result is handed over. Dropping this future or its
    /// result means that it never will.
    pub(crate) async fn prepare<H: Send + 'static>(
        &self,
        entry: &Entry,
        held: H,
    ) -> Result<Prepared<H>, LibraryError> {
        self.prepare_or_wait(entry, held, false).await
    }

    /// The same, but with `waits`, something that is not copied yet is no failure: its
    /// play then begins the copy, and the music starts by itself later.
    pub(crate) async fn prepare_or_wait<H: Send + 'static>(
        &self,
        entry: &Entry,
        held: H,
        waits: bool,
    ) -> Result<Prepared<H>, LibraryError> {
        let entry = entry.clone();
        // Not part of the call to storage, which can outlive this future.
        let press = preparing::Press::new(&self.shared);
        let read = self.read(held, move |shared, slot, held| {
            let directory = entry.kind == EntryKind::Folder;
            let opened = if entry.is_of_server() {
                let Some(copy) = service::ready(&entry.path(), !waits)? else {
                    return Ok(Prepared {
                        opened: None,
                        later: Some(entry),
                        held: Some(held),
                        press: None,
                    });
                };
                open_found(&shared.library, copy)
            } else {
                shared.library.open_listed(&entry.path(), directory)
            };
            Ok(Prepared {
                opened: Some(Opened {
                    command: command_for(opened?),
                    slot,
                    shared: Arc::clone(shared),
                }),
                later: None,
                held: Some(held),
                press: None,
            })
        });
        let mut prepared = read.await?;
        prepared.press = Some(press);
        Ok(prepared)
    }

    async fn read<T: Send + 'static, H: Send + 'static>(
        &self,
        held: H,
        read: impl FnOnce(&Arc<Shared>, OwnedSemaphorePermit, H) -> Result<T, &'static str>
            + Send
            + 'static,
    ) -> Result<T, LibraryError> {
        if self.is_gone() {
            return Err(LibraryError::Gone);
        }
        let answered = self
            .shared
            .call_storage(move |shared, slot| read(shared, slot, held))
            .ok_or(LibraryError::Busy)?;
        match answered.await {
            Ok(answer) => answer.map_err(LibraryError::from_name),
            Err(_) => Err(LibraryError::Io),
        }
    }
}

pub(super) fn command_for(selection: Selection) -> Command {
    match selection {
        Selection::Track(track) => Command::Play(track),
        Selection::Folder(folder, _) => Command::PlayFolder(folder),
    }
}

/// The copy of what a server has, or one file of it.
pub(super) fn open_found(
    library: &Library,
    service::Copy { name, file, start }: service::Copy,
) -> Result<Selection, &'static str> {
    let folder = format!("{COPIES}{name}");
    let mut opened = library.open_listed(&folder, true)?;
    let Selection::Folder(files, _) = &mut opened else {
        return Ok(opened);
    };
    let Some(number) = file else {
        files.begin_at(start);
        return Ok(opened);
    };
    // The names begin with their numbers, so they are in the server's order.
    let index = number.checked_sub(1).ok_or("not_found")?;
    let file = files.names.get(index).ok_or("not_found")?;
    library.open_listed(&format!("{folder}/{file}"), false)
}

/// What was opened for a play, with the storage slot that it took. The slot is
/// kept until the file is closed, or left for the next storage call to close.
struct Opened {
    command: Command,
    slot: OwnedSemaphorePermit,
    shared: Arc<Shared>,
}

impl Opened {
    fn close(self) {
        self.shared.close(self.command, self.slot);
    }
}

pub(crate) struct RemoteChanges(Changes, watch::Receiver<()>);

impl RemoteChanges {
    /// Ends after any change except steady progress; several changes may end one
    /// wait. `Err` once the player is gone, however it ended. Safe to cancel.
    pub(crate) async fn wait(&mut self) -> Result<(), Gone> {
        tokio::select! {
            open = self.0.wait() => open.then_some(()).ok_or(Gone),
            Ok(()) = self.1.changed() => Ok(()),
        }
    }
}

/// Not `Debug`, and neither are its parts: titles must not reach a log.
pub(crate) struct Snapshot {
    /// Taken just before the position was read, so an age from it is never too
    /// small.
    pub(crate) sampled_at: Instant,
    pub(crate) state: RemoteState,
    pub(crate) track: Option<TrackView>,
    /// `None` for a single file.
    pub(crate) queue: Option<QueueView>,
    /// `None` if nothing was skipped.
    pub(crate) skipped: Option<SkippedView>,
    /// Set exactly when the state is `Failed`: a name of the player.
    pub(crate) error: Option<&'static str>,
    /// From 0 to 100, as it was set.
    pub(crate) volume: u8,
    pub(crate) modes: ModesView,
    /// `None` if the file says nothing about itself, or not yet.
    pub(crate) tags: Option<Tags>,
    /// Rises with each seek, real pause, real resume and lost second. Not for
    /// the wire.
    pub(crate) jumps: u64,
    /// What starts by itself once it is copied.
    pub(crate) preparing: Option<preparing::View>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteState {
    Stopped,
    Playing,
    Paused,
    Failed,
}

pub(crate) struct TrackView {
    pub(crate) instance: u64,
    /// File name without folder or extension. Untrusted text.
    pub(crate) title: String,
    /// At most 7 days, like the duration.
    pub(crate) position_ms: u64,
    pub(crate) duration_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QueueView {
    /// Counted from 1.
    pub(crate) position: usize,
    pub(crate) length: usize,
    /// The folder holds more files than the queue.
    pub(crate) truncated: bool,
}

/// How a folder goes on, as it was set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModesView {
    /// `off`, `all` or `one`.
    pub(crate) repeat: &'static str,
    pub(crate) shuffle: bool,
    /// Not for a book or an episode that plays.
    pub(crate) applies: bool,
}

#[derive(PartialEq, Eq)]
pub(crate) struct SkippedView {
    pub(crate) count: usize,
    pub(crate) last_title: String,
    pub(crate) last_error: &'static str,
}

impl Snapshot {
    /// Whether nothing but the position and its time differs. Counts jumps.
    pub(crate) fn is_same_event(&self, earlier: &Self) -> bool {
        let same_track = match (&self.track, &earlier.track) {
            (None, None) => true,
            (Some(now), Some(then)) => {
                now.instance == then.instance
                    && now.title == then.title
                    && now.duration_ms == then.duration_ms
            }
            _ => false,
        };
        same_track
            && self.state == earlier.state
            && self.queue == earlier.queue
            && self.skipped == earlier.skipped
            && self.error == earlier.error
            && self.volume == earlier.volume
            && self.modes == earlier.modes
            && self.tags == earlier.tags
            && self.jumps == earlier.jumps
            && self.preparing == earlier.preparing
    }
}

pub(crate) use super::audio::Repeat;

/// All but a play, which [`RemotePlayer::play`] takes.
pub(crate) enum RemoteCommand {
    Next,
    Previous,
    Pause,
    Resume,
    Stop,
    /// Always for one playback: there is no seek without an instance here.
    Seek {
        position_ms: u64,
        instance: u64,
    },
    /// Above 100 counts as 100.
    Volume(u8),
    Repeat(Repeat),
    Shuffle(bool),
}

/// Not queued: it has no effect, now or later. A file it held is closed on
/// another thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotTaken {
    /// Never for `Stop`.
    Full,
    Gone,
}

impl From<Refusal> for NotTaken {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Full => Self::Full,
            Refusal::Unavailable => Self::Gone,
        }
    }
}

/// A command that was taken. Dropping this cancels nothing.
pub(crate) struct Handed(Answer);

enum Answer {
    Player(Completion),
    /// Carried out already, without the player's thread.
    Now(Outcome),
}

impl Handed {
    /// Waits for as long as the player needs. Safe to cancel and call again, so
    /// keep it after the client was told `unknown`.
    pub(crate) async fn finished(&mut self) -> Outcome {
        match &mut self.0 {
            Answer::Player(completion) => Outcome::of(completion.finished().await),
            Answer::Now(outcome) => *outcome,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Carried out, and visible in the snapshot. No proof of sound.
    Done,
    /// Refused by the player's thread, without effect, like the next two.
    NotActive,
    InvalidPosition,
    TrackChanged,
    /// The player ended first, or reported something unexpected.
    Unknown,
}

impl Outcome {
    fn of(answer: Option<Result<Option<u64>, Error>>) -> Self {
        match answer {
            // Sleep's generation is a local-socket result. The network has no sleep command.
            Some(Ok(_)) => Self::Done,
            Some(Err(Error::NotActive)) => Self::NotActive,
            Some(Err(Error::InvalidPosition)) => Self::InvalidPosition,
            Some(Err(Error::TrackChanged)) => Self::TrackChanged,
            Some(Err(_)) | None => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EntryKind {
    Folder,
    Track,
}

/// A name in the library and its kind, not its contents. Holds the path, but has
/// no way to read it, and `Debug` shows only the kind. Equal entries name the
/// same place and kind, so an identifier can be found again by entry.
///
/// Entries of one list share the path of their folder, and keep it in memory as
/// long as any of them exists, also without the list. To limit the memory of
/// many entries, count [`own_bytes`](Self::own_bytes) of each, and
/// [`path_bytes`](Self::path_bytes) once for each [`path_id`](Self::path_id).
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    /// From the library root, without a final slash. Shared by a whole list.
    parent: Arc<str>,
    /// Empty only for the root.
    name: Box<str>,
    /// Only for what a server has: its name there is an ID. See `source::shelf`.
    title: Option<Box<str>>,
    kind: EntryKind,
}

impl Entry {
    /// The library root, which can be browsed and played.
    pub(crate) fn root() -> Self {
        Self {
            parent: "".into(),
            name: "".into(),
            title: None,
            kind: EntryKind::Folder,
        }
    }

    pub(crate) fn kind(&self) -> EntryKind {
        self.kind
    }

    /// `None` for the root. A folder's name, or a file's without extension.
    pub(crate) fn title(&self) -> Option<&str> {
        if self.title.is_some() {
            return self.title.as_deref();
        }
        match self.kind {
            _ if self.name.is_empty() => None,
            EntryKind::Folder => Some(&self.name),
            EntryKind::Track => Some(title_of_file(&self.name)),
        }
    }

    /// Bytes that this entry alone keeps in memory, apart from what the allocator
    /// adds.
    pub(crate) fn own_bytes(&self) -> usize {
        let title = self.title.as_ref().map_or(0, |title| title.len());
        size_of::<Self>() + self.name.len() + title
    }

    /// The same for the path of its folder.
    pub(crate) fn path_bytes(&self) -> usize {
        // With the two counts of an `Arc`.
        2 * size_of::<usize>() + self.parent.len()
    }

    /// Which path in memory `path_bytes` is about. Two entries that exist at the
    /// same time have the same number exactly if they share it. Clones do, and
    /// so do all entries of one list. The folder itself does not share it with
    /// what is in it, and neither do two readings of one folder.
    ///
    /// It is an address. So it means nothing once no entry with it is left, and
    /// must not leave this process.
    pub(crate) fn path_id(&self) -> usize {
        // Different even for empty paths, because each has counts of its own.
        Arc::as_ptr(&self.parent).cast::<u8>().addr()
    }

    /// Whether both keep the very same path in memory: see `path_id`.
    pub(crate) fn shares_path_with(&self, other: &Self) -> bool {
        self.path_id() == other.path_id()
    }

    /// No path in the library begins with a slash.
    fn is_of_server(&self) -> bool {
        self.parent.starts_with(shelf::ROOT) || self.name.starts_with(shelf::ROOT)
    }

    /// As the library or the server takes it.
    pub(super) fn path(&self) -> String {
        if self.name.is_empty() {
            ".".to_owned()
        } else if self.parent.is_empty() {
            self.name.to_string()
        } else {
            format!("{}/{}", self.parent, self.name)
        }
    }
}

impl fmt::Debug for Entry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Entry")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// As the list shows it. The name of a copy begins with a number, which only keeps the
/// order of the server.
pub(super) fn title_of_track(path: &str) -> &str {
    let title = title_of_file(path);
    match title.split_once(' ') {
        Some((number, rest))
            if path.starts_with(COPIES)
                && !rest.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            rest
        }
        _ => title,
    }
}

fn title_of_file(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(title, _)| title)
}

/// One reading of a folder. It never changes, so its pages are stable: hold it
/// for as long as its cursors are valid. Holds no file open.
pub(crate) struct FolderList {
    folder: Entry,
    /// The parent of every entry here.
    path: Arc<str>,
    /// All names, one after the other, and where each ends.
    names: Box<str>,
    ends: Box<[(u32, EntryKind)]>,
    /// One for each entry, or none at all.
    titles: Box<[Option<Box<str>>]>,
    truncated: bool,
}

impl FolderList {
    fn new(folder: Entry, listing: Listing) -> Self {
        let mut names = String::new();
        let mut ends = Vec::with_capacity(listing.entries.len());
        for entry in &listing.entries {
            names.push_str(&entry.name);
            let kind = if entry.directory {
                EntryKind::Folder
            } else {
                EntryKind::Track
            };
            // A listing is far smaller than 4 GiB.
            ends.push((names.len() as u32, kind));
        }
        let path = if folder.name.is_empty() {
            "".into()
        } else {
            folder.path().into()
        };
        Self {
            folder,
            path,
            names: names.into_boxed_str(),
            ends: ends.into_boxed_slice(),
            titles: Box::default(),
            truncated: listing.truncated,
        }
    }

    fn of_server(folder: Entry, found: Rows) -> Self {
        let mut titles = Vec::with_capacity(found.rows.len());
        let mut entries = Vec::with_capacity(found.rows.len());
        let mut truncated = found.truncated;
        let mut names = HashSet::with_capacity(found.rows.len());
        for row in found.rows {
            // The service sees to all of this. It may be of another version, or another user.
            let fits = row.name.len() + row.title.len() <= MAX_NAME;
            let shown = displayable(&row.title) && !row.title.contains('/');
            let named = displayable(&row.name) && !row.name.is_empty() && !row.name.contains('/');
            let is_new = names.insert(row.name.clone());
            let is_good = is_new && named && shown && fits && !row.title.is_empty();
            if !is_good || entries.len() == MAX_LISTED {
                truncated = true;
                continue;
            }
            titles.push(Some(row.title.into_boxed_str()));
            entries.push(library::Entry {
                name: row.name,
                directory: row.directory,
            });
        }
        let listing = Listing {
            entries,
            truncated,
            unsupported_names: 0,
        };
        Self {
            titles: titles.into_boxed_slice(),
            ..Self::new(folder, listing)
        }
    }

    /// Adds the folder of the server to the root, in its place among the others.
    fn add_server(&mut self) {
        let mut entries: Vec<_> = self.page(0, MAX_LISTED).collect();
        if entries.len() == MAX_LISTED {
            entries.pop();
            self.truncated = true;
        }
        let before = |entry: &Entry| natural_order(&entry.name, shelf::TITLE).is_lt();
        let at = entries.partition_point(before);
        let server = Entry {
            parent: Arc::clone(&self.path),
            name: shelf::ROOT.into(),
            title: Some(shelf::TITLE.into()),
            kind: EntryKind::Folder,
        };
        entries.insert(at, server);
        let mut names = String::new();
        let mut ends = Vec::with_capacity(entries.len());
        for entry in &entries {
            names.push_str(&entry.name);
            ends.push((names.len() as u32, entry.kind));
        }
        self.names = names.into_boxed_str();
        self.ends = ends.into_boxed_slice();
        self.titles = entries.into_iter().map(|entry| entry.title).collect();
    }

    /// The folder itself.
    pub(crate) fn folder(&self) -> &Entry {
        &self.folder
    }

    /// At most 1,024, folders and playable files mixed, in playing order.
    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    /// Clamped to what there is. The caller picks the page size.
    pub(crate) fn page(&self, first: usize, count: usize) -> impl Iterator<Item = Entry> + '_ {
        let end = first.saturating_add(count).min(self.len());
        (first..end).map(move |index| {
            let start = index.checked_sub(1).map_or(0, |last| self.ends[last].0);
            let (end, kind) = self.ends[index];
            Entry {
                parent: Arc::clone(&self.path),
                name: self.names[start as usize..end as usize].into(),
                title: self.titles.get(index).cloned().flatten(),
                kind,
            }
        })
    }

    /// The folder holds more, and what is missing can be any part of it.
    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    /// Everything this keeps in memory, apart from what the allocator adds.
    pub(crate) fn held_bytes(&self) -> usize {
        size_of::<Self>()
            + self.folder.parent.len()
            + self.folder.name.len()
            + self.path.len()
            + self.names.len()
            + size_of_val(&*self.ends)
            + size_of_val(&*self.titles)
            + self
                .titles
                .iter()
                .flatten()
                .map(|title| title.len())
                .sum::<usize>()
    }
}

/// Something that can be played, open and checked. Keeps its storage slot until
/// it is handed over, or its file is closed on another thread: do not let it
/// wait for anything. Dropping it drops `held` on the same thread; to do that
/// elsewhere, use [`discard`](Self::discard).
pub(crate) struct Prepared<H> {
    opened: Option<Opened>,
    /// Instead of that, something that is to be copied first.
    later: Option<Entry>,
    held: Option<H>,
    /// Always there once `prepare` has returned this.
    press: Option<preparing::Press>,
}

impl<H> Prepared<H> {
    /// Gives up the play and returns `held`, never dropping it. So a stop can
    /// drop a waiting play under a lock that dropping `held` takes.
    #[must_use = "dropping `held` may take a lock"]
    pub(crate) fn discard(mut self) -> H {
        self.held.take().expect("only taken here or by a play")
    }
}

impl<H> Drop for Prepared<H> {
    fn drop(&mut self) {
        if let Some(opened) = self.opened.take() {
            opened.close();
        }
    }
}

/// Every way in which `browse` and `prepare` fail. Nothing was handed over, so
/// none of them is an unknown outcome. On the wire they become:
///
/// | Error | For a play | For a browse |
/// | --- | --- | --- |
/// | `Busy` | rejected `library_busy` | `rate_limited` |
/// | `NotFound` | rejected `not_found` | `not_found` |
/// | `PermissionDenied` | rejected `permission_denied` | `not_found` |
/// | `NothingPlayable` | rejected `nothing_playable` | does not occur |
/// | `NotARegularFile` | rejected `not_a_regular_file` | `not_found` |
/// | `UnsupportedType` | rejected `unsupported_type` | `not_found` |
/// | `UnsupportedKernel` | rejected `unsupported_kernel` | `unavailable` |
/// | `Io` | rejected `library_io` | `unavailable` |
/// | `Gone` | error `unavailable` | `unavailable` |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibraryError {
    /// All storage calls are taken, or the system has no thread to spare.
    Busy,
    /// Not there, not reachable without a symlink, or now another kind.
    NotFound,
    PermissionDenied,
    NothingPlayable,
    NotARegularFile,
    UnsupportedType,
    UnsupportedKernel,
    Io,
    Gone,
}

impl LibraryError {
    fn from_name(name: &'static str) -> Self {
        match name {
            "not_found" | "path_refused" => Self::NotFound,
            "permission_denied" => Self::PermissionDenied,
            "nothing_playable" => Self::NothingPlayable,
            "not_a_regular_file" => Self::NotARegularFile,
            "unsupported_type" => Self::UnsupportedType,
            // Only from the source service: a copy is being made.
            "library_busy" => Self::Busy,
            "unsupported_kernel" => Self::UnsupportedKernel,
            _ => Self::Io,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{server::NO_THREADS, Scratch};
    use nix::{sys::stat::Mode, unistd::mkfifo};
    use std::{
        collections::{HashMap, HashSet},
        fs,
        future::Future,
        hash::Hash,
        os::unix::fs::symlink,
        path::{Path, PathBuf},
        sync::{mpsc, Mutex},
        time::Duration,
    };
    use tokio::{runtime::Runtime, time::timeout};

    const LIMIT: Duration = Duration::from_secs(20);

    struct Rig {
        remote: RemotePlayer,
        library: PathBuf,
        _scratch: Scratch,
    }

    impl Rig {
        /// Its tools do not exist, so whatever is played fails at once.
        ///
        /// Not to be called inside a runtime: finding the current user makes and
        /// drops one, which Tokio refuses there.
        fn new() -> Self {
            let scratch = Scratch::new();
            let library = scratch.0.join("library");
            fs::create_dir(&library).unwrap();
            Self {
                remote: RemotePlayer::new(Shared::idle(&library)),
                library,
                _scratch: scratch,
            }
        }

        fn file(&self, name: &str) {
            let path = self.library.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }

        async fn browse(&self, folder: &Entry) -> FolderList {
            self.remote.browse(folder, ()).await.unwrap()
        }

        /// The entry with this title in a folder.
        async fn entry(&self, folder: &Entry, title: &str) -> Entry {
            let list = self.browse(folder).await;
            let found = list
                .page(0, usize::MAX)
                .find(|entry| entry.title() == Some(title));
            found.unwrap()
        }

        fn free_slots(&self) -> usize {
            self.remote.shared.library_calls.available_permits()
        }

        /// How often this process has a file of the library open.
        fn count_open(&self, name: &str) -> usize {
            let path = self.library.join(name).canonicalize().unwrap();
            fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(|link| fs::read_link(link.ok()?.path()).ok())
                .filter(|target| *target == path)
                .count()
        }

        fn order(&self, command: Command) {
            let player = lock_player(&self.remote.shared);
            assert!(player.as_ref().unwrap().hand_over(command).is_ok());
        }

        /// Keeps the player's thread busy until the result is dropped.
        fn hold(&self) -> mpsc::Sender<()> {
            let (running, is_running) = mpsc::channel();
            let (held, release) = mpsc::channel();
            self.order(Command::Hold { running, release });
            is_running.recv_timeout(LIMIT).unwrap();
            held
        }
    }

    fn runtime() -> Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    }

    /// The rig is made first, outside the runtime that the test runs in.
    fn run<T: Future<Output = ()>>(test: impl FnOnce(Rig) -> T) {
        let test = test(Rig::new());
        runtime().block_on(async { timeout(LIMIT, test).await.unwrap() });
    }

    async fn until(what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + LIMIT / 2;
        while !ready() {
            assert!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    fn titles(entries: impl Iterator<Item = Entry>) -> Vec<String> {
        entries
            .map(|entry| entry.title().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn pages_are_in_playing_order_and_do_not_change() {
        run(|rig| async move {
            for name in [
                "10.flac",
                "2.b.MP3",
                "1/x.wav",
                "notes.txt",
                "B.wav",
                "a.wav",
            ] {
                rig.file(name);
            }
            symlink("a.wav", rig.library.join("link.wav")).unwrap();
            let list = rig.browse(&Entry::root()).await;
            assert_eq!(list.folder(), &Entry::root());
            assert_eq!((list.len(), list.truncated()), (5, false));
            assert_eq!(titles(list.page(0, 2)), ["1", "2.b"]);
            let kinds: Vec<_> = list.page(0, 2).map(|entry| entry.kind()).collect();
            assert_eq!(kinds, [EntryKind::Folder, EntryKind::Track]);

            // What happens to the folder later does not show in its pages.
            fs::remove_file(rig.library.join("a.wav")).unwrap();
            rig.file("0.wav");
            assert_eq!(titles(list.page(2, 2)), ["10", "a"]);
            assert_eq!(titles(list.page(4, 2)), ["B"]);
            assert_eq!(titles(list.page(2, 2)), ["10", "a"]);
            for (first, count) in [(5, 1), (9, 64), (usize::MAX, usize::MAX), (0, 0)] {
                assert_eq!(list.page(first, count).count(), 0);
            }
            let again = rig.browse(&Entry::root()).await;
            assert_eq!(titles(again.page(0, 64)), ["0", "1", "2.b", "10", "B"]);
            // An entry read again is the same entry, but not one elsewhere.
            assert!(again.page(1, 1).eq(list.page(0, 1)));
            let folder = list.page(0, 1).next().unwrap();
            rig.file("1/10.flac");
            let inside = rig.browse(&folder).await;
            assert_eq!(inside.folder(), &folder);
            assert_eq!(titles(inside.page(0, 64)), ["10", "x"]);
            assert!(inside.page(0, 1).ne(list.page(2, 1)));
        });
    }

    #[test]
    fn nothing_printable_names_a_path() {
        run(|rig| async move {
            rig.file("secret/hidden.flac");
            let folder = rig.entry(&Entry::root(), "secret").await;
            let track = rig.entry(&folder, "hidden").await;
            fs::remove_dir_all(rig.library.join("secret")).unwrap();
            let error = rig.remote.prepare(&track, ()).await.err();
            for text in [
                format!("{folder:?} {track:?} {error:?}"),
                format!("{track:#?}"),
            ] {
                assert!(text.contains("Track"), "{text}");
                for part in ["secret", "hidden", "flac"] {
                    assert!(!text.contains(part), "{text}");
                }
            }
            assert_eq!(Entry::root().title(), None);
        });
    }

    #[test]
    fn a_full_list_of_the_longest_names_stays_small() {
        run(|rig| async move {
            let folder = "f".repeat(255);
            for index in 0..1_024 {
                rig.file(&format!("{folder}/{index:04}{}.flac", "x".repeat(246)));
            }
            let folder = rig.entry(&Entry::root(), &folder).await;
            let list = rig.browse(&folder).await;
            assert_eq!((list.len(), list.truncated()), (1_024, false));
            let names = 1_024 * 255;
            let entries: Vec<_> = list.page(0, 1_024).collect();
            for entry in &entries {
                assert_eq!(entry.own_bytes(), size_of::<Entry>() + 255);
                assert_eq!(entry.path_bytes(), 2 * size_of::<usize>() + 255);
                assert!(entry.shares_path_with(&entries[0]));
            }
            // Read again, the path is another copy, although the entry is equal.
            let again = rig.browse(&folder).await.page(0, 1).next().unwrap();
            assert!(again == entries[0] && !again.shares_path_with(&entries[0]));
            assert!(list.held_bytes() >= names);
            assert!(list.held_bytes() <= 320 * 1024, "{}", list.held_bytes());

            rig.file("more/1.wav");
            let more = rig.entry(&Entry::root(), "more").await;
            for index in 2..=1_025 {
                rig.file(&format!("more/{index}.wav"));
            }
            let list = rig.browse(&more).await;
            assert_eq!((list.len(), list.truncated()), (1_024, true));
            assert_eq!(titles(list.page(1_023, 64)), ["1024"]);
        });
    }

    #[test]
    fn entries_tell_which_path_they_share() {
        run(|rig| async move {
            for index in 0..100 {
                rig.file(&format!("album/{index}.flac"));
            }
            let folder = rig.entry(&Entry::root(), "album").await;
            let read = async || -> Vec<Entry> {
                let list = rig.browse(&folder).await;
                assert_ne!(list.folder().path_id(), folder_id(&list));
                // Two pages, which outlive the list.
                list.page(0, 64).chain(list.page(64, 64)).collect()
            };
            let (first, second) = (read().await, read().await);
            assert_eq!(first.len(), 100);
            assert!(first == second);
            for entries in [&first, &second] {
                let id = entries[0].path_id();
                assert!(entries.iter().all(|entry| entry.path_id() == id));
                assert_eq!(entries[1].clone().path_id(), id);
            }
            assert_ne!(first[0].path_id(), second[0].path_id());

            // As the network side counts: each path once, however many share it.
            let mut paths = HashMap::new();
            for entry in first.iter().chain(&second) {
                paths.insert(entry.path_id(), entry.path_bytes());
            }
            assert_eq!(paths.len(), 2);
            let bytes = 2 * (2 * size_of::<usize>() + "album".len());
            assert_eq!(paths.values().sum::<usize>(), bytes);

            // No number is used twice at a time, not even for empty paths.
            let roots: Vec<_> = (0..1_000).map(|_| Entry::root()).collect();
            let ids = roots.iter().chain([&first[0], &second[0]]);
            let ids: HashSet<_> = ids.map(Entry::path_id).collect();
            assert_eq!(ids.len(), 1_002);
        });
    }

    fn folder_id(list: &FolderList) -> usize {
        list.page(0, 1).next().unwrap().path_id()
    }

    /// The network side keeps entries in tables that threads share, and its
    /// futures own a player and an entry. This is checked by compiling it.
    #[test]
    fn entries_and_futures_can_be_shared_and_sent() {
        fn table_key<T: Send + Sync + Eq + Hash + 'static>() {}
        table_key::<Entry>();
        fn sent<T>(future: impl Future<Output = T> + Send + 'static) {
            drop(future);
        }
        let rig = Rig::new();
        let (remote, entry) = (rig.remote.clone(), Entry::root());
        sent(async move { remote.browse(&entry, ()).await });
        let (remote, entry) = (rig.remote.clone(), Entry::root());
        sent(async move { remote.prepare(&entry, ()).await });
        let mut changes = rig.remote.changes().unwrap();
        sent(async move { changes.wait().await });
        let mut handed = rig.remote.hand_over(RemoteCommand::Stop).unwrap();
        sent(async move { handed.finished().await });
    }

    /// The caller holds a lock that everybody needs. Whatever else hangs or has
    /// failed, that must be over at once.
    #[test]
    fn handing_over_neither_waits_nor_panics() {
        run(|rig| async move {
            rig.file("1.flac");
            let track = rig.entry(&Entry::root(), "1").await;
            let prepared = rig.remote.prepare(&track, ()).await.unwrap();
            let shared = &rig.remote.shared;
            let storage_hangs = shared.library.hang.write().await;
            let closing_hangs = shared.hang_closing.write().await;
            let busy = rig.hold();
            for _ in 0..4 {
                assert!(rig.remote.hand_over(RemoteCommand::Pause).is_ok());
            }
            let poisoned = std::thread::spawn({
                let shared = Arc::clone(shared);
                move || {
                    let _player = lock_player(&shared);
                    panic!("poisons the player lock on purpose");
                }
            });
            assert!(poisoned.join().is_err());

            let (done, is_done) = mpsc::channel();
            std::thread::spawn({
                let remote = rig.remote.clone();
                move || {
                    let (play, ()) = remote.play(prepared);
                    let pause = remote.hand_over(RemoteCommand::Pause);
                    let stop = remote.hand_over(RemoteCommand::Stop);
                    let _ = done.send((play.err(), pause.err(), stop));
                }
            });
            let (play, pause, stop) = is_done.recv_timeout(LIMIT / 2).unwrap();
            assert_eq!((play, pause), (Some(NotTaken::Full), Some(NotTaken::Full)));
            // Taken, and owned by the player from here on.
            let mut stop = stop.unwrap();
            let early = timeout(Duration::from_millis(20), stop.finished()).await;
            assert!(early.is_err());
            drop(busy);
            assert_eq!(stop.finished().await, Outcome::Done);
            drop((storage_hangs, closing_hangs));
        });
    }

    #[test]
    fn an_entry_that_became_something_else_is_not_played() {
        run(|rig| async move {
            for name in ["track.flac", "folder/1.flac", "folder.flac/1.flac"] {
                rig.file(name);
            }
            rig.file("empty/notes.txt");
            let root = Entry::root();
            let track = rig.entry(&root, "track").await;
            let folder = rig.entry(&root, "folder").await;
            // A folder named like a file is a folder with its whole name.
            let named = rig.entry(&root, "folder.flac").await;
            let empty = rig.entry(&root, "empty").await;
            for entry in [&track, &folder, &named, &root] {
                assert!(rig.remote.prepare(entry, ()).await.is_ok(), "{entry:?}");
            }
            let failure = async |entry: &Entry| rig.remote.prepare(entry, ()).await.err();
            assert_eq!(failure(&empty).await, Some(LibraryError::NothingPlayable));
            let browsed = rig.remote.browse(&track, ()).await.err();
            assert_eq!(browsed, Some(LibraryError::NotFound));

            let path = |name: &str| rig.library.join(name);
            let swap = |from: &str, to: &Path| fs::rename(path(from), to).unwrap();
            // Each becomes the other kind, with something playable in it.
            let aside = path("aside");
            swap("track.flac", &aside);
            swap("folder.flac", &path("track.flac"));
            fs::copy(&aside, path("folder.flac")).unwrap();
            swap("folder", &path("moved"));
            fs::copy(&aside, path("folder")).unwrap();
            for entry in [&track, &named, &folder] {
                assert_eq!(failure(entry).await, Some(LibraryError::NotFound));
            }
            fs::remove_dir_all(path("track.flac")).unwrap();
            assert_eq!(failure(&track).await, Some(LibraryError::NotFound));
            symlink(&aside, path("track.flac")).unwrap();
            assert_eq!(failure(&track).await, Some(LibraryError::NotFound));
            fs::remove_file(path("track.flac")).unwrap();
            mkfifo(&path("track.flac"), Mode::S_IRWXU).unwrap();
            assert_eq!(failure(&track).await, Some(LibraryError::NotARegularFile));
            // The same kind again, although another file, is played.
            fs::remove_file(path("track.flac")).unwrap();
            swap("aside", &path("track.flac"));
            assert_eq!(failure(&track).await, None);
        });
    }

    #[test]
    fn only_a_copy_is_shown_without_its_number() {
        let copy = |name: &str| title_of_track(&format!("{COPIES}0a/{name}")).to_owned();
        assert_eq!(copy("1 Long.mp3"), "Long");
        assert_eq!(copy("01 01 Part 1.mp3"), "01 Part 1");
        assert_eq!(copy("1.mp3"), "1");
        assert_eq!(title_of_track("album/1 first.flac"), "1 first");
        assert_eq!(title_of_track("source/0a/1 first.flac"), "1 first");
    }

    #[test]
    fn a_play_is_shown_with_titles_only() {
        run(|rig| async move {
            rig.file("album/2.flac");
            rig.file("album/1. first.flac");
            let mut changes = rig.remote.changes().unwrap();
            let before = rig.remote.snapshot().unwrap();
            assert_eq!((before.state, before.jumps), (RemoteState::Stopped, 0));
            assert!(before.track.is_none() && before.queue.is_none() && before.error.is_none());

            let album = rig.entry(&Entry::root(), "album").await;
            let prepared = rig.remote.prepare(&album, ()).await.unwrap();
            // Only prepared, so nothing has happened.
            assert!(rig.remote.snapshot().unwrap().is_same_event(&before));
            let mut handed = rig.remote.play(prepared).0.unwrap();
            // Done, although nothing can be heard.
            assert_eq!(handed.finished().await, Outcome::Done);
            assert_eq!(handed.finished().await, Outcome::Done);
            assert_eq!(changes.wait().await, Ok(()));
            let started = Instant::now();
            let failed = rig.remote.snapshot().unwrap();
            assert!(failed.sampled_at >= started);
            assert!(!failed.is_same_event(&before));
            assert_eq!(failed.state, RemoteState::Failed);
            assert_eq!(failed.error, Some("output_unavailable"));
            let track = failed.track.as_ref().unwrap();
            assert_eq!((track.instance, track.title.as_str()), (1, "1. first"));
            assert_eq!((track.position_ms, track.duration_ms), (0, None));
            let queue = failed.queue.unwrap();
            assert_eq!((queue.position, queue.length), (1, 2));

            let outcome = async |command| {
                let mut handed = rig.remote.hand_over(command).unwrap();
                handed.finished().await
            };
            let seek = |position_ms| RemoteCommand::Seek {
                position_ms,
                instance: 1,
            };
            assert_eq!(outcome(seek(0)).await, Outcome::NotActive);
            assert_eq!(outcome(seek(u64::MAX)).await, Outcome::InvalidPosition);
            assert_eq!(outcome(RemoteCommand::Volume(40)).await, Outcome::Done);
            let quieter = rig.remote.snapshot().unwrap();
            assert_eq!((quieter.volume, quieter.jumps), (40, failed.jumps));
            assert!(!quieter.is_same_event(&failed));
            assert_eq!(outcome(RemoteCommand::Volume(100)).await, Outcome::Done);
            assert_eq!(outcome(RemoteCommand::Stop).await, Outcome::Done);
            let stopped = rig.remote.snapshot().unwrap();
            assert!(stopped.is_same_event(&before));
        });
    }

    #[test]
    fn only_expected_answers_are_told_apart() {
        for (answer, outcome) in [
            (Some(Ok(None)), Outcome::Done),
            (Some(Err(Error::NotActive)), Outcome::NotActive),
            (Some(Err(Error::InvalidPosition)), Outcome::InvalidPosition),
            (Some(Err(Error::TrackChanged)), Outcome::TrackChanged),
            (Some(Err(Error::Internal)), Outcome::Unknown),
            (Some(Err(Error::Library("not_found"))), Outcome::Unknown),
            (None, Outcome::Unknown),
        ] {
            assert_eq!(Outcome::of(answer), outcome, "{answer:?}");
        }
    }

    #[test]
    fn steady_progress_is_no_event_but_a_jump_is() {
        let snapshot = |position_ms, jumps, title: &str, duration_ms, count| Snapshot {
            sampled_at: Instant::now(),
            state: RemoteState::Playing,
            track: Some(TrackView {
                instance: 1,
                title: title.into(),
                position_ms,
                duration_ms,
            }),
            queue: None,
            skipped: Some(SkippedView {
                count,
                last_title: "bad".into(),
                last_error: "not_found",
            }),
            error: None,
            volume: 100,
            modes: ModesView {
                repeat: "off",
                shuffle: false,
                applies: true,
            },
            tags: None,
            jumps,
            preparing: None,
        };
        let first = snapshot(0, 3, "a", None, 1);
        assert!(snapshot(9_000, 3, "a", None, 1).is_same_event(&first));
        for other in [
            snapshot(0, 4, "a", None, 1),
            snapshot(0, 3, "b", None, 1),
            snapshot(0, 3, "a", Some(1), 1),
            snapshot(0, 3, "a", None, 2),
        ] {
            assert!(!other.is_same_event(&first));
        }
    }

    #[test]
    fn a_call_that_was_given_up_counts_until_storage_answers() {
        run(|rig| async move {
            rig.file("1.flac");
            let root = Entry::root();
            let track = rig.entry(&root, "1").await;
            let held = Arc::new(());
            let hang = rig.remote.shared.library.hang.write().await;
            for index in 0..4 {
                let short = Duration::from_millis(20);
                let given_up = if index % 2 == 0 {
                    let call = rig.remote.browse(&root, Arc::clone(&held));
                    timeout(short, call).await.is_err()
                } else {
                    let call = rig.remote.prepare(&track, Arc::clone(&held));
                    timeout(short, call).await.is_err()
                };
                assert!(given_up);
            }
            let refused = rig.remote.browse(&root, Arc::clone(&held)).await.err();
            assert_eq!(refused, Some(LibraryError::Busy));
            assert_eq!((Arc::strong_count(&held), rig.free_slots()), (5, 0));
            // Nothing else is affected.
            assert!(rig.remote.snapshot().is_ok());
            let mut stop = rig.remote.hand_over(RemoteCommand::Stop).unwrap();
            assert_eq!(stop.finished().await, Outcome::Done);
            drop(hang);
            until("still counted", || {
                (Arc::strong_count(&held), rig.free_slots()) == (1, 4)
            })
            .await;
            // The late answers were not played.
            let snapshot = rig.remote.snapshot().unwrap();
            assert_eq!(snapshot.state, RemoteState::Stopped);
            assert!(snapshot.track.is_none());
        });
    }

    /// Shutdown neither waits for storage nor is undone by its late answer.
    #[test]
    fn a_hung_call_does_not_hold_up_the_end_of_the_player() {
        run(|rig| async move {
            rig.file("1.flac");
            let root = Entry::root();
            let track = rig.entry(&root, "1").await;
            let held = Arc::new(());
            let hang = rig.remote.shared.library.hang.write().await;
            let short = Duration::from_millis(20);
            let browse = rig.remote.browse(&root, Arc::clone(&held));
            assert!(timeout(short, browse).await.is_err());
            let prepare = rig.remote.prepare(&track, Arc::clone(&held));
            assert!(timeout(short, prepare).await.is_err());

            let player = lock_player(&rig.remote.shared).take();
            let (ended, has_ended) = mpsc::channel();
            std::thread::spawn(move || {
                drop(player);
                let _ = ended.send(());
            });
            assert_eq!(has_ended.recv_timeout(LIMIT / 2), Ok(()));
            assert_eq!((Arc::strong_count(&held), rig.free_slots()), (3, 2));
            drop(hang);
            until("still counted", || {
                (Arc::strong_count(&held), rig.free_slots()) == (1, 4)
            })
            .await;
            assert_eq!(rig.remote.snapshot().err(), Some(Gone));
            until("still open", || rig.count_open("1.flac") == 0).await;
        });
    }

    /// As on the network side, which drops its runtime at shutdown.
    #[test]
    fn a_hung_call_does_not_hold_up_the_runtime_that_awaited_it() {
        run(|rig| async move {
            rig.file("1.flac");
            let root = Entry::root();
            let track = rig.entry(&root, "1").await;
            for preparing in [false, true] {
                let held = Arc::new(());
                let hang = rig.remote.shared.library.hang.write().await;
                let (ended, has_ended) = mpsc::channel();
                let waiting = std::thread::spawn({
                    let (remote, held) = (rig.remote.clone(), Arc::clone(&held));
                    let (root, track) = (root.clone(), track.clone());
                    move || {
                        let runtime = runtime();
                        let given_up = runtime.block_on(async {
                            let short = Duration::from_millis(50);
                            if preparing {
                                timeout(short, remote.prepare(&track, held)).await.is_err()
                            } else {
                                timeout(short, remote.browse(&root, held)).await.is_err()
                            }
                        });
                        drop(runtime);
                        let _ = ended.send(given_up);
                    }
                });
                // Storage still hangs, so nothing but the drop is waited for.
                let given_up = has_ended.recv_timeout(LIMIT / 2);
                assert_eq!(given_up, Ok(true), "preparing: {preparing}");
                assert_eq!((Arc::strong_count(&held), rig.free_slots()), (2, 3));
                drop(hang);
                until("still counted", || {
                    (Arc::strong_count(&held), rig.free_slots()) == (1, 4)
                })
                .await;
                waiting.join().unwrap();
            }
        });
    }

    #[test]
    fn what_is_prepared_counts_until_it_is_used_or_closed() {
        run(|rig| async move {
            rig.file("album/1.flac");
            let album = rig.entry(&Entry::root(), "album").await;
            let track = rig.entry(&album, "1").await;
            for entry in [&album, &track] {
                for way in ["dropped", "refused", "taken"] {
                    let held = Arc::new(());
                    let call = rig.remote.prepare(entry, Arc::clone(&held));
                    let prepared = call.await.unwrap();
                    assert_eq!((Arc::strong_count(&held), rig.free_slots()), (2, 3));
                    match way {
                        "dropped" => drop(prepared),
                        "refused" => {
                            let busy = rig.hold();
                            for _ in 0..4 {
                                assert!(rig.remote.hand_over(RemoteCommand::Pause).is_ok());
                            }
                            let (refused, returned) = rig.remote.play(prepared);
                            assert_eq!(refused.err(), Some(NotTaken::Full));
                            // Given back, and not dropped.
                            assert_eq!(Arc::strong_count(&held), 2);
                            drop(returned);
                            // Only a stop still has a place.
                            let mut stop = rig.remote.hand_over(RemoteCommand::Stop).unwrap();
                            drop(busy);
                            assert_eq!(stop.finished().await, Outcome::Done);
                            assert!(rig.remote.snapshot().unwrap().track.is_none());
                        }
                        _ => {
                            let (handed, returned) = rig.remote.play(prepared);
                            let mut handed = handed.unwrap();
                            assert_eq!((Arc::strong_count(&held), rig.free_slots()), (2, 4));
                            drop(returned);
                            assert_eq!(handed.finished().await, Outcome::Done);
                        }
                    }
                    until(way, || {
                        (Arc::strong_count(&held), rig.free_slots()) == (1, 4)
                    })
                    .await;
                }
            }
        });
    }

    /// The caller decides under a lock of its own, which its permit takes too.
    #[test]
    fn a_play_never_drops_what_the_caller_holds() {
        struct Permit(Arc<Mutex<()>>);
        impl Drop for Permit {
            fn drop(&mut self) {
                assert!(self.0.try_lock().is_ok(), "would wait for its own lock");
            }
        }
        run(|rig| async move {
            rig.file("1.flac");
            let root = Entry::root();
            let track = rig.entry(&root, "1").await;
            let authority = Arc::new(Mutex::new(()));
            for entry in [&root, &track] {
                let permit = Permit(Arc::clone(&authority));
                let prepared = rig.remote.prepare(entry, permit).await.unwrap();
                let permit = {
                    let _deciding = authority.lock().unwrap();
                    prepared.discard()
                };
                drop(permit);
                until("not closed", || rig.free_slots() == 4).await;
                assert_eq!(rig.count_open("1.flac"), 0);
            }
            assert!(rig.remote.snapshot().unwrap().track.is_none());
            for gone in [false, true] {
                for entry in [&root, &track] {
                    let permit = Permit(Arc::clone(&authority));
                    // In the second round the player goes only after this.
                    let prepared = rig.remote.prepare(entry, permit).await.unwrap();
                    let player = gone.then(|| lock_player(&rig.remote.shared).take());
                    let deciding = authority.lock().unwrap();
                    let (result, permit) = rig.remote.play(prepared);
                    assert_eq!(result.is_ok(), !gone);
                    drop(deciding);
                    drop(permit);
                    if let Some(player) = player {
                        *lock_player(&rig.remote.shared) = player;
                    }
                }
            }
        });
    }

    #[test]
    fn a_file_that_does_not_close_holds_up_nobody() {
        run(|rig| async move {
            rig.file("1.flac");
            let track = rig.entry(&Entry::root(), "1").await;
            for (threads, refused) in [(true, false), (true, true), (false, false), (false, true)] {
                let prepared = rig.remote.prepare(&track, ()).await.unwrap();
                let before = rig.free_slots();
                let hang = rig.remote.shared.hang_closing.write().await;
                NO_THREADS.set(!threads);
                if refused {
                    let busy = rig.hold();
                    let mut pauses: Vec<_> = (0..4)
                        .map(|_| rig.remote.hand_over(RemoteCommand::Pause).unwrap())
                        .collect();
                    let (result, ()) = rig.remote.play(prepared);
                    assert_eq!(result.err(), Some(NotTaken::Full));
                    drop(busy);
                    let last = pauses.last_mut().unwrap();
                    assert_eq!(last.finished().await, Outcome::NotActive);
                } else {
                    drop(prepared);
                }
                NO_THREADS.set(false);
                // Returned, although the file is still open.
                assert_eq!(rig.count_open("1.flac"), 1);
                let left_open = rig.remote.shared.count_left_open();
                if threads {
                    assert_eq!((rig.free_slots(), left_open), (before, 0));
                    drop(hang);
                    until("still open", || rig.free_slots() == before + 1).await;
                } else {
                    // Nothing runs for it, so it keeps no slot either.
                    assert_eq!((rig.free_slots(), left_open), (before + 1, 1));
                    drop(hang);
                    // Whatever reads storage next closes it first.
                    rig.browse(&Entry::root()).await;
                }
                assert_eq!(rig.count_open("1.flac"), 0);
            }

            // As many at once as there can be.
            let mut prepared = Vec::new();
            for _ in 0..4 {
                prepared.push(rig.remote.prepare(&track, ()).await.unwrap());
            }
            NO_THREADS.set(true);
            drop(prepared);
            NO_THREADS.set(false);
            assert_eq!(rig.remote.shared.count_left_open(), 4);
            assert_eq!((rig.count_open("1.flac"), rig.free_slots()), (4, 4));
            assert!(rig.remote.prepare(&track, ()).await.is_ok());
            assert_eq!(rig.remote.shared.count_left_open(), 0);
            until("still open", || rig.count_open("1.flac") == 0).await;
        });
    }

    /// One call hangs already, which must not matter to those after it.
    #[test]
    fn without_a_thread_for_storage_nothing_is_kept() {
        run(|rig| async move {
            let root = Entry::root();
            let hang = rig.remote.shared.library.hang.write().await;
            let hung = rig.remote.browse(&root, ());
            assert!(timeout(Duration::from_millis(20), hung).await.is_err());
            assert_eq!(rig.free_slots(), 3);
            let held = Arc::new(());
            NO_THREADS.set(true);
            // More often than there are slots.
            for _ in 0..3 {
                let browsed = rig.remote.browse(&root, Arc::clone(&held)).await.err();
                assert_eq!(browsed, Some(LibraryError::Busy));
                let prepared = rig.remote.prepare(&root, Arc::clone(&held)).await.err();
                assert_eq!(prepared, Some(LibraryError::Busy));
                assert_eq!((Arc::strong_count(&held), rig.free_slots()), (1, 3));
            }
            NO_THREADS.set(false);
            assert!(rig.remote.snapshot().is_ok());
            drop(hang);
            // Threads can be had again, so everything works as before.
            assert!(rig.remote.browse(&root, Arc::clone(&held)).await.is_ok());
            until("still counted", || {
                (Arc::strong_count(&held), rig.free_slots()) == (1, 4)
            })
            .await;
        });
    }

    #[test]
    fn files_left_open_that_hang_cost_one_call() {
        run(|rig| async move {
            rig.file("1.flac");
            let root = Entry::root();
            let track = rig.entry(&root, "1").await;
            let mut prepared = Vec::new();
            for _ in 0..4 {
                prepared.push(rig.remote.prepare(&track, ()).await.unwrap());
            }
            NO_THREADS.set(true);
            drop(prepared);
            NO_THREADS.set(false);
            let shared = &rig.remote.shared;
            assert_eq!((shared.count_left_open(), rig.free_slots()), (4, 4));

            let hang = shared.hang_closing.write().await;
            let closes = rig.remote.browse(&root, ());
            assert!(timeout(Duration::from_millis(20), closes).await.is_err());
            until("not begun", || shared.count_left_open() == 3).await;
            // More often than there are slots, and none of them is lost.
            for _ in 0..5 {
                rig.browse(&root).await;
                drop(rig.remote.prepare(&root, ()).await.unwrap());
            }
            until("still counted", || rig.free_slots() == 3).await;
            assert_eq!(shared.count_left_open(), 3);
            assert_eq!(rig.count_open("1.flac"), 4);
            drop(hang);
            until("still open", || {
                (rig.count_open("1.flac"), rig.free_slots()) == (0, 4)
            })
            .await;
            assert_eq!(shared.count_left_open(), 0);
        });
    }

    /// While closing hangs, refused plays may go on finding no thread.
    #[test]
    fn files_left_open_are_limited() {
        run(|rig| async move {
            rig.file("1.flac");
            let root = Entry::root();
            let track = rig.entry(&root, "1").await;
            let leave_open = async || {
                let prepared = rig.remote.prepare(&track, ()).await.unwrap();
                NO_THREADS.set(true);
                drop(prepared);
                NO_THREADS.set(false);
            };
            let shared = &rig.remote.shared;
            leave_open().await;
            let hang = shared.hang_closing.write().await;
            let closes = rig.remote.browse(&root, ());
            assert!(timeout(Duration::from_millis(20), closes).await.is_err());
            until("not begun", || shared.count_left_open() == 0).await;
            // Twelve give their slot back. The next ones keep it.
            for (left_open, free) in
                (1..=12)
                    .map(|count| (count, 3))
                    .chain([(13, 2), (14, 1), (15, 0)])
            {
                leave_open().await;
                assert_eq!(
                    (shared.count_left_open(), rig.free_slots()),
                    (left_open, free)
                );
            }
            let refused = rig.remote.prepare(&track, ()).await.err();
            assert_eq!(refused, Some(LibraryError::Busy));
            drop(hang);
            until("still open", || {
                (rig.count_open("1.flac"), rig.free_slots()) == (0, 4)
            })
            .await;
        });
    }

    #[test]
    fn everyone_learns_that_the_player_is_gone() {
        for way in ["panic", "shutdown", "shutdown while busy"] {
            run(|rig| async move {
                let mut changes = rig.remote.changes().unwrap();
                assert!(rig.remote.snapshot().is_ok());
                let busy = (way == "shutdown while busy").then(|| rig.hold());
                let mut ending = None;
                if way == "panic" {
                    rig.order(Command::Panic);
                } else {
                    let player = lock_player(&rig.remote.shared).take();
                    ending = Some(std::thread::spawn(move || drop(player)));
                }
                // There may be other changes first, such as a failure.
                while changes.wait().await.is_ok() {}
                // It stays so, and holds for whoever asks from now on.
                assert_eq!(changes.wait().await, Err(Gone));
                assert_eq!(rig.remote.changes().err(), Some(Gone), "{way}");
                assert_eq!(rig.remote.snapshot().err(), Some(Gone), "{way}");
                let refused = rig.remote.hand_over(RemoteCommand::Stop).err();
                assert_eq!(refused, Some(NotTaken::Gone), "{way}");
                let browsed = rig.remote.browse(&Entry::root(), ()).await.err();
                assert_eq!(browsed, Some(LibraryError::Gone), "{way}");
                drop(busy);
                if let Some(ending) = ending {
                    ending.join().unwrap();
                }
            });
        }
    }
}
