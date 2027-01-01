// SPDX-License-Identifier: Apache-2.0
//! What the owner thread shows to everyone else, and the signal that it changed.

use super::{Error, Modes, Percent, QueueStatus, Repeat, State, Status, Tags, VolumeFrom};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tokio::sync::watch;

/// Everything whose change is worth a wake-up.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct View {
    pub(super) state: State,
    pub(super) track: Option<String>,
    /// Present exactly when `track` is.
    pub(super) instance: Option<u64>,
    pub(super) duration_ms: Option<u64>,
    pub(super) tags: Tags,
    /// Seeks accepted since the server started.
    pub(super) seeks: u64,
    /// Kept from one playback to the next.
    pub(super) volume: Percent,
    /// The same.
    pub(super) volume_from: VolumeFrom,
    /// The same.
    pub(super) modes: Modes,
    /// See [`Status`]. Together with `seeks`, all that breaks an extrapolation.
    pub(super) clock_breaks: u64,
    pub(super) error: Option<Error>,
    pub(super) queue: Option<QueueStatus>,
    pub(super) skipped: usize,
    pub(super) last_skipped: Option<(String, Error)>,
}

impl View {
    pub(super) const STOPPED: Self = Self {
        state: State::Stopped,
        track: None,
        instance: None,
        duration_ms: None,
        tags: Tags::NONE,
        seeks: 0,
        volume: Percent::FULL,
        volume_from: VolumeFrom::Nobody,
        modes: Modes {
            repeat: Repeat::Off,
            shuffle: false,
        },
        clock_breaks: 0,
        error: None,
        queue: None,
        skipped: 0,
        last_skipped: None,
    };
}

pub(super) struct Shown {
    pub(super) view: View,
    /// Changes with every block, so it wakes nobody by itself. A seek or
    /// a break counts in the view as well.
    pub(super) frame: u64,
    /// Timer generation for `view.instance`. Not part of status: it wakes nobody.
    pub(super) sleep: Option<u64>,
}

pub(super) struct Board {
    shown: Mutex<Shown>,
    /// Notified of every change. The value says whether the player has ended.
    changes: watch::Sender<bool>,
}

impl Board {
    pub(super) fn new() -> Self {
        Self {
            shown: Mutex::new(Shown {
                view: View::STOPPED,
                frame: 0,
                sleep: None,
            }),
            changes: watch::Sender::new(false),
        }
    }

    /// For reading, and for changes of the position alone.
    pub(super) fn lock(&self) -> MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes subscribers if the view is different afterwards. They are looked
    /// for under the lock: whoever subscribes too late to be seen here can only
    /// read the status after this change.
    pub(super) fn update(&self, change: impl FnOnce(&mut Shown)) {
        let mut shown = self.lock();
        let before = (self.changes.receiver_count() > 0).then(|| shown.view.clone());
        change(&mut shown);
        let changed = before.is_some_and(|before| before != shown.view);
        drop(shown);
        if changed {
            // Never waits for a subscriber.
            self.changes.send_modify(|_| ());
        }
    }

    /// Call once no command is taken any more. Ends every wait, now and later.
    pub(super) fn end(&self) {
        self.changes.send_replace(true);
    }

    pub(super) fn has_ended(&self) -> bool {
        *self.changes.borrow()
    }

    /// Ignored if another playback began while the length was being read.
    pub(super) fn set_duration(&self, instance: u64, duration_ms: u64) {
        self.update(|shown| {
            if shown.view.instance == Some(instance) {
                shown.view.duration_ms = Some(duration_ms);
            }
        });
    }

    /// The same.
    pub(super) fn set_tags(&self, instance: u64, tags: Tags) {
        self.update(|shown| {
            if shown.view.instance == Some(instance) {
                shown.view.tags = tags;
            }
        });
    }

    /// Only while this playback is still the one being shown.
    pub(super) fn set_sleep(&self, instance: u64, timer: u64) {
        let mut shown = self.lock();
        if shown.view.instance == Some(instance) {
            shown.sleep = Some(timer);
        }
    }

    pub(super) fn clear_sleep(&self) {
        self.lock().sleep = None;
    }

    pub(in crate::local_player) fn sleep_timer(&self, instance: u64) -> Option<u64> {
        let shown = self.lock();
        (shown.view.instance == Some(instance))
            .then_some(shown.sleep)
            .flatten()
    }

    pub(super) fn status(&self, frames_per_ms: u64) -> Status {
        let shown = self.lock();
        let view = shown.view.clone();
        Status {
            state: view.state,
            track: view.track,
            instance: view.instance,
            duration_ms: view.duration_ms,
            tags: view.tags,
            seeks: view.seeks,
            volume: view.volume,
            volume_from: view.volume_from,
            modes: view.modes,
            clock_breaks: view.clock_breaks,
            rendered_position_ms: shown.frame / frames_per_ms,
            error: view.error.map(|error| error.category()),
            queue: view.queue,
            skipped: view.skipped,
            last_skipped: view
                .last_skipped
                .map(|(track, error)| (track, error.category())),
        }
    }

    pub(super) fn subscribe(&self) -> Changes {
        Changes(self.changes.subscribe())
    }
}

/// Tells one subscriber that the status changed. The position does not count
/// while it moves on in real time, but a seek does, and so does a difference of
/// more than a second, once content is rendered again.
///
/// Subscribe, then read the status, wait, read it again, and so on. A change at
/// any point after a read ends the next wait at once. Several changes may end
/// only one wait. Only waiting is offered, because a borrowed value could hold
/// up the owner thread.
pub(in crate::local_player) struct Changes(watch::Receiver<bool>);

impl Changes {
    /// Returns `false` once the player is gone. May be cancelled freely.
    pub(in crate::local_player) async fn wait(&mut self) -> bool {
        // Looked at first, for whoever subscribed or waited after the end.
        if *self.0.borrow() {
            return false;
        }
        self.0.changed().await.is_ok() && !*self.0.borrow()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::Future, sync::Arc, time::Duration};
    use tokio::time::timeout;

    fn run(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async { timeout(Duration::from_secs(30), test).await.unwrap() });
    }

    /// Looks once, without waiting.
    async fn pending(changes: &mut Changes) -> bool {
        timeout(Duration::ZERO, changes.wait()).await.is_err()
    }

    #[test]
    fn a_change_between_reading_and_waiting_is_not_lost() {
        run(async {
            let board = Board::new();
            board.update(|shown| shown.view.skipped = 1);
            let mut changes = board.subscribe();
            assert_eq!(board.status(48).skipped, 1);
            assert!(pending(&mut changes).await);
            // A burst, all of it before the wait.
            for skipped in 2..100 {
                board.update(|shown| shown.view.skipped = skipped);
            }
            assert!(changes.wait().await);
            assert_eq!(board.status(48).skipped, 99);
            assert!(pending(&mut changes).await);

            // Neither the position nor the same view again is a change.
            board.lock().frame = 480;
            board.update(|shown| shown.frame = 960);
            board.update(|shown| shown.view.skipped = 99);
            assert!(pending(&mut changes).await);
            assert_eq!(board.status(48).rendered_position_ms, 20);
            drop(board);
            assert!(!changes.wait().await);
        });
    }

    /// Ends only if no wake-up is lost, wherever the changes fall.
    #[test]
    fn a_watcher_always_reaches_the_last_change() {
        const LAST: usize = 20_000;
        run(async {
            let board = Arc::new(Board::new());
            let mut changes = board.subscribe();
            let writer = std::thread::spawn({
                let board = Arc::clone(&board);
                move || {
                    for skipped in 1..=LAST {
                        board.update(|shown| shown.view.skipped = skipped);
                    }
                }
            });
            while board.status(48).skipped < LAST {
                assert!(changes.wait().await);
            }
            writer.join().unwrap();
        });
    }

    #[test]
    fn the_end_ends_every_wait() {
        run(async {
            let board = Board::new();
            let mut early = board.subscribe();
            assert!(pending(&mut early).await);
            assert!(!board.has_ended());
            board.end();
            // A later change does not take it back.
            board.update(|shown| shown.view.skipped = 1);
            let mut late = board.subscribe();
            for changes in [&mut early, &mut late] {
                assert!(!changes.wait().await);
                assert!(!changes.wait().await);
            }
            assert!(board.has_ended());
        });
    }

    #[test]
    fn what_was_read_late_is_not_given_to_another_playback() {
        let board = Board::new();
        board.update(|shown| shown.view.instance = Some(2));
        let tags = |title: &str| Tags {
            title: Some(title.into()),
            ..Tags::NONE
        };
        board.set_duration(1, 1_000);
        board.set_tags(1, tags("earlier"));
        assert_eq!(board.status(48).duration_ms, None);
        assert_eq!(board.status(48).tags, Tags::NONE);
        board.set_duration(2, 2_000);
        board.set_tags(2, tags("now"));
        assert_eq!(board.status(48).duration_ms, Some(2_000));
        assert_eq!(board.status(48).tags, tags("now"));
    }
}
