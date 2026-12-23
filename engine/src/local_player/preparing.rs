// SPDX-License-Identifier: Apache-2.0
//! One item of a music server that starts by itself once it is copied.
//!
//! A thread keeps a connection to the source service for as long as the copy is
//! wanted. Forgetting the item closes that connection, which ends the copy.
//!
//! Lock order: this, then the player. Both are held only for steps that never wait.

use super::{
    audio::{Command, Completion, Refusal},
    remote::Entry,
    server::{lock_player, thread_builder, Shared},
    source::service,
};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

/// Later than this after the press, nothing starts by itself any more.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// It starts by itself.
    Copying,
    /// It is still copied, but somebody paused, or it takes too long.
    Held,
    /// Copied, and not started.
    Ready,
    Failed(&'static str),
}

/// What everybody may know of it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) entry: Entry,
    pub(crate) stage: Stage,
    /// Only while it is copied, and if the server says how large it is.
    pub(crate) percent: Option<u8>,
}

struct Item {
    /// Never used twice.
    number: u64,
    view: View,
    pressed: Instant,
    /// Dropping it ends the thread, and with it the copy.
    _end: oneshot::Sender<()>,
}

#[derive(Default)]
struct Slot {
    item: Option<Item>,
    /// How many presses there were.
    last: u64,
    /// The newest press that got its item.
    begun: u64,
    /// How many plays and stops the player took, and how many pauses it was sent.
    choices: u64,
    pauses: u64,
    /// How many presses are still being checked.
    unsettled: usize,
}

/// A press that is being checked: storage or the server is asked first, which takes a
/// while. What others wish meanwhile is later than the press. And nothing older starts by
/// itself until this is dropped, because this may be the last choice.
pub(super) struct Press {
    shared: Arc<Shared>,
    number: u64,
    choices: u64,
    pauses: u64,
}

impl Press {
    pub(super) fn new(shared: &Arc<Shared>) -> Self {
        let mut slot = shared.preparing.lock();
        slot.last += 1;
        slot.unsettled += 1;
        Self {
            shared: Arc::clone(shared),
            number: slot.last,
            choices: slot.choices,
            pauses: slot.pauses,
        }
    }
}

impl Drop for Press {
    fn drop(&mut self) {
        self.shared.preparing.lock().unsettled -= 1;
        self.shared.preparing.settled.notify_all();
    }
}

pub(super) struct Preparing {
    slot: Mutex<Slot>,
    /// Told when a press is settled.
    settled: Condvar,
    changes: watch::Sender<()>,
}

impl Default for Preparing {
    fn default() -> Self {
        Self {
            slot: Mutex::default(),
            settled: Condvar::new(),
            changes: watch::Sender::new(()),
        }
    }
}

impl Preparing {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    pub(super) fn view(&self) -> Option<View> {
        self.lock().item.as_ref().map(|item| item.view.clone())
    }

    /// Whether there was something.
    pub(super) fn forget(&self) -> bool {
        let old = self.lock().item.take();
        if old.is_some() {
            self.changes.send_replace(());
        }
        old.is_some()
    }

    /// Changes the item with this number, if it is still the one.
    fn update(&self, number: u64, change: impl FnOnce(&mut Item)) {
        let mut slot = self.lock();
        let Some(item) = slot.item.as_mut().filter(|item| item.number == number) else {
            return;
        };
        let before = item.view.clone();
        change(item);
        let changed = item.view != before;
        drop(slot);
        if changed {
            self.changes.send_replace(());
        }
    }
}

/// The only way in which a command gets to the player, because the last choice wins: a
/// play or a stop ends the waiting. A pause, even one that is refused, only means that
/// nothing may start by itself.
///
/// Without a refusal in the error, the player has gone.
pub(super) fn hand_over(
    shared: &Shared,
    command: Command,
) -> Result<Completion, (Option<Refusal>, Command)> {
    let ends = matches!(
        command,
        Command::Play(_) | Command::PlayFolder(_) | Command::Stop
    );
    let mut slot = shared.preparing.lock();
    let mut changed = false;
    if matches!(command, Command::Pause) {
        slot.pauses += 1;
        if let Some(item) = &mut slot.item {
            if item.view.stage == Stage::Copying {
                item.view.stage = Stage::Held;
                changed = true;
            }
        }
    }
    let handed = give(shared, command);
    if ends && handed.is_ok() {
        slot.choices += 1;
        changed = slot.item.take().is_some();
    }
    drop(slot);
    if changed {
        shared.preparing.changes.send_replace(());
    }
    handed
}

fn give(shared: &Shared, command: Command) -> Result<Completion, (Option<Refusal>, Command)> {
    match lock_player(shared).as_ref() {
        Some(player) => player
            .hand_over(command)
            .map_err(|refused| (Some(refused.refusal), refused.command)),
        None => Err((None, command)),
    }
}

/// Has it copied and then played, unless somebody chose otherwise since the press. Pressed
/// again, the same item keeps its copy. `false` if the system has no thread to spare.
pub(super) fn begin(shared: &Arc<Shared>, entry: Entry, press: &Press) -> bool {
    let mut slot = shared.preparing.lock();
    if slot.choices != press.choices || slot.begun > press.number {
        return true;
    }
    let stage = if slot.pauses == press.pauses {
        Stage::Copying
    } else {
        Stage::Held
    };
    let same = slot.item.as_mut().filter(|item| {
        item.view.entry == entry && matches!(item.view.stage, Stage::Copying | Stage::Held)
    });
    if let Some(item) = same {
        item.view.stage = stage;
        item.pressed = Instant::now();
    } else {
        let number = press.number;
        let (end, ended) = oneshot::channel();
        let path = entry.path();
        let own = Arc::clone(shared);
        let started = thread_builder("local-player-prepare")
            .spawn(move || follow(&own, number, &path, ended))
            .is_ok();
        if !started {
            return false;
        }
        slot.item = Some(Item {
            number,
            view: View {
                entry,
                stage,
                percent: None,
            },
            pressed: Instant::now(),
            _end: end,
        });
    }
    slot.begun = press.number;
    drop(slot);
    shared.preparing.changes.send_replace(());
    true
}

fn follow(shared: &Arc<Shared>, number: u64, path: &str, ended: oneshot::Receiver<()>) {
    let tell = |percent: Option<u8>| {
        shared.preparing.update(number, |item| {
            if percent.is_some() {
                item.view.percent = percent;
            }
            if item.view.stage == Stage::Copying && item.pressed.elapsed() >= PATIENCE {
                item.view.stage = Stage::Held;
            }
        });
    };
    let Some(copied) = service::follow(path, ended, tell) else {
        return;
    };
    // This can wait for storage, which holds up nobody else here.
    let command = copied.and_then(|copy| {
        let opened = super::remote::open_found(&shared.library, copy)?;
        Ok(super::remote::command_for(opened))
    });
    finish(shared, number, command);
}

/// Can wait for as long as a press is checked, so only for a thread of its own.
fn finish(shared: &Shared, number: u64, command: Result<Command, &'static str>) {
    let slot = shared.preparing.lock();
    let mut slot = shared
        .preparing
        .settled
        .wait_while(slot, |slot| command.is_ok() && slot.unsettled > 0)
        .unwrap_or_else(PoisonError::into_inner);
    let Some(item) = slot.item.as_mut().filter(|item| item.number == number) else {
        return;
    };
    item.view.percent = None;
    // Closed only after unlocking, if the player does not take it.
    let mut unused = None;
    match command {
        Err(name) => item.view.stage = Stage::Failed(name),
        Ok(command) if item.view.stage == Stage::Copying && item.pressed.elapsed() < PATIENCE => {
            match give(shared, command) {
                Ok(_) => slot.item = None,
                Err((_, command)) => {
                    item.view.stage = Stage::Ready;
                    unused = Some(command);
                }
            }
        }
        Ok(command) => {
            item.view.stage = Stage::Ready;
            unused = Some(command);
        }
    }
    drop(slot);
    shared.preparing.changes.send_replace(());
    drop(unused);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{audio::Repeat, Scratch};

    /// As after `begin`, but with nobody who copies anything.
    fn wait_for(shared: &Shared, entry: Entry) -> (u64, oneshot::Receiver<()>) {
        let mut slot = shared.preparing.lock();
        slot.last += 1;
        let number = slot.last;
        let (end, ended) = oneshot::channel();
        slot.item = Some(Item {
            number,
            view: View {
                entry,
                stage: Stage::Copying,
                percent: Some(10),
            },
            pressed: Instant::now(),
            _end: end,
        });
        (number, ended)
    }

    fn stage(shared: &Shared) -> Option<Stage> {
        shared.preparing.view().map(|view| view.stage)
    }

    fn instance(shared: &Shared) -> Option<u64> {
        let player = lock_player(shared);
        player.as_ref().unwrap().status().instance
    }

    fn track(shared: &Shared) -> Command {
        Command::Play(shared.library.track("1.flac").ok().unwrap())
    }

    /// Commands are carried out by another thread.
    fn until(mut ready: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn shared() -> (Scratch, Arc<Shared>) {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("1.flac"), "").unwrap();
        let shared = Shared::idle(&scratch.0);
        (scratch, shared)
    }

    #[test]
    fn it_starts_only_if_nobody_wished_otherwise() {
        let (_scratch, shared) = shared();
        let (number, _) = wait_for(&shared, Entry::root());
        finish(&shared, number, Ok(track(&shared)));
        assert_eq!(stage(&shared), None);
        until(|| instance(&shared) == Some(1));

        // Nothing plays, so the pause itself is refused. It counts all the same.
        assert!(hand_over(&shared, Command::Stop).is_ok());
        until(|| instance(&shared).is_none());
        let (number, _) = wait_for(&shared, Entry::root());
        assert!(hand_over(&shared, Command::Pause).is_ok());
        assert_eq!(stage(&shared), Some(Stage::Held));
        assert!(hand_over(&shared, Command::Resume).is_ok());
        finish(&shared, number, Ok(track(&shared)));
        assert_eq!(stage(&shared), Some(Stage::Ready));

        // After too long a time.
        let (number, _) = wait_for(&shared, Entry::root());
        if let Some(item) = &mut shared.preparing.lock().item {
            item.pressed = Instant::now().checked_sub(PATIENCE).unwrap();
        }
        finish(&shared, number, Ok(track(&shared)));
        assert_eq!(stage(&shared), Some(Stage::Ready));

        let (number, _) = wait_for(&shared, Entry::root());
        finish(&shared, number, Err("source_unavailable"));
        assert_eq!(stage(&shared), Some(Stage::Failed("source_unavailable")));
        assert_eq!(shared.preparing.view().unwrap().percent, None);
        assert_eq!(instance(&shared), None);
    }

    #[test]
    fn a_later_choice_ends_the_waiting_and_the_copy() {
        let (_scratch, shared) = shared();
        for command in [Command::Stop, track(&shared)] {
            let (number, mut ended) = wait_for(&shared, Entry::root());
            // The player takes only a few at a time.
            let others: [fn() -> Command; 6] = [
                || Command::Next,
                || Command::Previous,
                || Command::Resume,
                || Command::Volume(40.try_into().unwrap()),
                || Command::Repeat(Repeat::All),
                || Command::Shuffle(true),
            ];
            for other in others {
                until(|| hand_over(&shared, other()).is_ok());
            }
            assert_eq!(stage(&shared), Some(Stage::Copying));
            assert!(ended
                .try_recv()
                .is_err_and(|error| { error == oneshot::error::TryRecvError::Empty }));
            let mut command = Some(command);
            until(|| {
                let Err((_, back)) = hand_over(&shared, command.take().unwrap()) else {
                    return true;
                };
                command = Some(back);
                false
            });
            assert_eq!(stage(&shared), None);
            assert!(ended
                .try_recv()
                .is_err_and(|error| { error == oneshot::error::TryRecvError::Closed }));
            // What was copied too late starts nothing, and says nothing.
            finish(&shared, number, Err("source_unavailable"));
            assert_eq!(stage(&shared), None);
        }
    }

    /// Nothing answers here, so a copy that is begun may fail at any time. What counts is
    /// whether there is one, and that it plays nothing.
    #[test]
    fn a_wish_counts_from_the_press_and_not_from_the_answer() {
        let (_scratch, shared) = shared();
        let other = |name: &str| shared.library.track(name).ok().unwrap();
        let begun = |press: &Press| {
            assert!(begin(&shared, Entry::root(), press));
            let slot = shared.preparing.lock();
            slot.item.as_ref().map(|item| item.number)
        };

        for command in [Command::Stop, Command::Play(other("1.flac"))] {
            let press = Press::new(&shared);
            assert!(hand_over(&shared, command).is_ok());
            assert_eq!(begun(&press), None);
        }

        // An item that is there already shows the stage without any race.
        for (pause, wanted) in [(true, Stage::Held), (false, Stage::Copying)] {
            let (number, _ended) = wait_for(&shared, Entry::root());
            let press = Press::new(&shared);
            if pause {
                until(|| hand_over(&shared, Command::Pause).is_ok());
            }
            assert_eq!(begun(&press), Some(number));
            assert_eq!(stage(&shared), Some(wanted));
        }
        assert!(shared.preparing.forget());

        // The answer to the first press comes last.
        let (first, second) = (Press::new(&shared), Press::new(&shared));
        assert_eq!(begun(&second), Some(second.number));
        assert_eq!(begun(&first), Some(second.number));
    }

    #[test]
    fn a_copy_that_is_ready_waits_for_a_newer_press() {
        let (_scratch, shared) = shared();
        for overtaken in [true, false] {
            let (number, _ended) = wait_for(&shared, Entry::root());
            let press = Press::new(&shared);
            let ready = std::thread::spawn({
                let (shared, command) = (Arc::clone(&shared), track(&shared));
                move || finish(&shared, number, Ok(command))
            });
            // Long enough for a wrong start, which would clear the stage.
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(stage(&shared), Some(Stage::Copying));
            if overtaken {
                assert!(hand_over(&shared, Command::Stop).is_ok());
            }
            drop(press);
            ready.join().unwrap();
            assert_eq!(stage(&shared), None);
            if overtaken {
                // Nothing was handed over, so nothing can still come.
                assert_eq!(instance(&shared), None);
            } else {
                until(|| instance(&shared).is_some());
            }
        }
    }

    #[test]
    fn everybody_who_waits_is_told_of_a_change() {
        let (_scratch, shared) = shared();
        let mut changes = shared.preparing.changes();
        let (number, _) = wait_for(&shared, Entry::root());
        shared
            .preparing
            .update(number, |item| item.view.percent = Some(10));
        assert!(!changes.has_changed().unwrap());
        shared
            .preparing
            .update(number, |item| item.view.percent = Some(11));
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        // Not the one that everybody sees.
        shared
            .preparing
            .update(number + 1, |item| item.view.percent = Some(12));
        assert!(!changes.has_changed().unwrap());
        assert!(shared.preparing.forget());
        assert!(changes.has_changed().unwrap());
        assert!(!shared.preparing.forget());
    }
}
