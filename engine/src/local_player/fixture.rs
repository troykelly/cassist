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
    os::unix::fs::PermissionsExt,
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
        Self::with_tools(|library, _| Shared::idle(library))
    }

    /// Remains active without producing PCM or opening a real sound device.
    pub(crate) fn silent() -> Self {
        Self::with_decoder("#!/bin/sh\nexec /usr/bin/sleep 60\n")
    }

    /// A marked first file fails before PCM; the second stays active and silent.
    pub(crate) fn silent_after_bad_file() -> Self {
        let fixture = Self::with_decoder(
            "#!/bin/sh\nif IFS= read -r marker && [ \"$marker\" = bad ]; then exit 1; fi\nexec /usr/bin/sleep 60\n",
        );
        fixture.file("album/02-good.flac");
        fs::write(fixture.library.join("album/01-bad.flac"), "bad\n").unwrap();
        fixture
    }

    fn with_decoder(script: &str) -> Self {
        Self::with_tools(|library, tools| {
            let install = |name, script| {
                let path = tools.join(name);
                fs::write(&path, script).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                path
            };
            Shared::with_test_tools(
                library,
                super::audio::Config {
                    ffmpeg: install("ffmpeg", script),
                    sink: super::audio::Sink::Card {
                        aplay: install("aplay", "#!/bin/sh\nexec /usr/bin/cat >/dev/null\n"),
                        device: "none".into(),
                    },
                    helpers: Default::default(),
                },
            )
        })
    }

    fn with_tools(start: impl FnOnce(&std::path::Path, &std::path::Path) -> Arc<Shared>) -> Self {
        let scratch = Scratch::new();
        let library = scratch.0.join("library");
        fs::create_dir(&library).unwrap();
        Self {
            shared: start(&library, &scratch.0),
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
