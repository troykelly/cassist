// SPDX-License-Identifier: Apache-2.0
//! A real player on a scratch library, for tests of the code that uses it.

use super::{
    audio::Command,
    remote::RemotePlayer,
    server::{lock_player, Shared},
    Scratch,
};
use std::{
    fs,
    path::PathBuf,
    sync::{mpsc, Arc},
    time::Duration,
};
use tokio::sync::RwLockWriteGuard;

pub(crate) struct Fixture {
    shared: Arc<Shared>,
    library: PathBuf,
    _scratch: Scratch,
}

impl Fixture {
    /// Its tools do not exist, so whatever is played fails at once.
    ///
    /// Not to be called inside a runtime: finding the current user makes and
    /// drops one, which Tokio refuses there.
    pub(crate) fn new() -> Self {
        let scratch = Scratch::new();
        let library = scratch.0.join("library");
        fs::create_dir(&library).unwrap();
        Self {
            shared: Shared::idle(&library),
            library,
            _scratch: scratch,
        }
    }

    pub(crate) fn player(&self) -> RemotePlayer {
        RemotePlayer::new(Arc::clone(&self.shared))
    }

    pub(crate) fn file(&self, name: &str) {
        let path = self.library.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    pub(crate) fn remove(&self, name: &str) {
        fs::remove_file(self.library.join(name)).unwrap();
    }

    /// Nothing can be opened until the result is dropped. No call may be running.
    pub(crate) fn hang_storage(&self) -> RwLockWriteGuard<'_, ()> {
        self.shared.library.hang.try_write().unwrap()
    }

    /// Keeps the player's thread busy until the result is dropped.
    pub(crate) fn hold(&self) -> mpsc::Sender<()> {
        let (running, is_running) = mpsc::channel();
        let (held, release) = mpsc::channel();
        let player = lock_player(&self.shared);
        let order = Command::Hold { running, release };
        assert!(player.as_ref().unwrap().hand_over(order).is_ok());
        drop(player);
        is_running.recv_timeout(Duration::from_secs(20)).unwrap();
        held
    }

    /// As at the shutdown of the player.
    pub(crate) fn end(&self) {
        let player = lock_player(&self.shared).take();
        std::thread::spawn(move || drop(player)).join().unwrap();
    }
}
