// SPDX-License-Identifier: Apache-2.0
//! Works on the state folder while no player runs.

use crate::local_player::{identity, protocol::socket_directory};
use std::{fs::File, time::Duration};

/// Whoever gives a file or folder with a key more rights for a moment has to show
/// this, or hold the same locks as `Lan::claim`.
///
/// While this exists, no player can start: it says that another one is running. And
/// no helper of an earlier one is left that has the locks.
pub(in crate::local_player) struct Stopped {
    /// The lock that every player takes, also one without network control.
    _player: File,
    _helpers: File,
}

impl Stopped {
    pub(in crate::local_player) fn new() -> Result<Self, &'static str> {
        let directory = socket_directory(true)?;
        let player = File::open(&directory).map_err(|_| "runtime_directory_refused")?;
        // For a moment, a program that is being started can have a copy.
        if !lock(&player) {
            return Err("already_running");
        }
        let helpers = identity::open_barrier(&directory).map_err(|_| "lan_lock_unavailable")?;
        if !lock(&helpers) {
            return Err("state_directory_not_ready");
        }
        Ok(Self {
            _player: player,
            _helpers: helpers,
        })
    }
}

#[cfg(test)]
impl Stopped {
    /// For tests on a scratch folder, which no player knows.
    pub(in crate::local_player) fn pretend() -> Self {
        let open = || File::open("/dev/null").unwrap();
        Self {
            _player: open(),
            _helpers: open(),
        }
    }
}

fn lock(file: &File) -> bool {
    (0..20).any(|before| {
        if before > 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
        file.try_lock().is_ok()
    })
}
