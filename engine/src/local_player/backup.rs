// SPDX-License-Identifier: Apache-2.0
//! Cassist has no backup yet, so both commands only say so.
//!
//! What the file was to hold, and how it was made and put back, stays in `backup/` for the
//! version that brings it, and is no part of the program: `command.rs`, `restore.rs`,
//! `source.rs` and `target.rs`. With the time of the pairings as it is counted now, an old file
//! would bring every device back, removed ones too. See `engine/lan.md` before using them.

#[allow(dead_code, reason = "for the version that brings a backup")]
pub(crate) mod spool;
pub(crate) use crate::guard::stopped;

use std::io::{self, Write};

const REFUSED: &str = "\
Cassist has no backup yet. If the disk dies, set Cassist up anew.
A backup file that you already have stays where it is. Nothing was changed.
";

/// Whatever the options are, and without a look at any file.
pub(super) fn refuse() -> ! {
    // Nobody may be listening. The exit status still tells.
    let _ = io::stderr().write_all(REFUSED.as_bytes());
    std::process::exit(2)
}
