// SPDX-License-Identifier: Apache-2.0
//! Only the backup needs a disk. The disk need not allow executions.

use nix::sys::statfs::{statfs, TMPFS_MAGIC};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

pub(super) struct Folder(pub(super) PathBuf);

impl Folder {
    pub(super) fn new() -> Self {
        let temp = std::env::temp_dir();
        Self::below(&[&temp, Path::new("/var/tmp")])
            .or_else(|| Self::below(&[std::env::current_exe().ok()?.parent()?]))
            .expect(
                "a backup needs a writable disk in the temporary folder, /var/tmp or Cargo output",
            )
    }

    fn below(places: &[&Path]) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "cassist-backup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        for &parent in places {
            if statfs(parent).is_ok_and(|found| found.filesystem_type() != TMPFS_MAGIC) {
                let path = parent.join(&name);
                if fs::DirBuilder::new().mode(0o700).create(&path).is_ok() {
                    return Some(Self(path));
                }
            }
        }
        None
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn skips_memory_and_unusable_parent_and_cleans_up() {
    use std::os::unix::fs::PermissionsExt;
    let disk = Folder::new();
    // Even root cannot create a directory below a regular file.
    let file = disk.0.join("file");
    fs::File::create_new(&file).unwrap();
    let path = {
        let folder = Folder::below(&[Path::new("/dev/shm"), &file, &disk.0]).unwrap();
        assert_eq!(folder.0.parent(), Some(disk.0.as_path()));
        assert_eq!(
            fs::metadata(&folder.0).unwrap().permissions().mode() & 0o777,
            0o700
        );
        folder.0.clone()
    };
    assert!(!path.try_exists().unwrap());
}
