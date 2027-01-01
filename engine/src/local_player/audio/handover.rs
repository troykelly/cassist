// SPDX-License-Identifier: Apache-2.0
//! Hands commands to the owner thread and reports when they are finished.
//!
//! Handing over never waits: a command gets a place at once, or is refused and
//! never runs. Places are taken in order. A stop is never refused, but one that
//! would directly follow another waiting stop shares its place. So two waiting
//! stops always have another command between them, and with at most
//! [`MAX_WAITING`] of those, there are never more than nine places in all.

use super::{Error, Folder, Percent, Repeat, Track, VolumeFrom};
use nix::sys::eventfd::EventFd;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::sync::watch;

/// Commands other than a stop that can wait.
const MAX_WAITING: usize = 4;

pub(in crate::local_player) enum Command {
    /// Later tool, file or device trouble is in the status.
    Play(Track),
    /// The tracks of a folder, to be opened one at a time.
    PlayFolder(Folder),
    /// After the last track, or after a single one, this ends playback.
    Next,
    /// Restarts a track that is more than three seconds in, or is the first.
    Previous,
    Pause,
    Resume,
    Stop,
    Seek {
        position_ms: u64,
        /// Refuse with `TrackChanged` unless this is still the current playback.
        instance: Option<u64>,
    },
    /// Somebody sets it. Also with nothing playing. Lasts until the player ends.
    Volume(Percent),
    /// The same.
    Repeat(Repeat),
    /// The same.
    Shuffle(bool),
    /// The volume to start with, before anything plays.
    StartVolume(Percent, VolumeFrom),
    /// Fade the playback accepted with this command to silence. `instance` is
    /// that playback. A later one is left alone.
    Sleep {
        after_ms: u64,
        instance: u64,
    },
    /// `instance` is the playback the timer was accepted for.
    CancelSleep {
        timer: u64,
        instance: u64,
    },
    /// Keeps the owner busy until `release` has a message or no sender.
    #[cfg(test)]
    Hold {
        running: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    },
    #[cfg(test)]
    Panic,
}

/// Why a command was not taken. Either way it has no effect, now or later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::local_player) enum Refusal {
    Full,
    /// The player is shutting down, or its thread has ended.
    Unavailable,
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Full => Self::Busy,
            Refusal::Unavailable => Self::Unavailable,
        }
    }
}

/// Gives the command back, because closing its file may never return. Drop it
/// where that does no harm, and never under a lock.
pub(in crate::local_player) struct Refused {
    pub(in crate::local_player) refusal: Refusal,
    pub(in crate::local_player) command: Command,
}

/// `None` until the command has been carried out. `Ok(Some(id))` is only the
/// generation from `sleep`. Every other command answers `Ok(None)`.
type Answer = Option<Result<Option<u64>, Error>>;

/// Tells one caller when its command is finished. Dropping this frees it and
/// does not cancel the command.
#[derive(Clone)]
pub(in crate::local_player) struct Completion(watch::Receiver<Answer>);

impl Completion {
    /// Whether nothing more will come of the command: it was carried out, or never will be.
    pub(in crate::local_player) fn is_settled(&self) -> bool {
        self.0.borrow().is_some() || self.0.has_changed().is_err()
    }

    /// Waits for as long as it takes. The status already shows the result then.
    /// `None` means that the owner thread ended first, so the outcome is
    /// unknown. A wait can be cancelled and begun again without loss.
    pub(in crate::local_player) async fn finished(&mut self) -> Answer {
        let answer = self.0.wait_for(Option::is_some).await.ok()?;
        *answer
    }
}

pub(super) struct Place {
    pub(super) command: Command,
    /// One for all callers that share the place. Answering never waits.
    pub(super) answer: watch::Sender<Answer>,
}

impl Place {
    fn is_stop(&self) -> bool {
        matches!(self.command, Command::Stop)
    }
}

pub(super) enum Taken {
    Next(Place),
    Nothing,
    Closed,
    /// Someone panicked while holding the lock.
    Broken,
}

struct Waiting {
    open: bool,
    places: VecDeque<Place>,
}

/// The lock is held only to add, take or remove places, never while a command
/// runs, is dropped or is answered.
pub(super) struct Handover {
    waiting: Mutex<Waiting>,
    wake: Arc<EventFd>,
}

impl Handover {
    pub(super) fn new(wake: Arc<EventFd>) -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                open: true,
                places: VecDeque::new(),
            }),
            wake,
        }
    }

    pub(super) fn hand_over(&self, command: Command) -> Result<Completion, Refused> {
        let added = self.add(command);
        // Also when refused: the owner then notices a broken lock.
        self.wake();
        added
    }

    fn add(&self, command: Command) -> Result<Completion, Refused> {
        let refused = |refusal, command| Err(Refused { refusal, command });
        let Ok(mut waiting) = self.waiting.lock() else {
            return refused(Refusal::Unavailable, command);
        };
        if !waiting.open {
            return refused(Refusal::Unavailable, command);
        }
        let others = waiting.places.iter().filter(|place| !place.is_stop());
        let full = others.count() >= MAX_WAITING;
        if matches!(command, Command::Stop) {
            if let Some(last) = waiting.places.back().filter(|place| place.is_stop()) {
                return Ok(Completion(last.answer.subscribe()));
            }
        } else if full {
            return refused(Refusal::Full, command);
        }
        let (answer, completion) = watch::channel(None);
        waiting.places.push_back(Place { command, answer });
        Ok(Completion(completion))
    }

    pub(super) fn take(&self) -> Taken {
        let Ok(mut waiting) = self.waiting.lock() else {
            return Taken::Broken;
        };
        if !waiting.open {
            return Taken::Closed;
        }
        waiting
            .places
            .pop_front()
            .map_or(Taken::Nothing, Taken::Next)
    }

    /// Refuses every later command. Those still waiting never run, and their
    /// callers learn that at once. They are returned, because closing a file
    /// may never return: drop them where that does no harm.
    pub(super) fn close(&self) -> Vec<Command> {
        let places = {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.open = false;
            std::mem::take(&mut waiting.places)
        };
        self.wake();
        // This drops every answer.
        places.into_iter().map(|place| place.command).collect()
    }

    fn wake(&self) {
        // A full counter is already readable.
        let _ = self.wake.write(1);
    }

    /// What a panic under the lock would leave behind.
    #[cfg(test)]
    pub(super) fn poison(&self) {
        std::thread::scope(|scope| {
            let panicked = scope.spawn(|| {
                let _waiting = self.waiting.lock().unwrap();
                panic!("poisons the lock on purpose");
            });
            assert!(panicked.join().is_err());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::eventfd::EfdFlags;
    use std::time::Duration;

    fn handover() -> Handover {
        let wake = EventFd::from_flags(EfdFlags::EFD_CLOEXEC | EfdFlags::EFD_NONBLOCK);
        Handover::new(Arc::new(wake.unwrap()))
    }

    fn seek(position_ms: u64) -> Command {
        Command::Seek {
            position_ms,
            instance: None,
        }
    }

    fn accept(handover: &Handover, command: Command) -> Completion {
        let handed = handover.hand_over(command);
        handed.map_err(|refused| refused.refusal).unwrap()
    }

    #[track_caller]
    fn refuse(handover: &Handover, position_ms: u64, refusal: Refusal) {
        let refused = handover.hand_over(seek(position_ms)).err().unwrap();
        assert_eq!(refused.refusal, refusal);
        // The very same command comes back.
        assert!(
            matches!(refused.command, Command::Seek { position_ms: at, .. } if at == position_ms)
        );
    }

    /// Looks once: `None` if there is no answer yet.
    fn look(completion: &mut Completion) -> Option<Answer> {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async { tokio::time::timeout(Duration::ZERO, completion.finished()).await })
            .ok()
    }

    /// Runs whatever waits: positions as they are, and a stop as zero.
    fn run(handover: &Handover) -> Vec<u64> {
        let mut ran = Vec::new();
        while let Taken::Next(place) = handover.take() {
            ran.push(match place.command {
                Command::Seek { position_ms, .. } => position_ms,
                Command::Stop => 0,
                _ => unreachable!(),
            });
            place.answer.send_replace(Some(Ok(None)));
        }
        ran
    }

    #[test]
    fn a_stop_is_accepted_when_the_rest_is_full() {
        let handover = handover();
        for position in 1..=4 {
            accept(&handover, seek(position));
        }
        refuse(&handover, 5, Refusal::Full);
        accept(&handover, Command::Stop);
        refuse(&handover, 6, Refusal::Full);
        // Dropping the completions above cancelled nothing.
        assert_eq!(run(&handover), [1, 2, 3, 4, 0]);
        accept(&handover, seek(7));
        assert_eq!(run(&handover), [7]);
    }

    #[test]
    fn at_most_nine_commands_wait() {
        let handover = handover();
        for position in 1..=4 {
            accept(&handover, Command::Stop);
            accept(&handover, seek(position));
        }
        for _ in 0..100 {
            accept(&handover, Command::Stop);
            refuse(&handover, 5, Refusal::Full);
        }
        assert_eq!(run(&handover), [0, 1, 0, 2, 0, 3, 0, 4, 0]);
    }

    #[test]
    fn stops_in_a_row_run_once_and_answer_everyone() {
        let handover = handover();
        let mut stops: Vec<_> = (0..3).map(|_| accept(&handover, Command::Stop)).collect();
        accept(&handover, seek(1));
        let mut later = accept(&handover, Command::Stop);
        let Taken::Next(first) = handover.take() else {
            panic!("nothing waits");
        };
        // It is running, so this one is only for the stop behind the seek.
        let mut shared = accept(&handover, Command::Stop);
        for stop in &mut stops {
            assert_eq!(look(stop), None);
        }
        first.answer.send_replace(Some(Err(Error::Internal)));
        drop(first);
        for stop in &mut stops {
            assert_eq!(look(stop), Some(Some(Err(Error::Internal))));
            // The answer stays.
            assert_eq!(look(stop), Some(Some(Err(Error::Internal))));
        }
        assert_eq!((look(&mut later), look(&mut shared)), (None, None));
        assert_eq!(run(&handover), [1, 0]);
        let done = Some(Some(Ok(None)));
        assert_eq!((look(&mut later), look(&mut shared)), (done, done));

        // A running stop is not shared.
        accept(&handover, Command::Stop);
        let running = handover.take();
        accept(&handover, Command::Stop);
        assert!(matches!(running, Taken::Next(_)));
        assert_eq!(run(&handover), [0]);
    }

    #[test]
    fn closing_and_breaking_end_every_wait() {
        for broken in [false, true] {
            let handover = handover();
            let mut waiting = [
                accept(&handover, seek(1)),
                accept(&handover, Command::Stop),
                accept(&handover, Command::Stop),
            ];
            if broken {
                handover.poison();
                refuse(&handover, 2, Refusal::Unavailable);
                assert!(matches!(handover.take(), Taken::Broken));
            }
            assert_eq!(look(&mut waiting[0]), None);
            assert_eq!(handover.close().len(), 2);
            for completion in &mut waiting {
                assert_eq!(look(completion), Some(None));
            }
            refuse(&handover, 3, Refusal::Unavailable);
            assert!(!matches!(handover.take(), Taken::Next(_)));
        }
    }
}
