// SPDX-License-Identifier: Apache-2.0
//! Read-only access confined to one library directory opened at startup.

use super::audio::{Format, Track};
use nix::{
    errno::Errno,
    fcntl::{openat2, OFlag, OpenHow, ResolveFlag},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};

/// Entries examined per request, whether or not they are playable.
const MAX_SCANNED: usize = 16_384;
/// Entries returned per request.
const MAX_LISTED: usize = 1_024;

pub(super) struct Library {
    root: File,
    /// Tests hold this for writing to make every open hang.
    #[cfg(test)]
    pub(super) hang: tokio::sync::RwLock<()>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) directory: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Listing {
    pub(super) entries: Vec<Entry>,
    /// The directory holds more than one request may scan or return.
    pub(super) truncated: bool,
    /// Entries left out because their names cannot be shown safely.
    pub(super) unsupported_names: usize,
}

impl Library {
    pub(super) fn open(root: &Path) -> Result<Self, &'static str> {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(OFlag::O_DIRECTORY.bits())
            .open(root)
            .map(|root| Self {
                root,
                #[cfg(test)]
                hang: tokio::sync::RwLock::new(()),
            })
            .map_err(|_| "library_unavailable")
    }

    pub(super) fn track(&self, path: &str) -> Result<Track, &'static str> {
        check_path(path)?;
        let format = format_of(path).ok_or("unsupported_type")?;
        let file = self.open_beneath(path, OFlag::O_NOCTTY)?;
        if !file.metadata().map_err(|_| "library_io")?.is_file() {
            return Err("not_a_regular_file");
        }
        Ok(Track {
            file,
            format,
            label: path.to_owned(),
        })
    }

    pub(super) fn list(&self, path: Option<&str>) -> Result<Listing, &'static str> {
        if let Some(path) = path {
            check_path(path)?;
        }
        let directory = self.open_beneath(path.unwrap_or("."), OFlag::O_DIRECTORY)?;
        // Read the directory already opened above, never its name again.
        let reader = std::fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .map_err(|_| "library_io")?;
        let mut listing = Listing {
            entries: Vec::new(),
            truncated: false,
            unsupported_names: 0,
        };
        for (scanned, entry) in reader.enumerate() {
            if scanned == MAX_SCANNED {
                listing.truncated = true;
                break;
            }
            let entry = entry.map_err(|_| "library_io")?;
            // This type does not follow symlinks, so they are left out here.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_dir() && !kind.is_file() {
                continue;
            }
            match entry.file_name().into_string() {
                Ok(name) if displayable(&name) => {
                    if kind.is_dir() || format_of(&name).is_some() {
                        listing.entries.push(Entry {
                            name,
                            directory: kind.is_dir(),
                        });
                    }
                }
                _ => listing.unsupported_names += 1,
            }
        }
        listing
            .entries
            .sort_unstable_by(|left, right| left.name.cmp(&right.name));
        if listing.entries.len() > MAX_LISTED {
            listing.entries.truncate(MAX_LISTED);
            listing.truncated = true;
        }
        Ok(listing)
    }

    fn open_beneath(&self, path: &str, extra: OFlag) -> Result<File, &'static str> {
        #[cfg(test)]
        drop(self.hang.blocking_read());
        // Non-blocking so that opening a FIFO returns at once and can be refused.
        let how = OpenHow::new()
            .flags(OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK | extra)
            .resolve(
                ResolveFlag::RESOLVE_BENEATH
                    | ResolveFlag::RESOLVE_NO_SYMLINKS
                    | ResolveFlag::RESOLVE_NO_MAGICLINKS,
            );
        openat2(&self.root, path, how)
            .map(File::from)
            .map_err(|error| match error {
                Errno::ENOENT | Errno::ENOTDIR => "not_found",
                Errno::ELOOP | Errno::EXDEV => "path_refused",
                Errno::EACCES | Errno::EPERM => "permission_denied",
                Errno::ENXIO => "not_a_regular_file",
                Errno::ENOSYS => "unsupported_kernel",
                _ => "library_io",
            })
    }
}

/// Accepts only plain relative paths. The kernel enforces confinement as well.
fn check_path(path: &str) -> Result<(), &'static str> {
    let plain = path
        .strip_suffix('/')
        .unwrap_or(path)
        .split('/')
        .all(|part| !matches!(part, "" | "." | ".."));
    if plain && displayable(path) {
        Ok(())
    } else {
        Err("path_refused")
    }
}

/// Rejects characters that could break a line or reorder terminal output.
fn displayable(text: &str) -> bool {
    !text.chars().any(|character| {
        character.is_control()
            || matches!(
                character,
                '\u{61c}' | '\u{200e}' | '\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

fn format_of(path: &str) -> Option<Format> {
    let extension = Path::new(path).extension()?.to_str()?;
    [
        ("flac", Format::Flac),
        ("mp3", Format::Mp3),
        ("m4a", Format::Mp4),
        ("aac", Format::Aac),
        ("wav", Format::Wav),
    ]
    .into_iter()
    .find_map(|(known, format)| extension.eq_ignore_ascii_case(known).then_some(format))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;
    use std::{fs, os::unix::fs::symlink};

    /// Calls the open directly, so that `check_path` cannot hide a missing flag.
    #[test]
    fn the_kernel_confines_opens_without_the_path_check() {
        let scratch = Scratch::new();
        let root = scratch.0.join("library");
        fs::create_dir_all(root.join("inside")).unwrap();
        fs::write(scratch.0.join("outside.flac"), "").unwrap();
        fs::write(root.join("track.flac"), "").unwrap();
        symlink("track.flac", root.join("link.flac")).unwrap();
        symlink("../outside.flac", root.join("out.flac")).unwrap();
        symlink("inside", root.join("linked")).unwrap();
        let library = Library::open(&root).unwrap();
        let open = |path: &str| library.open_beneath(path, OFlag::empty()).map(drop);

        assert_eq!(open("track.flac"), Ok(()));
        let absolute = root.join("track.flac");
        for path in [
            "..",
            "../outside.flac",
            absolute.to_str().unwrap(),
            "link.flac",
            "out.flac",
            "linked/../track.flac",
        ] {
            assert_eq!(open(path), Err("path_refused"), "{path}");
        }
        // Resolving `..` below the root may instead report a rename race.
        assert!(open("inside/../../outside.flac").is_err());

        let process = Library::open(Path::new("/proc/self")).unwrap();
        let magic = process.open_beneath("cwd", OFlag::empty()).map(drop);
        assert_eq!(magic, Err("path_refused"));
    }

    #[test]
    fn names_that_can_mislead_a_terminal_are_refused() {
        for character in [
            '\n', '\u{1b}', '\u{7f}', '\u{9b}', '\u{61c}', '\u{200e}', '\u{200f}', '\u{2028}',
            '\u{2029}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
        ] {
            let name = format!("a{character}b.flac");
            assert!(!displayable(&name), "{name:?}");
            assert_eq!(check_path(&name), Err("path_refused"), "{name:?}");
        }
        // Right-to-left letters themselves are ordinary names.
        assert!(displayable("\u{5e9}\u{5d9}\u{5e8}.flac"));
    }
}
