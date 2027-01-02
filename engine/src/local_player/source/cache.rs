// SPDX-License-Identifier: Apache-2.0
//! Copies that the service keeps until their place is needed.
//!
//! Each copy is a folder that is complete from the moment it has its name. The
//! player only reads here. While it plays a copy, it holds a shared lock on that
//! folder, and nothing here removes a folder without the exclusive one.

pub(in crate::local_player) use super::fetch::LABEL;
use super::{
    fetch,
    place::{lock_in, Others},
    removal::{self, Removal},
    service::UNREACHABLE,
    shelf, Problem,
};
use crate::{
    audiobookshelf::{Id, Originals, Target, Track},
    local_player::{audio::Origin, library::MAX_NAME},
};
use serde::{de::IgnoredAny, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};

const UNUSABLE: Problem = "\
The folder after --cache cannot be used. It must exist, and you must be allowed to
write there.";
const NOT_EMPTY: Problem = "\
The folder after --cache has other things in it. The service removes old copies there
by itself, so it needs a folder of its own, not one with your music. Nothing was changed.
Your own music still plays. For books, stop the player and make a new folder:
mkdir -p \"$HOME/.cache/cassist-source\"
Start this service again with --cache \"$HOME/.cache/cassist-source\", and then the player
with --source-cache and the same folder. Books are copied again when you play them.";
const IN_USE: Problem = "Another source service uses this cache folder.";
const NO_ROOM: Problem = "\
There is no room for this in the cache. Nothing was kept. Start the source service
with a larger --limit, or stop the copy that plays now and wait a minute.";
const CHANGING: Problem = "This copy is just being removed. Run this again.";
/// Longer than the player takes to answer.
const RECENT: Duration = Duration::from_secs(30);
/// So many of these at a time, since each keeps a file open. Far more than anybody can begin
/// within that time. One more is refused: those that were named are protected until it is over.
const MAX_RECENT: usize = 256;
/// More than 4,096 files with the longest IDs and titles need.
const MAX_LABEL: u64 = 8 * 1024 * 1024;
/// Half of a SHA-256, in hexadecimal digits.
const NAME: usize = 32;

pub(super) struct Cache {
    folder: PathBuf,
    limit: u64,
    /// The copies that were handed out just now, each with the lock that the player takes too. So
    /// they are still there when a player gets to them.
    recent: Mutex<Vec<Named>>,
    /// Locked for as long as this exists.
    _lock: File,
}

/// What a copy is, for when the server cannot tell.
#[derive(Deserialize, Serialize)]
pub(super) struct Label {
    item: String,
    episode: Option<String>,
    pub(super) title: String,
    /// In the order of the server, with the ID and the title of each.
    pub(super) files: Vec<(String, String)>,
}

impl Label {
    fn new(target: &Target, originals: &Originals<'_>) -> Self {
        let file = |track: &Track| {
            let title = track.title.as_deref().map(shelf::without_extension);
            (track.id.as_str().to_owned(), shelf::clean(title))
        };
        Self {
            item: target.item_id().as_str().to_owned(),
            episode: target.episode_id().map(|id| id.as_str().to_owned()),
            title: shelf::clean(originals.title()),
            files: originals.tracks().iter().map(file).collect(),
        }
    }

    fn read(copy: &Path) -> Option<Self> {
        let file = File::open(copy.join(fetch::LABEL)).ok()?;
        let mut bytes = Vec::new();
        file.take(MAX_LABEL).read_to_end(&mut bytes).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub(super) fn is_for(&self, target: &Target) -> bool {
        self.item == target.item_id().as_str()
            && self.episode.as_deref() == target.episode_id().map(Id::as_str)
    }

    pub(super) fn target(&self) -> Option<Target> {
        let item = Id::new(&self.item).ok()?;
        Some(match &self.episode {
            Some(episode) => Target::episode(item, Id::new(episode).ok()?),
            None => Target::book(item),
        })
    }
}

/// How many files the label names.
pub(super) fn files_in(label: File) -> Option<usize> {
    #[derive(Deserialize)]
    struct Named {
        files: Vec<IgnoredAny>,
    }
    let mut bytes = Vec::new();
    label.take(MAX_LABEL).read_to_end(&mut bytes).ok()?;
    let named: Named = serde_json::from_slice(&bytes).ok()?;
    Some(named.files.len())
}

/// What the label says of one file of the copy. Read by the player, which has none of the
/// rest here.
pub(in crate::local_player) fn origin(label: File, file: &str) -> Option<Origin> {
    #[derive(Deserialize)]
    struct Named {
        episode: Option<IgnoredAny>,
        title: String,
        files: Vec<IgnoredAny>,
    }
    let mut bytes = Vec::new();
    label.take(MAX_LABEL).read_to_end(&mut bytes).ok()?;
    let named: Named = serde_json::from_slice(&bytes).ok()?;
    let fits = named.title.len() <= MAX_NAME && named.title != shelf::UNTITLED;
    fits.then(|| Origin {
        title: named.title,
        is_episode: named.episode.is_some(),
        part: (named.files.len() > 1).then(|| file.to_owned()),
    })
}

/// A copy that was handed out, with the lock that a player takes too.
struct Named {
    path: PathBuf,
    at: Instant,
    _lock: File,
}

struct Copy {
    path: PathBuf,
    bytes: u64,
    used: SystemTime,
}

impl Cache {
    pub(super) fn open(folder: &Path, limit: u64) -> Result<Self, Problem> {
        let folder = folder.canonicalize().map_err(|_| UNUSABLE)?;
        if !folder.is_dir() {
            return Err(UNUSABLE);
        }
        // Before anything is made in it, and again once nobody else does.
        has_only_copies(&folder)?;
        let lock = lock_in(&folder, Others::MayOpen).map_err(|_| UNUSABLE)?;
        lock.try_lock().map_err(|_| IN_USE)?;
        has_only_copies(&folder)?;
        let cache = Self {
            folder,
            limit,
            recent: Mutex::default(),
            _lock: lock,
        };
        // Left by a service that was killed.
        for path in cache.folders(removal::is_incomplete)? {
            // If one cannot be removed, all others can still be used.
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                removal::remove(&cache.folder, name);
            }
        }
        Ok(cache)
    }

    /// Real folders only. Everything else in here is left alone.
    fn folders(&self, wanted: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>, Problem> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&self.folder).map_err(|_| UNUSABLE)? {
            let entry = entry.map_err(|_| UNUSABLE)?;
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_folder && entry.file_name().to_str().is_some_and(&wanted) {
                found.push(entry.path());
            }
        }
        Ok(found)
    }

    /// The name of its folder, if it is here already. Works also while something else is
    /// being copied.
    pub(super) fn find(&self, target: &Target, originals: &Originals<'_>) -> Option<String> {
        let name = name(target, originals);
        self.hand_out(&self.folder.join(&name)).ok()?;
        Some(name)
    }

    /// The copies whose label can be read, with the names of their folders. The one used
    /// last comes first.
    pub(super) async fn labels(&self) -> Vec<(String, Label)> {
        let copies = self.copies().unwrap_or_default();
        let read = move || {
            let label = |copy: Copy| {
                let name = copy.path.file_name()?.to_str()?.to_owned();
                Some((name, Label::read(&copy.path)?))
            };
            copies.into_iter().filter_map(label).collect()
        };
        fetch::on_disk(read).await.unwrap_or_default()
    }

    /// Of one copy, by the name of its folder.
    pub(super) async fn label(&self, name: &str) -> Option<Label> {
        let path = self.folder.join(name);
        fetch::on_disk(move || Label::read(&path))
            .await
            .ok()
            .flatten()
    }

    /// Whether there is any copy with a label. Reads none.
    pub(super) fn has_labels(&self) -> bool {
        let folders = self.folders(is_name).unwrap_or_default();
        folders.iter().any(|copy| copy.join(fetch::LABEL).is_file())
    }

    /// Whether it is still there. It then stays until the player has it.
    pub(super) fn is_here(&self, name: &str) -> bool {
        self.hand_out(&self.folder.join(name)).is_ok()
    }

    /// Whether the server still has exactly these files.
    pub(super) fn is_of(name_of_copy: &str, target: &Target, originals: &Originals<'_>) -> bool {
        name(target, originals) == name_of_copy
    }

    /// Copies it unless it is here already. Returns the name of its folder. Call it only
    /// once at a time: each call counts on the room that it found. `done` counts bytes.
    pub(super) async fn get(
        &self,
        target: &Target,
        originals: &Originals<'_>,
        done: &Cell<u64>,
    ) -> Result<String, Problem> {
        let name = name(target, originals);
        let label = Label::new(target, originals);
        self.keep(originals, &name, &label, done).await?;
        Ok(name)
    }

    async fn keep(
        &self,
        originals: &Originals<'_>,
        name: &str,
        label: &Label,
        done: &Cell<u64>,
    ) -> Result<(), Problem> {
        let path = self.folder.join(name);
        self.lock_recent()
            .retain(|named| named.at.elapsed() < RECENT);
        if !path.exists() {
            let mut room = Room::new(self)?;
            if originals.bytes().is_some_and(|bytes| bytes > room.most) {
                return Err(NO_ROOM);
            }
            let room = async |bytes| {
                done.set(done.get() + bytes);
                room.take(bytes).await
            };
            let label = serde_json::to_vec(label).ok();
            fetch::copy(originals, &path, &self.folder, label.as_deref(), room).await?;
        }
        self.hand_out(&path)
    }

    fn lock_recent(&self) -> MutexGuard<'_, Vec<Named>> {
        self.recent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hand_out(&self, path: &Path) -> Result<(), Problem> {
        // A removal that nobody waits for any more can still be at it.
        let copy = File::open(path).map_err(|_| CHANGING)?;
        copy.try_lock_shared().map_err(|_| CHANGING)?;
        // It can have been removed between these two steps. From here on it stays.
        let id = |file: File| file.metadata().map(|found| (found.dev(), found.ino()));
        let held = copy.try_clone().and_then(id);
        let found = File::open(path).and_then(id);
        if !matches!((held, found), (Ok(held), Ok(found)) if held == found) {
            return Err(CHANGING);
        }
        // Only the order of removal depends on this.
        let _ = copy.set_modified(SystemTime::now());
        let mut recent = self.lock_recent();
        // Each once.
        recent.retain(|named| named.path != path && named.at.elapsed() < RECENT);
        if recent.len() >= MAX_RECENT {
            return Err(CHANGING);
        }
        recent.push(Named {
            path: path.to_owned(),
            at: Instant::now(),
            _lock: copy,
        });
        Ok(())
    }

    /// The one used last comes first.
    fn copies(&self) -> Result<Vec<Copy>, Problem> {
        let copy = |path: PathBuf| -> io::Result<Copy> {
            let mut bytes = 0;
            for entry in std::fs::read_dir(&path)? {
                bytes += entry?.metadata()?.len();
            }
            let used = path.metadata()?.modified()?;
            Ok(Copy { path, bytes, used })
        };
        let folders = self.folders(is_name)?.into_iter();
        // A damaged one must not keep all others from being used.
        let mut copies: Vec<_> = folders.flat_map(copy).collect();
        copies.sort_by_key(|copy| std::cmp::Reverse(copy.used));
        Ok(copies)
    }
}

pub(super) fn is_name(name: &str) -> bool {
    let digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    name.len() == NAME && name.bytes().all(digit)
}

/// Why there is no copy, in the words for devices.
pub(super) fn refusal(problem: Problem) -> shelf::Refusal {
    match problem {
        NO_ROOM | fetch::FULL | fetch::TOO_LARGE => "source_no_space",
        fetch::TYPE => "unsupported_type",
        UNUSABLE | fetch::DISK => shelf::FAILED,
        _ => UNREACHABLE,
    }
}

/// Other files or timing on the server make another name.
fn name(target: &Target, originals: &Originals<'_>) -> String {
    let mut hash = Sha256::new();
    // The old name began with an ID length, which can never be this large.
    // A label still identifies an older copy, but cannot prove its timing.
    hash.update(b"ABS-layout-v1\0");
    hash.update((originals.tracks().len() as u64).to_le_bytes());
    // Lengths first, so that no two lists look the same.
    let mut add = |text: &str| {
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text);
    };
    add(target.item_id().as_str());
    add(target.episode_id().map_or("", |id| id.as_str()));
    for track in originals.tracks() {
        add(track.id.as_str());
        add(track.title.as_deref().unwrap_or_default());
        add(track.mime_type.as_deref().unwrap_or_default());
    }
    // Two fixed fields per file, in server order. JSON numbers are finite;
    // reserve a NaN for missing values and give both signs of zero one name.
    let seconds = |value: Option<f64>| match value {
        None => u64::MAX,
        Some(0.0) => 0,
        Some(number) => number.to_bits(),
    };
    for &(offset, duration) in &originals.spans {
        hash.update(seconds(offset).to_le_bytes());
        hash.update(seconds(duration).to_le_bytes());
    }
    let digest = hash.finalize();
    let digits = digest[..NAME / 2].iter();
    digits.map(|byte| format!("{byte:02x}")).collect()
}

/// Room for one new copy.
struct Room {
    folder: PathBuf,
    /// Those that can be removed. The last one was used longest ago.
    copies: Vec<Copy>,
    free: u64,
    /// With all of them removed. Checked first, so that a copy that can never fit
    /// removes nothing.
    most: u64,
    taken: u64,
}

impl Room {
    fn new(cache: &Cache) -> Result<Self, Problem> {
        let mut copies = cache.copies()?;
        let held: u64 = copies.iter().map(|copy| copy.bytes).sum();
        copies.retain(|copy| lock(&copy.path).is_some());
        let removable: u64 = copies.iter().map(|copy| copy.bytes).sum();
        Ok(Self {
            folder: cache.folder.clone(),
            copies,
            free: cache.limit.saturating_sub(held),
            most: cache.limit.saturating_sub(held - removable),
            taken: 0,
        })
    }

    async fn take(&mut self, bytes: u64) -> Result<(), Problem> {
        self.taken = self.taken.saturating_add(bytes);
        while self.free < bytes || self.taken > self.most {
            if self.taken > self.most {
                return Err(NO_ROOM);
            }
            let oldest = self.copies.pop().ok_or(NO_ROOM)?;
            let folder = self.folder.clone();
            if fetch::on_disk(move || remove(&oldest.path, &folder)).await? {
                self.free += oldest.bytes;
            } else {
                // It stays, so there can never be that much room.
                self.most = self.most.saturating_sub(oldest.bytes);
            }
        }
        self.free -= bytes;
        Ok(())
    }
}

/// Copies come and go, so this must not be a folder in which somebody keeps music. Hidden
/// files, and what a disk has of its own, are no reason.
fn has_only_copies(folder: &Path) -> Result<(), Problem> {
    for entry in std::fs::read_dir(folder).map_err(|_| UNUSABLE)? {
        let name = entry.map_err(|_| UNUSABLE)?.file_name();
        let is_known = |name: &str| is_name(name) || name.starts_with('.') || name == "lost+found";
        if !name.to_str().is_some_and(is_known) {
            return Err(NOT_EMPTY);
        }
    }
    Ok(())
}

/// `None` if the player uses it.
fn lock(path: &Path) -> Option<File> {
    let copy = File::open(path).ok()?;
    copy.try_lock().ok()?;
    Some(copy)
}

/// `false` if the player uses it, or it cannot be removed.
fn remove(path: &Path, folder: &Path) -> bool {
    remove_with(path, folder, removal::remove)
}

fn remove_with(path: &Path, folder: &Path, how: impl FnOnce(&Path, &str) -> Removal) -> bool {
    let Some(_copy) = lock(path) else {
        return false;
    };
    // Nobody finds half of it, also if this is killed now.
    let name = path.file_name().and_then(|name| name.to_str());
    if !name.is_some_and(|name| removal::is_ours(folder, name)) {
        return false;
    }
    // Drawn anew, since a rest of an earlier one with this name can still be there.
    let Some(gone) = fetch::incomplete_name() else {
        return false;
    };
    let hidden = folder.join(&gone);
    if std::fs::rename(path, &hidden).is_err() {
        return false;
    }
    let removed = how(folder, &gone);
    if removed == Removal::Untouched {
        // Something came just now. It is a copy again, so that it is counted and found.
        let _ = std::fs::rename(&hidden, path);
    }
    // One with missing files never gets its name back, or it would count as complete. The next
    // start tries again to remove it.
    removed == Removal::Gone
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;
    use std::fs;

    #[test]
    fn a_copy_in_use_is_not_removed() {
        let scratch = Scratch::new();
        let copy = scratch.0.join("a".repeat(NAME));
        fs::create_dir(&copy).unwrap();
        fs::write(copy.join("1.flac"), "x").unwrap();
        let playing = File::open(&copy).unwrap();
        playing.try_lock_shared().unwrap();
        assert!(!remove(&copy, &scratch.0));
        assert!(copy.join("1.flac").exists());
        drop(playing);
        assert!(remove(&copy, &scratch.0));
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
    }

    /// After a failed update, an older player reads the copies of a newer service. So neither
    /// may ever lock something else than the folder of the copy, or in another way.
    #[test]
    fn the_lock_of_a_copy_is_an_flock_of_its_folder() {
        use nix::fcntl::{Flock, FlockArg};
        let scratch = Scratch::new();
        let copy = scratch.0.join("a".repeat(NAME));
        fs::create_dir(&copy).unwrap();
        let folder = || File::open(&copy).unwrap();
        let playing = Flock::lock(folder(), FlockArg::LockSharedNonblock).unwrap();
        assert!(!remove(&copy, &scratch.0));
        drop(playing);
        let removing = lock(&copy).unwrap();
        assert!(Flock::lock(folder(), FlockArg::LockSharedNonblock).is_err());
        drop(removing);
        assert!(remove(&copy, &scratch.0));
    }

    /// What is left of one that could not be removed whole never counts as a copy again, and does
    /// not keep the next one with this name from being removed.
    #[test]
    fn half_a_copy_is_none() {
        let scratch = Scratch::new();
        let copy = scratch.0.join("a".repeat(NAME));
        let make = || {
            fs::create_dir(&copy).unwrap();
            fs::write(copy.join("1.flac"), "x").unwrap();
        };
        let left = || fs::read_dir(&scratch.0).unwrap().count();
        for number in 1..=2 {
            make();
            let late = |hidden: &Path| fs::write(hidden.join("late.txt"), "own").unwrap();
            assert!(!remove_with(&copy, &scratch.0, |folder, name| {
                removal::remove_after(folder, name, |_| late(&folder.join(name)))
            }));
            assert!(!copy.exists());
            assert_eq!(left(), number);
        }
        // If nothing is missing, it is a copy as before.
        make();
        assert!(!remove_with(&copy, &scratch.0, |_, _| Removal::Untouched));
        assert!(copy.join("1.flac").exists());
        assert!(remove(&copy, &scratch.0) && !copy.exists());
        // A start leaves what somebody has put there.
        drop(Cache::open(&scratch.0, 10).unwrap());
        assert_eq!(left(), 3);
    }

    /// A disk can show another mode than the one that was asked for.
    #[test]
    fn the_lock_may_have_another_mode_here() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new();
        fs::write(scratch.0.join(".lock"), "").unwrap();
        let open = fs::Permissions::from_mode(0o755);
        fs::set_permissions(scratch.0.join(".lock"), open).unwrap();
        assert!(lock_in(&scratch.0, Others::MustNot).is_err());
        let _cache = Cache::open(&scratch.0, 10).unwrap();
        assert_eq!(Cache::open(&scratch.0, 10).err(), Some(IN_USE));
    }

    #[test]
    fn a_start_removes_only_what_is_incomplete() {
        let scratch = Scratch::new();
        let half = format!("{}0123456789abcdef", fetch::INCOMPLETE);
        let (old, new) = ("a".repeat(NAME), "b".repeat(NAME));
        for name in [&half, &new, &old] {
            fs::create_dir(scratch.0.join(name)).unwrap();
            fs::write(scratch.0.join(name).join("1.flac"), "xyz").unwrap();
        }
        let before = SystemTime::now() - Duration::from_secs(60);
        let folder = File::open(scratch.0.join(&old)).unwrap();
        folder.set_modified(before).unwrap();
        let cache = Cache::open(&scratch.0, 1).unwrap();
        assert!(!scratch.0.join(&half).exists());
        let copies = cache.copies().unwrap();
        let found: Vec<_> = copies.iter().map(|copy| (&copy.path, copy.bytes)).collect();
        let path = |name: &str| cache.folder.join(name);
        assert_eq!(found, [(&path(&new), 3), (&path(&old), 3)]);
        assert_eq!(Cache::open(&scratch.0, 1).err(), Some(IN_USE));
        drop(cache);
        // A folder of the owner is not taken, and nothing in it is touched.
        fs::create_dir(scratch.0.join("Music")).unwrap();
        let half = scratch.0.join(&half);
        fs::create_dir(&half).unwrap();
        fs::remove_file(scratch.0.join(".lock")).unwrap();
        assert_eq!(Cache::open(&scratch.0, 1).err(), Some(NOT_EMPTY));
        assert!(half.exists() && !scratch.0.join(".lock").exists());
    }

    #[test]
    fn makes_room_from_the_oldest_copy_that_nobody_plays() {
        let scratch = Scratch::new();
        let name = |digit: &str| scratch.0.join(digit.repeat(NAME));
        // The first one was used longest ago.
        for (age, digit) in ["a", "b", "c"].into_iter().rev().enumerate() {
            fs::create_dir(name(digit)).unwrap();
            fs::write(name(digit).join("1.flac"), [0; 10]).unwrap();
            let used = SystemTime::now() - Duration::from_secs(60 * (age as u64 + 1));
            let folder = File::open(name(digit)).unwrap();
            folder.set_modified(used).unwrap();
        }
        let left = || ["a", "b", "c"].map(|digit| name(digit).exists());
        let playing = File::open(name("a")).unwrap();
        playing.try_lock_shared().unwrap();
        let cache = Cache::open(&scratch.0, 35).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            // More than there can ever be, so nothing is removed for it.
            let mut room = Room::new(&cache).unwrap();
            assert_eq!(room.most, 25);
            assert_eq!(room.take(26).await, Err(NO_ROOM));
            assert_eq!(left(), [true; 3]);

            let mut room = Room::new(&cache).unwrap();
            assert_eq!(room.take(5).await, Ok(()));
            assert_eq!(left(), [true; 3]);
            assert_eq!(room.take(1).await, Ok(()));
            assert_eq!(left(), [true, false, true]);
            assert_eq!(room.take(19).await, Ok(()));
            assert_eq!(left(), [true, false, false]);
            assert_eq!(room.take(1).await, Err(NO_ROOM));
            assert!(left()[0]);
        });
    }

    /// The player gets to it a moment later, and takes its own lock then.
    #[test]
    fn a_copy_that_was_handed_out_stays() {
        let scratch = Scratch::new();
        let path = scratch.0.join("a".repeat(NAME));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("1.flac"), [0; 10]).unwrap();
        let cache = Cache::open(&scratch.0, 10).unwrap();
        cache.hand_out(&path).unwrap();
        assert_eq!(Room::new(&cache).unwrap().most, 0);
        assert!(!remove(&path, &scratch.0));
        cache.lock_recent().clear();
        assert_eq!(Room::new(&cache).unwrap().most, 10);
        let removing = lock(&path).unwrap();
        assert_eq!(cache.hand_out(&path), Err(CHANGING));
        drop(removing);
        assert!(remove(&path, &scratch.0));
        assert_eq!(cache.hand_out(&path), Err(CHANGING));
    }

    /// Several can begin to play at nearly the same time.
    #[test]
    fn each_copy_that_was_handed_out_stays_for_its_time() {
        let scratch = Scratch::new();
        let paths: Vec<_> = (0..=MAX_RECENT)
            .map(|number| scratch.0.join(format!("{number:0NAME$x}")))
            .collect();
        for path in &paths {
            fs::create_dir(path).unwrap();
            fs::write(path.join("1.flac"), [0; 10]).unwrap();
        }
        let cache = Cache::open(&scratch.0, 10_000).unwrap();
        let is_kept = |path: &PathBuf| lock(path).is_none();
        for path in &paths[..MAX_RECENT] {
            cache.hand_out(path).unwrap();
        }
        assert!(paths[..MAX_RECENT].iter().all(is_kept));
        // The same one again takes no other place. One more is refused, and none is given up.
        cache.hand_out(&paths[0]).unwrap();
        assert_eq!(cache.hand_out(&paths[MAX_RECENT]), Err(CHANGING));
        assert!(paths[..MAX_RECENT].iter().all(is_kept));
        assert!(!is_kept(&paths[MAX_RECENT]));
        // The time of one is over.
        let ended = cache.lock_recent()[0].path.clone();
        cache.lock_recent()[0].at = Instant::now().checked_sub(RECENT).unwrap();
        cache.hand_out(&paths[MAX_RECENT]).unwrap();
        assert!(!is_kept(&ended) && is_kept(&paths[MAX_RECENT]));
    }

    #[test]
    fn a_copy_that_begins_to_play_costs_no_other_one() {
        let scratch = Scratch::new();
        let name = |digit: &str| scratch.0.join(digit.repeat(NAME));
        for (age, digit) in [(2, "a"), (1, "b")] {
            fs::create_dir(name(digit)).unwrap();
            fs::write(name(digit).join("1.flac"), [0; 10]).unwrap();
            let used = SystemTime::now() - Duration::from_secs(60 * age);
            let folder = File::open(name(digit)).unwrap();
            folder.set_modified(used).unwrap();
        }
        let cache = Cache::open(&scratch.0, 20).unwrap();
        let mut room = Room::new(&cache).unwrap();
        let playing = File::open(name("a")).unwrap();
        playing.try_lock_shared().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        // Both would be needed for this.
        assert_eq!(runtime.block_on(room.take(15)), Err(NO_ROOM));
        assert!(name("a").exists() && name("b").exists());
    }

    #[test]
    fn a_copy_tells_what_it_is() {
        let scratch = Scratch::new();
        let folder = |digit: &str| scratch.0.join(digit.repeat(NAME));
        for digit in ["a", "b", "c"] {
            fs::create_dir(folder(digit)).unwrap();
        }
        let label = Label {
            item: "book-1".into(),
            episode: None,
            title: "A Book".into(),
            files: vec![("11".into(), "one".into())],
        };
        let write = |digit: &str, text: &[u8]| {
            fs::write(folder(digit).join(fetch::LABEL), text).unwrap();
        };
        write("a", &serde_json::to_vec(&label).unwrap());
        // One from an older version has none, and one can be damaged.
        write("b", b"{\"item\":");
        let cache = Cache::open(&scratch.0, 10).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let labels = runtime.block_on(cache.labels());
        assert_eq!(labels.len(), 1);
        let (name, found) = &labels[0];
        assert_eq!(
            (name.as_str(), found.title.as_str()),
            (&*"a".repeat(NAME), "A Book")
        );
        let book = Target::book(Id::new("book-1").unwrap());
        assert!(found.is_for(&book) && found.target() == Some(book));
        let episode = Target::episode(Id::new("book-1").unwrap(), Id::new("e").unwrap());
        assert!(!found.is_for(&episode));
    }
}
