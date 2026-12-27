//! The real player behind the traits of the socket.
//!
//! `browse` and `prepare` begin when their future is first polled. If nothing is
//! read, or the future is dropped before that, the `Call` is dropped right there.
//! So never poll or drop those futures with the authority locked.

use super::{
    flight::{
        self, Answer, Browsing, Call, Control, Handover, Listing, Outcome, Player, Preparing,
        Refusal,
    },
    watch::{self, Changes},
    Entry, Linked,
};
use crate::lan_service::ws::LocalPlayer;
use crate::local_player::preparing::{Stage, View, OTHER_VERSION};
use crate::local_player::remote::{
    self, FolderList, Handed, LibraryError, RemoteChanges, RemotePlayer, RemoteState,
};
use std::sync::Arc;
use tokio::{runtime::Handle, sync::oneshot};

#[cfg(test)]
mod tests;

/// The player with the runtime of its own process side. Tasks that wait for an
/// answer run there, because the runtime of the local service can end before.
struct Connected {
    player: RemotePlayer,
    runtime: Handle,
}

/// What connects the local service to the player. It remembers the commands that the
/// player has not answered, so it must outlive the service: make one with the player,
/// and lend it to every service that is started in this process. With a second one, a
/// controller's next command could be taken too early.
///
/// The service cannot make one, since it never sees a `RemotePlayer`. This is not
/// `Clone`, so that its owner does not take a copy for a new one either.
pub struct PlayerLink(Linked);

impl PlayerLink {
    /// `runtime` must run for as long as the player.
    pub(crate) fn new(player: RemotePlayer, runtime: Handle) -> Self {
        Self(Linked::new(Connected { player, runtime }))
    }

    pub(in crate::lan_service) fn lend(&self) -> LocalPlayer {
        LocalPlayer::On(Some(self.0.clone()))
    }

    #[cfg(test)]
    pub(in crate::lan_service) fn linked(&self) -> &Linked {
        &self.0
    }
}

impl Player for Connected {
    fn root(&self) -> Entry {
        Entry::Player(remote::Entry::root())
    }

    fn browse(&self, folder: &Entry, call: Call) -> Browsing {
        let (player, folder) = (self.player.clone(), own(folder));
        Box::pin(async move {
            match player.browse(&folder, call).await {
                Ok(list) => Ok(Box::new(list) as Box<dyn Listing>),
                Err(error) => Err(browse_code(error)),
            }
        })
    }

    fn prepare(&self, entry: &Entry, call: Call, waits: bool) -> Preparing {
        let (player, entry) = (self.player.clone(), own(entry));
        let runtime = self.runtime.clone();
        Box::pin(async move {
            match player.prepare_or_wait(&entry, call, waits).await {
                Ok(prepared) => Ok(Box::new(Prepared {
                    player,
                    runtime,
                    prepared,
                }) as Box<dyn flight::Prepared>),
                Err(error) => Err(play_refusal(error)),
            }
        })
    }

    fn hand_over(&self, command: Control, call: Call) -> Handover {
        let command = match command {
            Control::Pause => remote::RemoteCommand::Pause,
            Control::Resume => remote::RemoteCommand::Resume,
            Control::Next => remote::RemoteCommand::Next,
            Control::Previous => remote::RemoteCommand::Previous,
            Control::Stop => remote::RemoteCommand::Stop,
            Control::Volume(percent) => remote::RemoteCommand::Volume(percent),
            Control::Repeat(repeat) => remote::RemoteCommand::Repeat(match repeat {
                flight::Repeat::Off => remote::Repeat::Off,
                flight::Repeat::All => remote::Repeat::All,
                flight::Repeat::One => remote::Repeat::One,
            }),
            Control::Shuffle(on) => remote::RemoteCommand::Shuffle(on),
            Control::CancelPreparing => {
                return given(&self.runtime, Ok(self.player.stop_waiting()), call);
            }
            Control::Seek {
                position_ms,
                instance,
            } => remote::RemoteCommand::Seek {
                position_ms,
                instance,
            },
        };
        given(&self.runtime, self.player.hand_over(command), call)
    }

    fn snapshot(&self) -> Option<watch::Snapshot> {
        self.player.snapshot().ok().map(shown)
    }

    fn changes(&self) -> Option<Box<dyn Changes>> {
        let changes = self.player.changes().ok()?;
        Some(Box::new(changes))
    }
}

impl Changes for RemoteChanges {
    fn wait(&mut self) -> flight::Work<'_, bool> {
        Box::pin(async move { RemoteChanges::wait(self).await.is_ok() })
    }
}

/// Two of these have equal events exactly if `is_same_event` says so.
fn shown(snapshot: remote::Snapshot) -> watch::Snapshot {
    let remote::Snapshot {
        sampled_at,
        state,
        track,
        queue,
        skipped,
        error,
        volume,
        modes,
        tags,
        jumps,
        preparing,
    } = snapshot;
    watch::Snapshot {
        sampled_at,
        position_ms: track.as_ref().map_or(0, |track| track.position_ms),
        event: watch::Event {
            state: match state {
                RemoteState::Stopped => "stopped",
                RemoteState::Playing => "playing",
                RemoteState::Paused => "paused",
                RemoteState::Failed => "failed",
            },
            track: track.map(|track| watch::Track {
                instance: track.instance,
                title: track.title,
                duration_ms: track.duration_ms,
            }),
            queue: queue.map(|queue| watch::Queue {
                position: queue.position,
                length: queue.length,
                truncated: queue.truncated,
            }),
            skipped: skipped.map(|skipped| watch::Skipped {
                count: skipped.count,
                last_title: skipped.last_title,
                last_error: playback_error(skipped.last_error),
            }),
            error: error.map(playback_error),
            volume: Some(volume),
            modes: Some(watch::Modes {
                repeat: modes.repeat,
                shuffle: modes.shuffle,
                applies: modes.applies,
            }),
            tags: tags.map(|tags| watch::Tags {
                title: tags.title,
                artist: tags.artist,
                album: tags.album,
            }),
            jumps,
            preparing: preparing.map(
                |View {
                     entry,
                     stage,
                     percent,
                 }| {
                    let (state, error) = match stage {
                        Stage::Copying => ("copying", None),
                        Stage::Held => ("held", None),
                        Stage::Ready => ("ready", None),
                        Stage::Failed(name) => ("failed", Some(preparing_error(name))),
                    };
                    watch::Preparing {
                        entry: Arc::new(Entry::Player(entry)),
                        state,
                        percent,
                        error,
                    }
                },
            ),
        },
    }
}

/// The list of the contract. Any other name is a fault here.
fn preparing_error(name: &'static str) -> &'static str {
    match name {
        "source_unavailable" | "source_no_space" | "not_found" | "unsupported_type"
        | "nothing_playable" => name,
        // The devices of this player do not know that one, and could refuse all of it.
        OTHER_VERSION => "source_unavailable",
        _ => "library_io",
    }
}

/// Only names that the contract allows in a snapshot. Any other is a fault here.
fn playback_error(name: &'static str) -> &'static str {
    match name {
        "decoder_failed"
        | "decoder_unavailable"
        | "output_failed"
        | "output_unavailable"
        | "library_io"
        | "not_found"
        | "path_refused"
        | "permission_denied"
        | "not_a_regular_file"
        | "unsupported_type"
        | "unsupported_kernel" => name,
        // For a device it is the same: this player cannot use its sound program.
        "output_limits" => "output_unavailable",
        _ => "internal",
    }
}

fn own(entry: &Entry) -> remote::Entry {
    match entry {
        Entry::Player(entry) => entry.clone(),
        #[cfg(test)]
        Entry::Test(_) => panic!("a real player gets only its own entries"),
    }
}

impl Listing for FolderList {
    fn folder(&self) -> Entry {
        Entry::Player(FolderList::folder(self).clone())
    }

    fn len(&self) -> usize {
        FolderList::len(self)
    }

    fn page(&self, first: usize, count: usize) -> Vec<Entry> {
        let page = FolderList::page(self, first, count);
        page.map(Entry::Player).collect()
    }

    fn truncated(&self) -> bool {
        FolderList::truncated(self)
    }

    fn held_bytes(&self) -> usize {
        FolderList::held_bytes(self)
    }
}

struct Prepared {
    player: RemotePlayer,
    runtime: Handle,
    prepared: remote::Prepared<Call>,
}

impl flight::Prepared for Prepared {
    /// If the player refuses, it closes the file on a thread of its own.
    fn play(self: Box<Self>, call: Call) -> (Handover, Option<Call>) {
        let (result, kept) = self.player.play(self.prepared);
        (given(&self.runtime, result, call), Some(kept))
    }
}

/// The connection may stop waiting long before the player answers. The `Call`
/// must stay until then, or the next command could overtake this one. So a task
/// of its own has it, and keeps nothing else of the service alive. It runs on the
/// player's runtime, so it also outlives the service.
///
/// The authority is locked. Starting a task does not wait. If the runtime has
/// ended, so has the player: the task is dropped at once, and with it the `Call`,
/// which may be done under this lock.
fn given(runtime: &Handle, result: Result<Handed, remote::NotTaken>, call: Call) -> Handover {
    let mut handed = match result {
        Ok(handed) => handed,
        Err(remote::NotTaken::Full) => return Err((flight::NotTaken::Full, call)),
        Err(remote::NotTaken::Gone) => return Err((flight::NotTaken::Gone, call)),
    };
    let (tell, told) = oneshot::channel();
    runtime.spawn(async move {
        let result = outcome(handed.finished().await);
        // First, because the client may send its next command after the reply.
        drop(call);
        let _ = tell.send(result);
    });
    let answer: Answer = Box::pin(async { told.await.unwrap_or(Outcome::Unknown) });
    Ok(answer)
}

fn outcome(outcome: remote::Outcome) -> Outcome {
    match outcome {
        remote::Outcome::Done => Outcome::Accepted,
        remote::Outcome::NotActive => Outcome::Rejected("not_active"),
        remote::Outcome::InvalidPosition => Outcome::Rejected("invalid_position"),
        remote::Outcome::TrackChanged => Outcome::Rejected("stale_track"),
        remote::Outcome::Unknown => Outcome::Unknown,
    }
}

/// Nothing says that a file exists but cannot be read: that is about the engine,
/// not about the permission of the client.
fn browse_code(error: LibraryError) -> &'static str {
    match error {
        LibraryError::Busy => "rate_limited",
        LibraryError::NotFound
        | LibraryError::PermissionDenied
        | LibraryError::NotARegularFile
        | LibraryError::UnsupportedType => "not_found",
        LibraryError::UnsupportedKernel
        | LibraryError::Io
        | LibraryError::Gone
        // Never for a browse.
        | LibraryError::NothingPlayable => "unavailable",
    }
}

fn play_refusal(error: LibraryError) -> Refusal {
    Refusal::Rejected(match error {
        LibraryError::Gone => return Refusal::Error("unavailable"),
        LibraryError::Busy => "library_busy",
        LibraryError::NotFound => "not_found",
        LibraryError::PermissionDenied => "permission_denied",
        LibraryError::NothingPlayable => "nothing_playable",
        LibraryError::NotARegularFile => "not_a_regular_file",
        LibraryError::UnsupportedType => "unsupported_type",
        LibraryError::UnsupportedKernel => "unsupported_kernel",
        LibraryError::Io => "library_io",
    })
}
