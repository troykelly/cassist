// SPDX-License-Identifier: Apache-2.0
//! Removes a copy, and never anything else.
//!
//! A copy is one folder with files in it, all made by the service. Whatever else lies there was
//! put there by somebody: a folder, a link, or a disk that is mounted in it. So this removes only
//! files, only in that one folder, and only on its own disk. If something else is there, all of
//! it stays.

use super::{
    cache,
    fetch::{INCOMPLETE, LABEL},
};
use nix::{
    errno::Errno,
    fcntl::{openat2, OFlag, OpenHow, ResolveFlag},
    unistd::{unlinkat, UnlinkatFlags},
};
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::Write as _,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

/// A label that was being written when the service ended.
const NEW_LABEL: &str = ".cassist-label.json.new";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Removal {
    Gone,
    /// All of it is still there.
    Untouched,
    /// The folder is still there, but it is no copy any more: files are missing.
    Partly,
}

/// `name` is a folder in `parent`.
pub(super) fn remove(parent: &Path, name: &str) -> Removal {
    remove_after(parent, name, |_| {})
}

/// The same, with something that happens at the worst moment, once all was found to be ours.
pub(super) fn remove_after(
    parent: &Path,
    name: &str,
    meanwhile: impl FnOnce(&[String]),
) -> Removal {
    let removed = carry_out(parent, name, meanwhile);
    told(name, removed == Removal::Gone);
    removed
}

/// Whether [`remove`] would find only what is ours. Asked before a copy gets another name.
pub(super) fn is_ours(parent: &Path, name: &str) -> bool {
    let looked = open_parent(parent).and_then(|parent| look(&parent, name));
    told(name, looked.is_ok())
}

fn told(name: &str, is_good: bool) -> bool {
    if !is_good {
        // The name is ours, and holds no title. Nobody may be listening.
        let _ = writeln!(
            std::io::stderr(),
            "source_copy_left {name}: it cannot be removed, or something in it is not from this service"
        );
    }
    is_good
}

const FOLDER: OFlag = OFlag::O_DIRECTORY
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NOFOLLOW);

fn open_parent(parent: &Path) -> Result<File, Errno> {
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(OFlag::O_DIRECTORY.bits());
    options.open(parent).map_err(|_| Errno::EIO)
}

/// The folder and the names in it, if all of that is ours.
fn look(parent: &File, name: &str) -> Result<(File, Vec<String>), Errno> {
    // Neither through a link nor onto another disk, by the kernel's word.
    let here = ResolveFlag::RESOLVE_BENEATH
        | ResolveFlag::RESOLVE_NO_SYMLINKS
        | ResolveFlag::RESOLVE_NO_MAGICLINKS
        | ResolveFlag::RESOLVE_NO_XDEV;
    let folder = openat2(parent, name, OpenHow::new().flags(FOLDER).resolve(here))?;
    let folder = File::from(folder);
    let entries = std::fs::read_dir(format!("/proc/self/fd/{}", folder.as_raw_fd()));
    let mut names = Vec::new();
    for entry in entries.map_err(|_| Errno::EIO)? {
        let name = entry.map_err(|_| Errno::EIO)?.file_name();
        let how = OpenHow::new()
            .flags(OFlag::O_PATH | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW)
            .resolve(here);
        let found = File::from(openat2(&folder, name.as_os_str(), how)?);
        if !found.metadata().is_ok_and(|found| found.is_file()) {
            return Err(Errno::EEXIST);
        }
        names.push(name.into_string().map_err(|_| Errno::EEXIST)?);
    }
    match are_made_here(&names, counted(&folder, here)) {
        true => Ok((folder, names)),
        false => Err(Errno::EEXIST),
    }
}

fn carry_out(parent: &Path, name: &str, meanwhile: impl FnOnce(&[String])) -> Removal {
    let Ok(parent) = open_parent(parent) else {
        return Removal::Untouched;
    };
    let Ok((folder, names)) = look(&parent, name) else {
        return Removal::Untouched;
    };
    meanwhile(&names);
    let mut left = Removal::Untouched;
    for file in &names {
        // This takes a name away and follows nothing. A disk mounted on it just now refuses.
        if unlinkat(&folder, file.as_str(), UnlinkatFlags::NoRemoveDir).is_err() {
            return left;
        }
        left = Removal::Partly;
    }
    drop(folder);
    // Refuses if anything has come since, or if a disk is mounted on it.
    match unlinkat(&parent, name, UnlinkatFlags::RemoveDir) {
        Ok(()) => Removal::Gone,
        Err(_) => left,
    }
}

/// How many sound files the label names, if there is one that can be read.
fn counted(folder: &File, here: ResolveFlag) -> Option<usize> {
    let how = OpenHow::new()
        .flags(OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK)
        .resolve(here);
    let label = openat2(folder, LABEL, how).ok()?;
    cache::files_in(File::from(label))
}

/// Whether `fetch` has made all of these: one label at most, and sound files that begin with their
/// numbers. With a label, there are as many as it says, or fewer while a copy is not complete.
/// None is there twice, since somebody else would have put the second one there.
fn are_made_here(names: &[String], counted: Option<usize>) -> bool {
    let mut numbers = HashSet::new();
    names.iter().all(|name| {
        if [LABEL, NEW_LABEL].contains(&name.as_str()) {
            return true;
        }
        let Some((stem, extension)) = name.rsplit_once('.') else {
            return false;
        };
        let number = stem.split_once(' ').map_or(stem, |(number, _)| number);
        let is_plain = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
        let number = number.parse::<usize>().ok().filter(|_| is_plain);
        let is_sound = ["flac", "wav", "m4a", "aac", "mp3"].contains(&extension);
        number.is_some_and(|number| {
            let is_known = number > 0 && counted.is_none_or(|counted| number <= counted);
            is_sound && is_known && numbers.insert(number)
        })
    })
}

/// Whether this can only be a name that the service has made for a copy that is not complete.
pub(super) fn is_incomplete(name: &str) -> bool {
    name.strip_prefix(INCOMPLETE).is_some_and(|rest| {
        // Drawn for a new one, or the name of the copy that was to be removed.
        matches!(rest.len(), 16 | 32) && rest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;
    use std::{fs, os::unix::fs::symlink, process::Command};

    fn copy(scratch: &Scratch, name: &str) -> std::path::PathBuf {
        let copy = scratch.0.join(name);
        fs::create_dir(&copy).unwrap();
        for file in ["01 one.flac", "02 Chapter 1. The end.mp3", "3.m4a"] {
            fs::write(copy.join(file), "x").unwrap();
        }
        let label =
            r#"{"item":"i","episode":null,"title":"t","files":[["1","a"],["2","b"],["3","c"]]}"#;
        fs::write(copy.join(LABEL), label).unwrap();
        copy
    }

    #[test]
    fn only_what_is_ours_is_removed() {
        let scratch = Scratch::new();
        let own = scratch.0.join("own");
        fs::create_dir(&own).unwrap();
        fs::write(own.join("1 song.flac"), "music").unwrap();
        let gone = copy(&scratch, "a");
        assert_eq!(remove(&scratch.0, "a"), Removal::Gone);
        assert!(!gone.exists());
        type Put = fn(&Path, &Path);
        let foreign: [Put; 8] = [
            // Named like ours, but beyond what the label counts, or a second one.
            |copy, _| fs::write(copy.join("99 Mine.mp3"), "").unwrap(),
            |copy, _| fs::write(copy.join("03 Mine.mp3"), "").unwrap(),
            |copy, _| fs::write(copy.join("notes.txt"), "").unwrap(),
            |copy, _| fs::write(copy.join("song.flac"), "").unwrap(),
            |copy, _| fs::create_dir(copy.join("4 more.flac")).unwrap(),
            |copy, own| symlink(own, copy.join("4 link.flac")).unwrap(),
            |copy, own| symlink(own.join("1 song.flac"), copy.join("4 link.flac")).unwrap(),
            |copy, own| symlink(own, copy.join(".link")).unwrap(),
        ];
        for (number, put) in foreign.into_iter().enumerate() {
            let name = format!("b{number}");
            let copy = copy(&scratch, &name);
            put(&copy, &own);
            assert!(!is_ours(&scratch.0, &name));
            assert_eq!(remove(&scratch.0, &name), Removal::Untouched);
            assert_eq!(fs::read_dir(&copy).unwrap().count(), 5, "{number}");
        }
        // A link in the place of a copy.
        symlink(&own, scratch.0.join("c")).unwrap();
        assert_eq!(remove(&scratch.0, "c"), Removal::Untouched);
        assert_eq!(fs::read(own.join("1 song.flac")).unwrap(), b"music");
    }

    #[test]
    fn says_whether_files_are_missing_already() {
        let scratch = Scratch::new();
        // Something comes at the last moment. Then the folder itself stays.
        let a = copy(&scratch, "a");
        let late = |_: &[String]| fs::write(a.join("late.txt"), "own").unwrap();
        assert_eq!(remove_after(&scratch.0, "a", late), Removal::Partly);
        assert_eq!(fs::read(a.join("late.txt")).unwrap(), b"own");
        assert_eq!(fs::read_dir(&a).unwrap().count(), 1);
        // The first or the second file cannot be removed: here, because it is a folder now.
        for (name, index, expected) in [("b", 0, Removal::Untouched), ("c", 1, Removal::Partly)] {
            let folder = copy(&scratch, name);
            let blocked = |names: &[String]| {
                fs::remove_file(folder.join(&names[index])).unwrap();
                fs::create_dir(folder.join(&names[index])).unwrap();
            };
            assert_eq!(remove_after(&scratch.0, name, blocked), expected);
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 4 - index);
        }
    }

    #[test]
    fn numbers_say_what_was_made_here() {
        let are_ours = |names: &[&str], counted| {
            let names: Vec<_> = names.iter().map(|name| name.to_string()).collect();
            are_made_here(&names, counted)
        };
        assert!(are_ours(&["1.flac", "2 b.mp3", LABEL, NEW_LABEL], Some(2)));
        // Not complete, or from before there were labels.
        assert!(are_ours(&["2 b.mp3"], Some(3)) && are_ours(&["1.flac", "2.flac"], None));
        for (names, counted) in [
            (&["1.flac", "3.flac"][..], Some(2)),
            (&["1.flac", "01.flac"], None),
            (&["0.flac"], None),
            (&["1a.flac"], None),
            (&["1.txt"], None),
            (&["+1.flac"], None),
            (&["99999999999999999999999.flac"], None),
        ] {
            assert!(!are_ours(names, counted), "{names:?}");
        }
    }

    #[test]
    fn names_of_the_owner_are_not_ours() {
        for (rest, expected) in [
            ("0123456789abcdef", true),
            ("0123456789abcdef0123456789abcdef", true),
            ("", false),
            ("holiday", false),
            ("0123456789abcdeg", false),
        ] {
            assert_eq!(is_incomplete(&format!("{INCOMPLETE}{rest}")), expected);
        }
        assert!(!is_incomplete("0123456789abcdef"));
    }

    /// With real mounts, of which only this process and its children know.
    #[test]
    #[ignore = "run it with `unshare --user --map-root-user --mount`"]
    fn nothing_on_another_disk_is_removed() {
        let scratch = Scratch::new();
        let own = scratch.0.join("own");
        fs::create_dir(&own).unwrap();
        fs::write(own.join("1 song.flac"), "music").unwrap();
        let mount = |from: &Path, to: &Path| {
            let mounted = Command::new("mount")
                .arg("--bind")
                .args([from, to])
                .status();
            assert!(mounted.unwrap().success());
        };
        // A folder in a copy, a file in a copy, and the copy itself.
        let a = copy(&scratch, "a");
        fs::create_dir(a.join("4.flac")).unwrap();
        mount(&own, &a.join("4.flac"));
        let b = copy(&scratch, "b");
        mount(&own.join("1 song.flac"), &b.join("3.m4a"));
        let c = scratch.0.join("c");
        fs::create_dir(&c).unwrap();
        mount(&own, &c);
        for name in ["a", "b", "c"] {
            assert!(!is_ours(&scratch.0, name));
            assert_eq!(remove(&scratch.0, name), Removal::Untouched);
        }
        assert_eq!(fs::read(own.join("1 song.flac")).unwrap(), b"music");
        assert!(a.join("01 one.flac").exists() && b.join("01 one.flac").exists());
        for place in [a.join("4.flac"), b.join("3.m4a"), c] {
            assert!(Command::new("umount")
                .arg(place)
                .status()
                .unwrap()
                .success());
        }
    }
}
