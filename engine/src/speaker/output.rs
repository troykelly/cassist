// SPDX-License-Identifier: Apache-2.0
//! `aplay`, and the files in which the kernel describes the card it plays on.

use super::card::{has_stream_rate, is_owner, read_status, Position};
use crate::shared_time::RawClock;
use nix::fcntl::{fcntl, FcntlArg, OFlag};
use std::{
    fs,
    io::{self, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CARDS: &str = "/proc/asound";
/// Looks without a playing card before it counts as a failure: about two seconds.
const PATIENCE: u32 = 100;
/// One page: 21 ms. With what `aplay` holds, about 170 ms are on their way, so
/// packets have more than 300 ms for the network.
const PIPE_BYTES: i32 = 4_096;

pub(super) struct Output {
    child: Child,
    pipe: ChildStdin,
    /// The folder of the card, once found.
    card: Option<PathBuf>,
    missed: u32,
}

impl Output {
    pub(super) fn start(aplay: &Path, device: &str) -> io::Result<Self> {
        let mut command = Command::new(aplay);
        command
            .env_clear()
            .current_dir("/")
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2"])
            .args(["--buffer-time=120000", "--period-time=30000", "-D", device]);
        let mut child = command.spawn()?;
        let Some(pipe) = child.stdin.take() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        // From here on, dropping it ends the child.
        let output = Self {
            child,
            pipe,
            card: None,
            missed: 0,
        };
        let flags = OFlag::from_bits_retain(fcntl(&output.pipe, FcntlArg::F_GETFL)?);
        fcntl(&output.pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        fcntl(&output.pipe, FcntlArg::F_SETPIPE_SZ(PIPE_BYTES))?;
        Ok(output)
    }

    pub(super) fn pipe(&self) -> &ChildStdin {
        &self.pipe
    }

    pub(super) fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pipe.write(bytes)
    }

    /// Reads where the card is.
    pub(super) fn look(
        &mut self,
        clock: &RawClock,
        position: &mut Position,
    ) -> Result<(), &'static str> {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return Err("output_failed");
        }
        if self.card.is_none() {
            self.card = find(Path::new(CARDS), self.child.id());
            if let Some(card) = &self.card {
                let parameters = fs::read_to_string(card.join("hw_params")).unwrap_or_default();
                if parameters.starts_with("closed") || parameters.starts_with("no setup") {
                    // Opened, but not ready yet.
                    self.card = None;
                } else if !has_stream_rate(&parameters) {
                    return Err("card_rate_unsupported");
                }
            }
        }
        let status = self
            .card
            .as_ref()
            .and_then(|card| fs::read_to_string(card.join("status")).ok());
        let now = clock.now().map_err(|_| "output_failed")?;
        let Some(status) = status.as_deref().and_then(read_status) else {
            self.missed += 1;
            return if self.missed > PATIENCE {
                Err("card_position_unknown")
            } else {
                Ok(())
            };
        };
        self.missed = 0;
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
