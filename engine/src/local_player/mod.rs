// SPDX-License-Identifier: Apache-2.0
//! Private local music player: one server per user and its command-line client.
//!
//! See `docs/local-player.md`. Output is not synchronised with any broadcast.

mod audio;
mod client;
#[cfg(test)]
pub(crate) mod fixture;
mod library;
mod protocol;
pub(crate) mod remote;
mod server;

use std::{borrow::Cow, ffi::OsString, io, path::PathBuf};

const USAGE: &str = "invalid_arguments";

/// Runs one `player` command. Failures print one short category, never a path.
pub fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    dispatch(args).map_err(|category| {
        eprintln!("{}", category.escape_debug());
        io::Error::from(io::ErrorKind::Other)
    })
}

fn dispatch(mut args: impl Iterator<Item = OsString>) -> Result<(), Cow<'static, str>> {
    use protocol::Request;

    let command = args.next().ok_or(USAGE)?;
    let command = command.to_str().ok_or(USAGE)?;
    if command == "serve" {
        server::run(serve_options(args)?)?;
        return Ok(());
    }
    let argument = args
        .next()
        .map(|value| value.into_string().map_err(|_| "path_refused"))
        .transpose()?;
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let request = match (command, argument) {
        ("list", path) => Request::List { path },
        ("play", Some(path)) => Request::Play { path },
        ("pause", None) => Request::Pause {},
        ("resume", None) => Request::Resume {},
        ("stop", None) => Request::Stop {},
        ("next", None) => Request::Next {},
        ("previous", None) => Request::Previous {},
        ("status", None) => Request::Status {},
        ("seek", Some(position)) => Request::Seek {
            milliseconds: position.parse().map_err(|_| USAGE)?,
        },
        _ => return Err(USAGE.into()),
    };
    client::run(&request)
}

struct ServeOptions {
    library: PathBuf,
    audio: audio::Config,
}

fn serve_options(mut args: impl Iterator<Item = OsString>) -> Result<ServeOptions, &'static str> {
    let (mut library, mut device, mut ffmpeg, mut aplay) = (None, None, None, None);
    while let Some(name) = args.next() {
        let slot = match name.to_str() {
            Some("--library") => &mut library,
            Some("--device") => &mut device,
            Some("--ffmpeg") => &mut ffmpeg,
            Some("--aplay") => &mut aplay,
            _ => return Err(USAGE),
        };
        let value = args.next().ok_or(USAGE)?;
        if slot.replace(value).is_some() {
            return Err(USAGE);
        }
    }
    let absolute = |value: Option<OsString>| {
        value
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(USAGE)
    };
    let device = device
        .and_then(|name| name.into_string().ok())
        .filter(|name| {
            (1..=128).contains(&name.len())
                && !name.starts_with('-')
                && !name.chars().any(char::is_control)
        })
        .ok_or(USAGE)?;
    Ok(ServeOptions {
        library: absolute(library)?,
        audio: audio::Config {
            ffmpeg: absolute(ffmpeg)?,
            aplay: absolute(aplay)?,
            device,
        },
    })
}

/// A private directory for one unit test.
#[cfg(test)]
struct Scratch(PathBuf);

#[cfg(test)]
impl Scratch {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "cassist-player-unit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
