// SPDX-License-Identifier: Apache-2.0
//! Remembers the volume in the private directory of the socket. So it outlasts an update or
//! a crash of the player, but not a restart of the computer.

use super::audio::Percent;
use std::{
    fs,
    path::Path,
    sync::{Mutex, PoisonError},
};

const NAME: &str = "volume";
const TEMPORARY: &str = "volume.tmp";

/// Full if nothing usable is there.
pub(super) fn load(directory: &Path) -> Percent {
    fs::read_to_string(directory.join(NAME))
        .ok()
        .and_then(|text| text.trim_end().parse::<u8>().ok())
        .and_then(|percent| percent.try_into().ok())
        .unwrap_or(Percent::FULL)
}

/// Without success, the next start only finds an earlier value.
pub(super) fn save(directory: &Path, percent: Percent) {
    // A save that nobody waits for any more must not come after a later one.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let temporary = directory.join(TEMPORARY);
    let written = fs::write(&temporary, format!("{}\n", percent.get()));
    let _ = written.and_then(|()| fs::rename(&temporary, directory.join(NAME)));
}

#[cfg(test)]
mod tests {
    use super::super::Scratch;
    use super::*;

    #[test]
    fn remembers_the_volume_and_ignores_anything_else() {
        let scratch = Scratch::new();
        assert_eq!(load(&scratch.0), Percent::FULL);
        for percent in [0, 40, 100] {
            let percent = percent.try_into().unwrap();
            save(&scratch.0, percent);
            assert_eq!(load(&scratch.0), percent);
        }
        for text in ["", "101", "-1", "loud"] {
            fs::write(scratch.0.join(NAME), text).unwrap();
            assert_eq!(load(&scratch.0), Percent::FULL, "{text}");
        }
    }
}
