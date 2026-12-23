// SPDX-License-Identifier: Apache-2.0
//! Where a sound card is, from what the kernel says about it in `/proc/asound`.

use crate::shared_time::SAMPLE_RATE;

/// One look at the `status` file of a running card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Status {
    /// When it began to play, as text. Another value means that it began again.
    pub(super) began: [u8; 32],
    /// Frames that `aplay` has given to it since then.
    pub(super) given: u64,
    /// Of these, the frames heard, as far as the driver knows.
    pub(super) played: u64,
}

/// Takes two readings, one straight after the other. `None` if the card does not
/// play, the text is not understood, or `aplay` wrote to the card in between.
///
/// The kernel notes `delay` first and `appl_ptr` a little later. If `aplay` writes
/// just then, they do not belong together, and the card seems a whole period
/// further. `appl_ptr` only grows. So if both readings show the same, it was that
/// also when the second `delay` was noted.
pub(super) fn read_status(first: &str, second: &str) -> Option<Status> {
    let (first, second) = (read_once(first)?, read_once(second)?);
    ((first.began, first.given) == (second.began, second.given)).then_some(second)
}

fn read_once(text: &str) -> Option<Status> {
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == name).then(|| value.trim())
        })
    };
    if field("state") != Some("RUNNING") {
        return None;
    }
    let time = field("trigger_time")?.as_bytes();
    let mut began = [0; 32];
    began.get_mut(..time.len())?.copy_from_slice(time);
    let given: u64 = field("appl_ptr")?.parse().ok()?;
    // What waits in the card counts too, if its driver knows of it. It can be
    // more than was given only for a moment after the start.
    let waiting: i64 = field("delay")?.parse().ok()?;
    let played = given.checked_add_signed(waiting.checked_neg()?)?;
    Some(Status {
        began,
        given,
        played,
    })
}

/// Whether the program with this number opened the card.
pub(super) fn is_owner(status: &str, process: u32) -> bool {
    status.lines().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.trim() == "owner_pid" && value.trim().parse() == Ok(process)
        })
    })
}

/// Rate and length of a period in frames, from the file `hw_params`. `None` if the
/// card is not set up yet.
pub(super) fn read_parameters(text: &str) -> Option<(u32, u32)> {
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let value = line.strip_prefix(name)?;
            value.split_whitespace().next()?.parse().ok()
        })
    };
    Some((field("rate:")?, field("period_size:")?))
}

/// Looks kept: about half a second. The best one can be the oldest if the card is
/// slow, and is then wrong by what the card lost since: 0.05 ms at 100 ppm.
const LOOKS: usize = 25;
/// Fewer say too little about a driver that moves in steps.
const MIN_LOOKS: usize = 10;

/// Knows when the first frame was heard, and so when any other one will be.
///
/// Many drivers move in steps. Between two steps a card is further than they say,
/// never less far. So of several looks, the one that puts the beginning earliest is
/// the best, and the others only confirm it.
#[derive(Default)]
pub(super) struct Position {
    began: Option<[u8; 32]>,
    /// Local time of the first frame by each look, oldest replaced first.
    looks: Vec<i64>,
    next: usize,
}

impl Position {
    /// `now` is the local time just after the look. Returns `false` if the card
    /// began again: what was written before can then no longer be counted.
    pub(super) fn add(&mut self, status: Status, now: u64) -> bool {
        if *self.began.get_or_insert(status.began) != status.began {
            return false;
        }
        let Ok(now) = i64::try_from(now) else {
            return false;
        };
        let look = now - length(status.played);
        if self.looks.len() < LOOKS {
            self.looks.push(look);
        } else {
            self.looks[self.next] = look;
            self.next = (self.next + 1) % LOOKS;
        }
        true
    }

    /// Local time at which this frame, counted from the first, is heard.
    pub(super) fn heard_at(&self, frame: u64) -> Option<i64> {
        if self.looks.len() < MIN_LOOKS {
            return None;
        }
        Some(self.looks.iter().min()? + length(frame))
    }
}

/// In nanoseconds. Exact for whole seconds, so nothing adds up.
fn length(frames: u64) -> i64 {
    let ns = u128::from(frames) * 1_000_000_000 / u128::from(SAMPLE_RATE);
    i64::try_from(ns).unwrap_or(i64::MAX / 2)
}
