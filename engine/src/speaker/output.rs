// SPDX-License-Identifier: Apache-2.0
//! `aplay`, and the files in which the kernel describes the card it plays on.

use super::card::{is_owner, read_parameters, read_status, Position};
use crate::{
    local_player::{aplay_failure, limited_aplay},
    shared_time::{RawClock, SAMPLE_RATE},
};
use nix::fcntl::{fcntl, FcntlArg, OFlag};
use std::{
    fs,
    io::{self, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    thread,
    time::{Duration, Instant},
};

const CARDS: &str = "/proc/asound";
/// Looks without a playing card before it counts as a failure: about two seconds.
const PATIENCE: u32 = 100;
/// One page: 21 ms. With what `aplay` holds, about 170 ms are on their way, so
/// packets have more than 300 ms for the network.
const PIPE_BYTES: i32 = 4_096;
/// The kernel gives at least one page of its own size. With more than 85 ms in the
/// pipe, too little of the time by which packets come early would be left.
const MAX_PIPE_BYTES: i32 = 16_384;

pub(super) struct Output {
    child: Child,
    pipe: ChildStdin,
    pipe_frames: u64,
    /// The folder of the card, once it is set up, and the length of its period.
    card: Option<(PathBuf, u64)>,
    missed: u32,
}

impl Output {
    pub(super) fn start(aplay: &Path, device: &str) -> io::Result<Self> {
        let mut command = limited_aplay(aplay);
        command
            .env_clear()
            .current_dir("/")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2"])
            .args(["--buffer-time=120000", "--period-time=30000", "-D", device]);
        // As in the player: the settings of ALSA for this user are found by it.
        if let Some(home) = std::env::var_os("HOME") {
            command.env("HOME", home);
        }
        let mut child = command.spawn()?;
        let Some(pipe) = child.stdin.take() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        // From here on, dropping it ends the child.
        let mut output = Self {
            child,
            pipe,
            pipe_frames: 0,
            card: None,
            missed: 0,
        };
        let flags = OFlag::from_bits_retain(fcntl(&output.pipe, FcntlArg::F_GETFL)?);
        fcntl(&output.pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        let bytes = fcntl(&output.pipe, FcntlArg::F_SETPIPE_SZ(PIPE_BYTES))?;
        if !(PIPE_BYTES..=MAX_PIPE_BYTES).contains(&bytes) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        output.pipe_frames = bytes as u64 / 4;
        Ok(output)
    }

    pub(super) fn pipe(&self) -> &ChildStdin {
        &self.pipe
    }

    pub(super) fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pipe.write(bytes)
    }

    /// Why it takes no more sound. Its pipe closes a moment before its exit status is
    /// there.
    pub(super) fn failure(&mut self) -> &'static str {
        let end = Instant::now() + Duration::from_millis(250);
        loop {
            match self.child.try_wait() {
                Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(1)),
                status => return aplay_failure(status.ok().flatten()),
            }
        }
    }

    /// Reads where the card is. `written` frames were given to `aplay` so far, or up
    /// to `unsure` fewer.
    pub(super) fn look(
        &mut self,
        written: u64,
        unsure: u64,
        clock: &RawClock,
        position: &mut Position,
    ) -> Result<(), &'static str> {
        match self.child.try_wait() {
            Ok(None) => {}
            status => return Err(aplay_failure(status.ok().flatten())),
        }
        if self.card.is_none() {
            self.card = find(Path::new(CARDS), self.child.id())
                .and_then(|card| {
                    let text = fs::read_to_string(card.join("hw_params")).ok()?;
                    let (rate, period) = read_parameters(&text)?;
                    Some((card, rate, period))
                })
                .map(|(card, rate, period)| {
                    if rate == SAMPLE_RATE {
                        Ok((card, u64::from(period)))
                    } else {
                        Err("card_rate_unsupported")
                    }
                })
                .transpose()?;
        }
        let status = self.card.as_ref().and_then(|(card, _)| {
            let read = || fs::read_to_string(card.join("status")).ok();
            read_status(&read()?, &read()?)
        });
        let now = clock.now().map_err(|_| "output_failed")?;
        let Some(status) = status else {
            self.missed += 1;
            return if self.missed > PATIENCE {
                Err("card_position_unknown")
            } else {
                Ok(())
            };
        };
        self.missed = 0;
        // What is not in the card yet is in the pipe or in `aplay`. If more is
        // missing, the card ran dry before the first look, and counts anew.
        let period = self.card.as_ref().map_or(0, |(_, period)| *period);
        let on_the_way = written.checked_sub(status.given);
        if on_the_way.is_none_or(|frames| frames > self.pipe_frames + 2 * period + unsure) {
            return Err("card_interrupted");
        }
        if position.add(status, now) {
            Ok(())
        } else {
            Err("card_interrupted")
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let end = Instant::now() + Duration::from_secs(1);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The part of a card that this program plays on, whatever the name it used.
fn find(cards: &Path, process: u32) -> Option<PathBuf> {
    let below = |folder: &Path, begins: &'static str, ends: &'static str| {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        entries.filter_map(move |entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name.starts_with(begins) && name.ends_with(ends)).then(|| entry.path())
        })
    };
    below(cards, "card", "")
        .filter(|card| card.is_dir())
        .flat_map(|card| below(&card, "pcm", "p"))
        .flat_map(|device| below(&device, "sub", ""))
        .find(|part| {
            fs::read_to_string(part.join("status")).is_ok_and(|status| is_owner(&status, process))
        })
}
