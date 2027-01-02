// SPDX-License-Identifier: Apache-2.0
//! Read-only access confined to one library directory opened at startup.

use super::{
    audio::{Folder, Format, Origin, Track, MAX_POSITION_MS},
    remote::title_of_track,
    source::{
        cache::{self, LABEL},
        place,
    },
};
use nix::{
    errno::Errno,
    fcntl::{openat2, OFlag, OpenHow, ResolveFlag},
};
use serde::{Deserialize, Serialize};
use std::{
    cmp,
    ffi::OsString,
    fs::File,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

/// Entries examined per request, whether or not they are playable.
const MAX_SCANNED: usize = 16_384;
/// Entries returned per request, and the most tracks in one queue.
pub(super) const MAX_LISTED: usize = 1_024;

/// What a path of a copy begins with. No path in the library begins with a slash.
pub(super) const COPIES: &str = "/source/";

pub(super) struct Library {
    root: File,
    /// What the source process copied. See `source::cache`.
    copies: Option<Copies>,
    /// Tests hold this for writing to make every open hang.
    #[cfg(test)]
    pub(super) hang: tokio::sync::RwLock<()>,
}

/// Opened each time that it is needed, because it can be emptied, removed and made anew
/// while the player runs: it is only a cache.
struct Copies {
    /// Of the library, resolved at the start. So its storage is not needed here.
    root: Option<PathBuf>,
    folder: PathBuf,
    /// As it was found last.
    missing: AtomicBool,
}

impl Copies {
    fn open(&self) -> Option<File> {
        // Then nobody knows whose files these are. They stay where they are.
        if place::problem().is_some() {
            return None;
        }
        let folder = self.folder.canonicalize().ok();
        let apart = folder
            .zip(self.root.as_ref())
            .filter(|(folder, root)| !folder.starts_with(root) && !root.starts_with(folder));
        let opened = apart.and_then(|(folder, _)| open_root(&folder).ok());
        self.missing.store(opened.is_none(), Ordering::Relaxed);
        opened
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) directory: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listing {
    pub(super) entries: Vec<Entry>,
    /// The directory holds more than one request may scan or return.
    pub(super) truncated: bool,
    /// Entries left out because their names cannot be shown safely.
    pub(super) unsupported_names: usize,
}

/// Longest name shown or played, in bytes. Most file systems allow no more.
pub(super) const MAX_NAME: usize = 255;

/// What `play` was asked for.
pub(super) enum Selection {
    Track(Track),
    /// With a listing that has no entries if the folder holds more than the
    /// queue, or names that cannot be shown.
    Folder(Folder, Option<Listing>),
}

impl Library {
    pub(super) fn open(root: &Path) -> Result<Self, &'static str> {
        Ok(Self {
            root: open_root(root).map_err(|_| "library_unavailable")?,
            copies: None,
            #[cfg(test)]
            hang: tokio::sync::RwLock::new(()),
        })
    }

    pub(super) fn has_copies(&self) -> bool {
        self.copies.is_some()
    }

    /// `root` is that of `open`. The copies must not be in it, where they could be
    /// played without their lock. Whatever is wrong with their folder only keeps them
    /// from being played, for as long as it is so.
    pub(super) fn with_copies(mut self, root: &Path, folder: &Path) -> Self {
        let copies = Copies {
            root: root.canonicalize().ok(),
            folder: folder.to_owned(),
            missing: AtomicBool::new(false),
        };
        copies.open();
        self.copies = Some(copies);
        self
    }

    /// Whether the folder of the copies could not be used when it was last needed. Never
    /// waits for storage.
    pub(super) fn copies_are_missing(&self) -> bool {
        let copies = self.copies.as_ref();
        copies.is_some_and(|copies| copies.missing.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(super) fn select(&self, path: &str) -> Result<Selection, &'static str> {
        self.select_with_warnings(path, &mut None)
    }

    /// Finds a file or a folder to play. The files in a folder are not opened.
    /// Exactly `.` is the root itself; it is no part of any other path.
    pub(super) fn select_with_warnings(
        &self,
        path: &str,
        refused_listing: &mut Option<Listing>,
    ) -> Result<Selection, &'static str> {
        let root = path == ".";
        if !root {
            check_path(path)?;
        }
        let format = format_of(path);
        let folder = if let Some(format) = format {
            let file = self.open_beneath(path, OFlag::O_NOCTTY)?;
            if !file.metadata().map_err(|_| "library_io")?.is_dir() {
                return self.regular(file, format, path).map(Selection::Track);
            }
            file
        } else {
            self.open_raw(path, OFlag::O_DIRECTORY)
                .map_err(|error| match error {
                    Errno::ENOTDIR => "unsupported_type",
                    error => category(error),
                })?
        };
        read_folder(&folder, if root { "" } else { path }, refused_listing)
            .map(|(folder, left_out)| Selection::Folder(folder, left_out))
            .map_err(|error| match error {
                // A folder named like a file, with no music in it.
                "nothing_playable" if format.is_some() => "not_a_regular_file",
                error => error,
            })
    }

    /// Opens what an earlier listing showed, only if it is still the same kind.
    /// The path is `.` for the root.
    pub(super) fn open_listed(
        &self,
        path: &str,
        directory: bool,
    ) -> Result<Selection, &'static str> {
        let root = path == ".";
        if !root {
            check_path(path)?;
        }
        if directory {
            // Anything else than a directory is `not_found` here.
            let folder = self.open_beneath(path, OFlag::O_DIRECTORY)?;
            let (folder, left_out) = read_folder(&folder, if root { "" } else { path }, &mut None)?;
            return Ok(Selection::Folder(folder, left_out));
        }
        let format = format_of(path).ok_or("unsupported_type")?;
        let file = self.open_beneath(path, OFlag::O_NOCTTY)?;
        if file.metadata().map_err(|_| "library_io")?.is_dir() {
            return Err("not_found");
        }
        self.regular(file, format, path).map(Selection::Track)
    }

    /// Folders and playable files of one folder, in playing order. The path is
    /// `.` for the root.
    pub(super) fn browse(&self, path: &str) -> Result<Listing, &'static str> {
        if path != "." {
            check_path(path)?;
        }
        let directory = self.open_beneath(path, OFlag::O_DIRECTORY)?;
        scan(&directory, true, natural_order)
    }

    pub(super) fn track(&self, path: &str) -> Result<Track, &'static str> {
        check_path(path)?;
        let format = format_of(path).ok_or("unsupported_type")?;
        self.regular(self.open_beneath(path, OFlag::O_NOCTTY)?, format, path)
    }

    pub(super) fn list(&self, path: Option<&str>) -> Result<Listing, &'static str> {
        if let Some(path) = path {
            check_path(path)?;
        }
        let directory = self.open_beneath(path.unwrap_or("."), OFlag::O_DIRECTORY)?;
        scan(&directory, true, str::cmp)
    }

    fn regular(&self, file: File, format: Format, path: &str) -> Result<Track, &'static str> {
        if !file.metadata().map_err(|_| "library_io")?.is_file() {
            return Err("not_a_regular_file");
        }
        Ok(Track {
            file,
            format,
            label: path.to_owned(),
            origin: self.origin(path),
        })
    }

    /// Nothing depends on it, so whatever is wrong with it only leaves it out.
    fn origin(&self, path: &str) -> Option<Origin> {
        let (copy, _) = path.rsplit_once('/').filter(|_| path.starts_with(COPIES))?;
        let label = self.open_beneath(&format!("{copy}/{LABEL}"), OFlag::O_NOCTTY);
        let label = label.ok()?;
        if !label.metadata().ok()?.is_file() {
            return None;
        }
        cache::origin(label, title_of_track(path))
    }

    fn open_beneath(&self, path: &str, extra: OFlag) -> Result<File, &'static str> {
        self.open_raw(path, extra).map_err(category)
    }

    fn open_raw(&self, path: &str, extra: OFlag) -> Result<File, Errno> {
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
        if let Some(path) = path.strip_prefix(COPIES) {
            let copies = self.copies.as_ref().and_then(Copies::open);
            return openat2(copies.ok_or(Errno::ENOENT)?, path, how).map(File::from);
        }
        openat2(&self.root, path, how).map(File::from)
    }
}

fn open_root(root: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OFlag::O_DIRECTORY.bits())
        .open(root)
}

/// The files to play in a directory already opened, in order. The listing has no
/// entries, and is there only if something was left out.
fn read_folder(
    directory: &File,
    path: &str,
    refused_listing: &mut Option<Listing>,
) -> Result<(Folder, Option<Listing>), &'static str> {
    // First, so that the names below stay until they are played.
    let in_use = match path.starts_with(COPIES) {
        true => {
            let folder = directory.try_clone().map_err(|_| "library_io")?;
            // Being removed right now.
            folder.try_lock_shared().map_err(|_| "not_found")?;
            Some(folder)
        }
        false => None,
    };
    let mut listing = scan(directory, false, natural_order)?;
    let partial = listing.truncated || listing.unsupported_names > 0;
    let names: Vec<_> = listing.entries.drain(..).map(|entry| entry.name).collect();
    if names.is_empty() {
        *refused_listing = partial.then_some(listing);
        return Err("nothing_playable");
    }
    let folder = Folder {
        path: path.trim_end_matches('/').to_owned(),
        names,
        truncated: listing.truncated,
        start: (0, 0),
        in_use,
    };
    Ok((folder, partial.then_some(listing)))
}

impl Folder {
    /// Ignored if there is no such place: the names are not those that it was made for.
    pub(super) fn begin_at(&mut self, start: Option<(usize, u64)>) {
        let fits = |(file, position): &(usize, u64)| {
            *file < self.names.len() && *position <= MAX_POSITION_MS
        };
        self.start = start.filter(fits).unwrap_or_default();
    }
}

fn category(error: Errno) -> &'static str {
    match error {
        Errno::ENOENT | Errno::ENOTDIR => "not_found",
        Errno::ELOOP | Errno::EXDEV => "path_refused",
        Errno::EACCES | Errno::EPERM => "permission_denied",
        Errno::ENXIO => "not_a_regular_file",
        Errno::ENOSYS => "unsupported_kernel",
        _ => "library_io",
    }
}

/// Reads a directory already opened, never its name again. Leaves out what is
/// neither playable nor, if they are wanted, a directory.
fn scan(
    directory: &File,
    directories: bool,
    order: impl Fn(&str, &str) -> cmp::Ordering,
) -> Result<Listing, &'static str> {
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
        let Some(name) = supported_name(entry.file_name()) else {
            listing.unsupported_names += 1;
            continue;
        };
        if kind.is_dir() && directories || kind.is_file() && format_of(&name).is_some() {
            listing.retain_first(
                Entry {
                    name,
                    directory: kind.is_dir(),
                },
                &order,
            );
        }
    }
    listing
        .entries
        .sort_unstable_by(|a, b| order(&a.name, &b.name));
    Ok(listing)
}

fn supported_name(name: OsString) -> Option<String> {
    name.into_string()
        .ok()
        .filter(|name| name.len() <= MAX_NAME && displayable(name))
}

impl Listing {
    // Only build a max heap on the first overflow. Its root is the last
    // name we would return, so later winners replace it without growing the vector.
    fn retain_first(&mut self, entry: Entry, order: impl Fn(&str, &str) -> cmp::Ordering) {
        let entries = &mut self.entries;
        if entries.len() < MAX_LISTED {
            entries.push(entry);
            return;
        }
        // Scan ceiling truncation is set only when the scan stops.
        if !self.truncated {
            self.truncated = true;
            for parent in (0..entries.len() / 2).rev() {
                sift_down(entries, parent, &order);
            }
        }
        if order(&entry.name, &entries[0].name).is_lt() {
            entries[0] = entry;
            sift_down(entries, 0, &order);
        }
    }
}

fn sift_down(
    entries: &mut [Entry],
    mut parent: usize,
    order: impl Fn(&str, &str) -> cmp::Ordering,
) {
    let less = |a: &Entry, b: &Entry| order(&a.name, &b.name).is_lt();
    while parent < entries.len() / 2 {
        let mut child = 2 * parent + 1;
        if child + 1 < entries.len() && less(&entries[child], &entries[child + 1]) {
            child += 1;
        }
        if !less(&entries[parent], &entries[child]) {
            break;
        }
        entries.swap(parent, child);
        parent = child;
    }
}

/// Compares names as people do: runs of ASCII digits by value, so `2` comes
/// before `10`, and letters without regard to case. Names that differ only in
/// case or leading zeros fall back to the order of their bytes.
pub(super) fn natural_order(left: &str, right: &str) -> cmp::Ordering {
    let digits = |text: &str| {
        text.bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let (mut a, mut b) = (left, right);
    loop {
        let (a_digits, b_digits) = (digits(a), digits(b));
        let (order, a_rest, b_rest) = if a_digits > 0 && b_digits > 0 {
            let (a_number, a_rest) = a.split_at(a_digits);
            let (b_number, b_rest) = b.split_at(b_digits);
            let a_number = a_number.trim_start_matches('0');
            let b_number = b_number.trim_start_matches('0');
            // Any length of number, without overflow.
            let order = (a_number.len(), a_number).cmp(&(b_number.len(), b_number));
            (order, a_rest, b_rest)
        } else {
            let (mut a_rest, mut b_rest) = (a.chars(), b.chars());
            let (Some(x), Some(y)) = (a_rest.next(), b_rest.next()) else {
                return a.len().cmp(&b.len()).then_with(|| left.cmp(right));
            };
            let order = x.to_lowercase().cmp(y.to_lowercase());
            (order, a_rest.as_str(), b_rest.as_str())
        };
        if order.is_ne() {
            return order;
        }
        (a, b) = (a_rest, b_rest);
    }
}

/// Accepts only plain relative paths. The kernel enforces confinement as well.
fn check_path(path: &str) -> Result<(), &'static str> {
    let path = path.strip_prefix(COPIES).unwrap_or(path);
    let plain = path
        .strip_suffix('/')
        .unwrap_or(path)
        .split('/')
        .all(|part| !matches!(part, "" | "." | "..") && part.len() <= MAX_NAME);
    if plain && displayable(path) {
        Ok(())
    } else {
        Err("path_refused")
    }
}

/// Rejects characters that could break a line or reorder terminal output.
pub(super) fn displayable(text: &str) -> bool {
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
        // The same container. Audio books have this name.
        ("m4b", Format::Mp4),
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

    #[test]
    fn bounded_selection_matches_sorting_every_name() {
        fn check(order: impl Fn(&str, &str) -> cmp::Ordering) {
            let mut listing = Listing {
                entries: Vec::new(),
                truncated: false,
                unsupported_names: 0,
            };
            let mut all = Vec::new();
            for name in (0..MAX_LISTED).rev().map(|i| format!("z{i}.wav")).chain(
                [
                    "z99999.wav",
                    "A2.wav",
                    "a02.wav",
                    "A10.wav",
                    "a2.wav",
                    "A002.wav",
                ]
                .map(String::from),
            ) {
                all.push(name.clone());
                listing.retain_first(
                    Entry {
                        name,
                        directory: false,
                    },
                    &order,
                );
                assert_eq!(listing.entries.len(), all.len().min(MAX_LISTED));
                assert_eq!(listing.truncated, all.len() > MAX_LISTED);
            }
            all.sort_unstable_by(|a, b| order(a, b));
            listing
                .entries
                .sort_unstable_by(|a, b| order(&a.name, &b.name));
            assert!(listing
                .entries
                .iter()
                .map(|e| &e.name)
                .eq(all.iter().take(MAX_LISTED)));
        }
        check(natural_order);
        check(str::cmp);
    }

    #[test]
    fn full_scan_counts_unsupported_names_and_keeps_directory_filter() {
        let scratch = Scratch::new();
        for i in 0..=MAX_LISTED {
            fs::write(scratch.0.join(format!("track{i}.wav")), "").unwrap();
        }
        fs::create_dir(scratch.0.join("A")).unwrap();
        fs::create_dir(scratch.0.join("bad\nname")).unwrap();
        let directory = open_root(&scratch.0).unwrap();
        for directories in [false, true] {
            let listing = scan(&directory, directories, natural_order).unwrap();
            assert!(listing.truncated);
            assert_eq!(listing.unsupported_names, 1);
            assert_eq!(listing.entries.len(), MAX_LISTED);
            assert_eq!(listing.entries[0].directory, directories);
            assert_eq!(
                listing.entries[0].name,
                if directories { "A" } else { "track0.wav" }
            );
        }
    }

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
    fn copies_are_found_only_by_their_own_paths() {
        let scratch = Scratch::new();
        let (root, copies) = (scratch.0.join("library"), scratch.0.join("copies"));
        for folder in [root.join("source"), copies.join("book")] {
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("1.flac"), "").unwrap();
        }
        fs::write(scratch.0.join("outside.flac"), "").unwrap();
        symlink("../outside.flac", copies.join("link.flac")).unwrap();
        let found = |library: &Library, path: &str| library.select(path).map(drop);
        let without = Library::open(&root).unwrap();
        assert_eq!(found(&without, "/source/book"), Err("not_found"));
        assert_eq!(found(&without, "source"), Ok(()));

        let library = without.with_copies(&root, &copies);
        assert_eq!(found(&library, "/source/book"), Ok(()));
        assert_eq!(found(&library, "/source/book/1.flac"), Ok(()));
        for path in [
            "/source",
            "/source/",
            "/source/.",
            "/source//book",
            "/source/../library/source",
            "/source/book/../../outside.flac",
            "/source/source//source/book",
            "/source/link.flac",
            "//source/book",
            "/book",
        ] {
            assert_eq!(found(&library, path), Err("path_refused"), "{path}");
        }
        // The library itself has neither the copies nor their prefix.
        for path in ["book", "source/book", "copies"] {
            assert_eq!(found(&library, path), Err("not_found"), "{path}");
        }

        // It is locked for as long as its names are kept, and not found if it is
        // being removed.
        let removes = || File::open(copies.join("book")).unwrap();
        let playing = library.select("/source/book");
        assert!(removes().try_lock().is_err());
        // Also a service of another version sees it: this kind and place never change.
        let only = nix::fcntl::FlockArg::LockExclusiveNonblock;
        assert!(nix::fcntl::Flock::lock(removes(), only).is_err());
        drop(playing);
        let removing = removes();
        removing.try_lock().unwrap();
        assert_eq!(found(&library, "/source/book"), Err("not_found"));
    }

    #[test]
    fn a_file_of_a_copy_knows_its_book() {
        let scratch = Scratch::new();
        let (root, copies) = (scratch.0.join("library"), scratch.0.join("copies"));
        for folder in [&root, &copies.join("book")] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("1 one.flac"), "").unwrap();
        }
        let library = Library::open(&root).unwrap();
        let library = library.with_copies(&root, &copies);
        let origin = |path: &str| {
            let origin = library.track(path).ok().unwrap().origin?;
            Some((origin.title, origin.is_episode, origin.part))
        };
        let copied = |label: &str| {
            fs::write(copies.join("book").join(LABEL), label).unwrap();
            origin("/source/book/1 one.flac")
        };
        // One from an older version has no label.
        assert_eq!(origin("/source/book/1 one.flac"), None);
        let label = |title: &str, episode: &str, files: &str| {
            format!(r#"{{"item":"i","episode":{episode},"title":"{title}","files":[{files}]}}"#)
        };
        let (one, two) = (r#"["1","one"]"#, r#"["1","one"],["2","two"]"#);
        assert_eq!(
            copied(&label("A Book", "null", two)),
            Some(("A Book".into(), false, Some("one".into())))
        );
        assert_eq!(
            copied(&label("A Book", "null", one)),
            Some(("A Book".into(), false, None))
        );
        assert_eq!(
            copied(&label("A Talk", r#""e1""#, one)),
            Some(("A Talk".into(), true, None))
        );
        // The server had no title for it, or the label is damaged.
        assert_eq!(copied(&label("Untitled", "null", one)), None);
        assert_eq!(copied("{"), None);
        fs::remove_file(copies.join("book").join(LABEL)).unwrap();
        // Nor one that lies elsewhere.
        let good = label("A Book", "null", one);
        fs::write(scratch.0.join("elsewhere"), &good).unwrap();
        symlink("../../elsewhere", copies.join("book").join(LABEL)).unwrap();
        assert_eq!(origin("/source/book/1 one.flac"), None);
        fs::remove_file(copies.join("book").join(LABEL)).unwrap();
        assert!(copied(&good).is_some());
        let long = label(&"x".repeat(MAX_NAME + 1), "null", one);
        assert_eq!(copied(&long), None);
        // Music of the owner has none, whatever lies beside it.
        fs::create_dir(root.join("book")).unwrap();
        fs::write(root.join("book/1 one.flac"), "").unwrap();
        fs::write(root.join("book").join(LABEL), &good).unwrap();
        assert_eq!(origin("book/1 one.flac"), None);
    }

    /// Somebody can empty a cache at any time.
    #[test]
    fn a_folder_of_copies_can_go_and_come_back() {
        let scratch = Scratch::new();
        let (root, copies) = (scratch.0.join("library"), scratch.0.join("copies"));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("own.flac"), "").unwrap();
        let library = Library::open(&root).unwrap().with_copies(&root, &copies);
        let found = |path: &str| (library.select(path).err(), library.copies_are_missing());
        for _ in 0..2 {
            assert_eq!(found("/source/book"), (Some("not_found"), true));
            assert_eq!(found("own.flac").0, None);
            fs::create_dir_all(copies.join("book")).unwrap();
            fs::write(copies.join("book/1.flac"), "").unwrap();
            assert_eq!(found("/source/book"), (None, false));
            fs::remove_dir_all(&copies).unwrap();
        }
        // It may not be replaced by a way into the library either.
        symlink(&root, &copies).unwrap();
        assert_eq!(found("/source/own.flac"), (Some("not_found"), true));
    }

    #[test]
    fn copies_inside_the_library_are_refused() {
        let scratch = Scratch::new();
        let inside = scratch.0.join("library/copies");
        fs::create_dir_all(&inside).unwrap();
        let root = scratch.0.join("library");
        for (root, copies) in [(&root, &inside), (&root, &root), (&inside, &root)] {
            fs::create_dir_all(copies.join("book")).unwrap();
            fs::write(copies.join("book/1.flac"), "").unwrap();
            let library = Library::open(root).unwrap().with_copies(root, copies);
            assert!(library.copies_are_missing());
            assert_eq!(library.select("/source/book").err(), Some("not_found"));
        }
    }

    #[test]
    fn a_folder_is_played_in_natural_order() {
        let sorted = [
            "",
            "1",
            "01 a",
            "1 b",
            "2",
            "10",
            "99999999999999999999999",
            "100000000000000000000000",
            "a",
            "B",
            "b",
            "Track 2.flac",
            "track 9.flac",
            "Track 10.flac",
            "track 10b.flac",
            "\u{c9}t\u{e9} 2",
            "\u{e9}t\u{e9} 10",
        ];
        for (at, left) in sorted.iter().enumerate() {
            for (other, right) in sorted.iter().enumerate() {
                assert_eq!(
                    natural_order(left, right),
                    at.cmp(&other),
                    "{left:?} {right:?}"
                );
            }
        }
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
        // Some network shares count characters, not bytes, and so allow these.
        // The file systems of a test machine do not.
        let listed = |stem: &str| supported_name(format!("{stem}.flac").into());
        assert!(listed(&"x".repeat(250)).is_some());
        assert!(listed(&"x".repeat(251)).is_none());
        assert!(listed(&"\u{66f2}".repeat(83)).is_some());
        assert!(listed(&"\u{66f2}".repeat(90)).is_none());
        assert!(listed("a\nb").is_none());
        let not_utf8 = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
        assert!(supported_name(not_utf8).is_none());
        let name = |length: usize| format!("a/{}.flac", "x".repeat(length - 5));
        assert_eq!(check_path(&name(MAX_NAME)), Ok(()));
        assert_eq!(check_path(&name(MAX_NAME + 1)), Err("path_refused"));
        // Right-to-left letters themselves are ordinary names.
        assert!(displayable("\u{5e9}\u{5d9}\u{5e8}.flac"));
    }
}
