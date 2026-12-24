// SPDX-License-Identifier: Apache-2.0
//! Keeps the indexes in a folder of their own, so that each file is read once.
//!
//! The folder can be emptied at any time. Nothing in it is trusted: a file that is damaged,
//! or made for another state of the music, is no index. A failure to write is no error,
//! because the place is then found in the slower way. Everything here blocks on storage.

use super::{header, Index, MAX_ENTRIES, STEP};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

/// Changes with the layout and with everything that `Index::read` decides.
const FORMAT: &[u8; 8] = b"cassidx1";
const SUM: usize = 32;
/// The format, five numbers, and the sum.
const LEAST: usize = 8 + 5 * 8 + SUM;
const MOST: usize = LEAST + 4 * MAX_ENTRIES;
/// An index of ten hours has about 14 KiB.
const MAX_FILES: usize = 1_024;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const TEMPORARY: &str = "new";
const UNKNOWN: u64 = u64::MAX;

pub(in crate::local_player) struct Cache(PathBuf);

impl Cache {
    /// Makes the folder if it is missing, but not the one around it.
    pub(in crate::local_player) fn open(folder: PathBuf) -> io::Result<Self> {
        match DirBuilder::new().mode(0o700).create(&folder) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let found = fs::symlink_metadata(&folder)?;
        let own = found.uid() == fs::metadata("/proc/self")?.uid();
        if !found.is_dir() || !own || found.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self(folder))
    }

    pub(in crate::local_player::audio) fn load(&self, music: &File) -> Option<Index> {
        let (name, size) = identity(music)?;
        let mut bytes = Vec::new();
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.0.join(&name))
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        file.take(MOST as u64 + 1).read_to_end(&mut bytes).ok()?;
        decode(&bytes, &name, size)
    }

    /// Reads all of the music. Call it only from a thread that may take minutes.
    pub(in crate::local_player::audio) fn make(
        &self,
        music: &File,
        go_on: impl Fn() -> bool,
    ) -> Option<Index> {
        let (name, _) = identity(music)?;
        let index = Index::read(music, go_on)?;
        // Written to while it was read.
        if identity(music)?.0 != name {
            return None;
        }
        let _ = self.keep(&name, &index);
        Some(index)
    }

    fn keep(&self, name: &str, index: &Index) -> io::Result<()> {
        let bytes = encode(name, index);
        self.make_room(bytes.len() as u64)?;
        let temporary = self.0.join(TEMPORARY);
        // Left over from a crash.
        let _ = fs::remove_file(&temporary);
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .and_then(|mut file| file.write_all(&bytes))
            // Not synced: after a power cut, the sum shows what is missing.
            .and_then(|()| fs::rename(&temporary, self.0.join(name)));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    /// Removes the oldest first.
    fn make_room(&self, wanted: u64) -> io::Result<()> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            let data = entry.metadata()?;
            if data.is_file() {
                found.push((data.mtime(), data.mtime_nsec(), data.len(), entry.path()));
            }
        }
        found.sort();
        let mut bytes: u64 = found.iter().map(|(_, _, size, _)| size).sum();
        let mut files = found.len();
        for (_, _, size, path) in found {
            if files < MAX_FILES && bytes + wanted <= MAX_BYTES {
                break;
            }
            fs::remove_file(path)?;
            files -= 1;
            bytes -= size;
        }
        Ok(())
    }
}

/// A name for this state of a file, without its path or title, and its size. The time of the
/// last change of any kind is part of it, which nobody can set back.
fn identity(music: &File) -> Option<(String, u64)> {
    let data = music.metadata().ok()?;
    let mut sum = Sha256::new();
    for number in [data.dev(), data.ino(), data.size()] {
        sum.update(number.to_le_bytes());
    }
    for number in [
        data.mtime(),
        data.mtime_nsec(),
        data.ctime(),
        data.ctime_nsec(),
    ] {
        sum.update(number.to_le_bytes());
    }
    let sum = sum.finalize();
    let name = sum.iter().map(|byte| format!("{byte:02x}"));
    Some((name.collect(), data.size()))
}

fn seal(name: &str, bytes: &[u8]) -> [u8; SUM] {
    let mut sum = Sha256::new();
    sum.update(name.as_bytes());
    sum.update(bytes);
    sum.finalize().into()
}

fn encode(name: &str, index: &Index) -> Vec<u8> {
    let first = index.places.first().copied().unwrap_or_default();
    let end = index.end.unwrap_or(UNKNOWN);
    let mut bytes = Vec::with_capacity(LEAST + 4 * index.places.len());
    bytes.extend(FORMAT);
    for number in [index.samples, index.rate, index.delay, end, first] {
        bytes.extend(number.to_le_bytes());
    }
    for pair in index.places.windows(2) {
        // At most 384 frames of 1,441 bytes.
        let step = u32::try_from(pair[1] - pair[0]).unwrap_or_default();
        bytes.extend(step.to_le_bytes());
    }
    let sum = seal(name, &bytes);
    bytes.extend(sum);
    bytes
}

fn decode(bytes: &[u8], name: &str, size: u64) -> Option<Index> {
    if !(LEAST..=MOST).contains(&bytes.len()) {
        return None;
    }
    let (content, sum) = bytes.split_last_chunk::<SUM>()?;
    if *sum != seal(name, content) {
        return None;
    }
    let (numbers, rest) = content.strip_prefix(FORMAT)?.split_first_chunk::<40>()?;
    let (numbers, _) = numbers.as_chunks::<8>();
    let [samples, rate, delay, end, first] = *numbers else {
        return None;
    };
    let (steps, []) = rest.as_chunks::<4>() else {
        return None;
    };
    let mut at = u64::from_le_bytes(first);
    let mut places = Vec::with_capacity(steps.len() + 1);
    places.push(at);
    for step in steps {
        // No frame is shorter than its header.
        let step = Some(u64::from(u32::from_le_bytes(*step))).filter(|step| *step >= 4 * STEP)?;
        at = at.checked_add(step)?;
        places.push(at);
    }
    let end = u64::from_le_bytes(end);
    (at < size)
        .then_some(Index {
            samples: u64::from_le_bytes(samples),
            rate: u64::from_le_bytes(rate),
            delay: u64::from_le_bytes(delay),
            end: (end != UNKNOWN).then_some(end),
            places,
        })
        // The first frame of any real file, so that no other number can come from here.
        .filter(|index| is_possible(index.samples, index.rate))
}

fn is_possible(samples: u64, rate: u64) -> bool {
    [0xfb_u8, 0xf3, 0xe3].iter().any(|version| {
        [0x10, 0x14, 0x18].iter().any(|rates| {
            header([0xff, *version, *rates, 0])
                .is_some_and(|header| (header.samples, header.rate) == (samples, rate))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{super::tests::frames, *};
    use crate::local_player::Scratch;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Rig(Scratch);

    impl Rig {
        fn new() -> Self {
            Self(Scratch::new())
        }

        fn cache(&self) -> Cache {
            Cache::open(self.0 .0.join("places")).unwrap()
        }

        fn music(&self, name: &str, count: usize) -> File {
            let path = self.0 .0.join(name);
            fs::write(&path, frames(count)).unwrap();
            File::open(path).unwrap()
        }

        fn kept(&self) -> Vec<PathBuf> {
            let entries = fs::read_dir(self.0 .0.join("places")).unwrap();
            entries.map(|entry| entry.unwrap().path()).collect()
        }
    }

    #[test]
    fn an_index_is_made_once_and_found_again() {
        let rig = Rig::new();
        let music = rig.music("a.mp3", 2_000);
        assert_eq!(rig.cache().load(&music), None);
        let made = rig.cache().make(&music, || true).unwrap();
        assert_eq!(made.places.len(), 6);
        assert_eq!(rig.cache().load(&music).as_ref(), Some(&made));
        let [file] = &rig.kept()[..] else {
            panic!("one file");
        };
        assert_eq!(fs::metadata(file).unwrap().mode() & 0o777, 0o600);
        // It tells nothing about the music by its name.
        let name = file.file_name().unwrap().to_str().unwrap();
        assert!(name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit()));
        // Given up halfway, nothing is kept.
        let other = rig.music("b.mp3", 2_000);
        assert_eq!(rig.cache().make(&other, || false), None);
        assert_eq!(rig.kept().len(), 1);
    }

    #[test]
    fn music_that_changed_has_no_index() {
        let rig = Rig::new();
        let music = rig.music("a.mp3", 1_000);
        rig.cache().make(&music, || true).unwrap();
        let before = music.metadata().unwrap().modified().unwrap();
        let path = rig.0 .0.join("a.mp3");
        // The same size, and the old time put back.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, frames(1_000)).unwrap();
        let written = OpenOptions::new().write(true).open(&path).unwrap();
        written.set_modified(before).unwrap();
        assert_eq!(rig.cache().load(&File::open(&path).unwrap()), None);
    }

    #[test]
    fn a_damaged_or_foreign_index_is_none() {
        let rig = Rig::new();
        let music = rig.music("a.mp3", 1_000);
        rig.cache().make(&music, || true).unwrap();
        let path = rig.kept().remove(0);
        let good = fs::read(&path).unwrap();
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 1;
            fs::write(&path, bad).unwrap();
            assert_eq!(rig.cache().load(&music), None, "{at}");
            fs::write(&path, &good[..at]).unwrap();
            assert_eq!(rig.cache().load(&music), None, "{at}");
        }
        fs::write(&path, vec![0; MOST + 9]).unwrap();
        assert_eq!(rig.cache().load(&music), None);
        // That of another file, under this name.
        let other = rig.music("b.mp3", 1_500);
        rig.cache().make(&other, || true).unwrap();
        let foreign = rig.kept().into_iter().find(|kept| *kept != path).unwrap();
        fs::copy(&foreign, &path).unwrap();
        assert_eq!(rig.cache().load(&music), None);
        fs::write(&path, &good).unwrap();
        assert!(rig.cache().load(&music).is_some());
        fs::remove_file(&path).unwrap();
        symlink(&foreign, &path).unwrap();
        assert_eq!(rig.cache().load(&music), None);
    }

    /// Even with a right sum, which anybody can make who can write here.
    #[test]
    fn impossible_numbers_with_a_right_sum_are_refused() {
        let index = |samples, rate, places| Index {
            samples,
            rate,
            delay: 0,
            end: None,
            places,
        };
        for (bad, size) in [
            (index(1_152, 44_100, vec![0, 160_128]), 160_128),
            (index(1_152, 0, vec![0]), 9),
            (index(0, 44_100, vec![0]), 9),
            (index(576, 44_100, vec![0]), 9),
            (index(1_152, 44_100, vec![0, 9]), 99),
            (
                index(1_152, 44_100, vec![u64::MAX - 9, u64::MAX - 1]),
                u64::MAX,
            ),
        ] {
            assert_eq!(decode(&encode("x", &bad), "x", size), None, "{bad:?}");
        }
        let good = index(1_152, 44_100, vec![0, 160_128]);
        assert_eq!(decode(&encode("x", &good), "x", 160_129), Some(good));
    }

    #[test]
    fn the_folder_stays_small_and_private() {
        let rig = Rig::new();
        let cache = rig.cache();
        for number in 0..MAX_FILES + 5 {
            let file = File::create(cache.0.join(format!("{number:04}"))).unwrap();
            let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(number as u64);
            file.set_modified(at).unwrap();
        }
        cache.make(&rig.music("a.mp3", 500), || true).unwrap();
        assert_eq!(rig.kept().len(), MAX_FILES);
        assert!(!cache.0.join("0005").exists() && cache.0.join("0006").exists());
        File::create(cache.0.join("big"))
            .unwrap()
            .set_len(MAX_BYTES)
            .unwrap();
        cache.make(&rig.music("b.mp3", 500), || true).unwrap();
        assert_eq!(rig.kept().len(), 1);

        fs::set_permissions(&cache.0, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(Cache::open(cache.0.clone()).is_err());
        // One that cannot be written costs only time.
        fs::set_permissions(&cache.0, fs::Permissions::from_mode(0o500)).unwrap();
        let music = rig.music("c.mp3", 500);
        assert!(rig.cache().make(&music, || true).is_some());
        assert_eq!(rig.cache().load(&music), None);
    }
}
