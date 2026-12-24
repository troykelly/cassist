// SPDX-License-Identifier: Apache-2.0
//! Removes a copy, and never anything else.
//!
//! A copy is one folder with files in it, all made by the service. Whatever else lies there was
//! put there by somebody: a folder, a link, or a disk that is mounted in it. So this removes only
//! files, only in that one folder, and only on its own disk. If something else is there, all of
//! it stays.

use super::fetch::{INCOMPLETE, LABEL};
use nix::{
    errno::Errno,
    fcntl::{openat2, OFlag, OpenHow, ResolveFlag},
    unistd::{unlinkat, UnlinkatFlags},
};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::Write as _,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

/// `name` is a folder in `parent`. `false` if it is still there, or a part of it.
pub(super) fn remove(parent: &Path, name: &str) -> bool {
    told(name, carry_out(parent, name))
}

/// Whether [`remove`] would find only what is ours. Asked before a copy gets another name.
pub(super) fn is_ours(parent: &Path, name: &str) -> bool {
    let looked = open_parent(parent).and_then(|parent| look(&parent, name));
    told(name, looked.map(drop))
}

fn told(name: &str, result: Result<(), Errno>) -> bool {
    if result.is_err() {
        // The name is ours, and holds no title. Nobody may be listening.
        let _ = writeln!(
            std::io::stderr(),
            "source_copy_left {name}: it cannot be removed, or something in it is not from this service"
        );
    }
    result.is_ok()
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
fn look(parent: &File, name: &str) -> Result<(File, Vec<OsString>), Errno> {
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
        let is_file = found.metadata().is_ok_and(|found| found.is_file());
        if !is_file || !name.to_str().is_some_and(is_made_here) {
            return Err(Errno::EEXIST);
        }
        names.push(name);
    }
    Ok((folder, names))
}

fn carry_out(parent: &Path, name: &str) -> Result<(), Errno> {
    let parent = open_parent(parent)?;
    let (folder, names) = look(&parent, name)?;
    for file in &names {
        // This takes a name away and follows nothing. A disk mounted on it just now refuses.
        unlinkat(&folder, file.as_os_str(), UnlinkatFlags::NoRemoveDir)?;
    }
    drop(folder);
    // Refuses if anything has come since, or if a disk is mounted on it.
    unlinkat(&parent, name, UnlinkatFlags::RemoveDir)
}

/// As `fetch::file_name` makes them, or the label.
fn is_made_here(name: &str) -> bool {
    let is_numbered = name.starts_with(|first: char| first.is_ascii_digit());
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    let is_sound = ["flac", "wav", "m4a", "aac", "mp3"]
        .map(Some)
        .contains(&extension);
    name == LABEL || is_numbered && is_sound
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
        for file in ["01 one.flac", "02 Chapter 1. The end.mp3", "3.m4a", LABEL] {
            fs::write(copy.join(file), "x").unwrap();
        }
        copy
    }

    #[test]
    fn only_what_is_ours_is_removed() {
        let scratch = Scratch::new();
        let own = scratch.0.join("own");
        fs::create_dir(&own).unwrap();
        fs::write(own.join("1 song.flac"), "music").unwrap();
        let gone = copy(&scratch, "a");
        assert!(remove(&scratch.0, "a") && !gone.exists());
        type Put = fn(&Path, &Path);
        let foreign: [Put; 6] = [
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
            assert!(!is_ours(&scratch.0, &name) && !remove(&scratch.0, &name));
            assert_eq!(fs::read_dir(&copy).unwrap().count(), 5, "{number}");
        }
        // A link in the place of a copy.
        symlink(&own, scratch.0.join("c")).unwrap();
        assert!(!remove(&scratch.0, "c"));
        assert_eq!(fs::read(own.join("1 song.flac")).unwrap(), b"music");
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
            assert!(!is_ours(&scratch.0, name) && !remove(&scratch.0, name));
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
