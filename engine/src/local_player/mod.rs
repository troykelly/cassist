// SPDX-License-Identifier: Apache-2.0
//! Private local music player: one server per user and its command-line client.
//!
//! See `docs/local-player.md`. Output is not synchronised with any broadcast.

pub(crate) mod audio;
pub(crate) mod backup;
mod capabilities;
pub(crate) mod client;
#[cfg(test)]
pub(crate) mod fixture;
mod library;
pub(crate) mod preparing;
pub(crate) mod protocol;
pub(crate) mod remote;
pub(crate) mod server;
mod source;
pub(crate) mod volume;

use crate::guard::{announce, confine, confirm, identity, lan, listener, owner};
use crate::speaker_stream::Address;
use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};
use zeroize::Zeroizing;

/// Reads a private file of this user, or nothing if there is none.
pub(crate) fn read_private_file(
    folder: &OwnedFd,
    name: &str,
    owner: u32,
    most: usize,
) -> Result<Option<Zeroizing<Vec<u8>>>, ()> {
    let read = identity::read_private(folder, name, owner, most);
    read.map_err(drop)
}

/// Returns only once the new content would survive a power cut.
pub(crate) fn replace_private_file(
    folder: &OwnedFd,
    temporary: &str,
    name: &str,
    owner: u32,
    bytes: &[u8],
) -> Result<(), ()> {
    identity::replace_private(folder, temporary, name, owner, bytes).map_err(drop)
}

const USAGE: &str = "invalid_arguments";

/// `aplay` with the same limits as in the player, for the speaker program. Only for a
/// `plughw:` device. It ends with the thread that starts it.
pub(crate) fn limited_aplay(aplay: &Path) -> Command {
    let mut command = Command::new(confine::THIS_PROGRAM);
    command
        .args(confine::arguments(confine::OUTPUT, &[]))
        .arg(aplay);
    command
}

/// Why it is gone, in the words of the player.
pub(crate) fn aplay_failure(status: Option<ExitStatus>) -> &'static str {
    audio::output_error(status).category()
}

/// Runs one `player` command. Failures print one short category, never a path.
/// The commands about pairing print sentences for the owner instead.
pub fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut args = args.peekable();
    let command = args.peek().and_then(|name| name.to_str());
    if command == Some(confine::MODE) {
        confine::run(args.skip(1));
    }
    if command == Some(confine::PROBE) {
        confine::probe(args.skip(1));
    }
    match command {
        Some("backup") => return backup::command::run(args.skip(1)),
        Some("restore") => return backup::restore::run(args.skip(1)),
        Some("source") => return source::run(args.skip(1)),
        _ => {}
    }
    if let Some(command) = command.and_then(owner::Command::named) {
        args.next();
        return owner::run(command, args);
    }
    dispatch(args).map_err(|category| {
        // A closed standard error must not turn this into a panic.
        let _ = writeln!(io::stderr(), "{}", category.escape_debug());
        io::Error::from(io::ErrorKind::Other)
    })
}

fn dispatch(mut args: impl Iterator<Item = OsString>) -> Result<(), Cow<'static, str>> {
    use protocol::Request;

    let command = args.next().ok_or(USAGE)?;
    let command = command.to_str().ok_or(USAGE)?;
    if command == "serve" {
        // Before anything that can start a thread or a child, and always.
        let passed = listener::take();
        let options = serve_options(args)?;
        server::run(options, passed)?;
        return Ok(());
    }
    if command == "capabilities" {
        return match args.next() {
            None => Ok(capabilities::run()?),
            Some(_) => Err(USAGE.into()),
        };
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
        ("play", Some(path)) => Request::Play { path, start: None },
        ("pause", None) => Request::Pause {},
        ("resume", None) => Request::Resume {},
        ("stop", None) => Request::Stop {},
        ("next", None) => Request::Next {},
        ("previous", None) => Request::Previous {},
        ("status", None) => Request::Status {},
        ("seek", Some(position)) => Request::Seek {
            milliseconds: position.parse().map_err(|_| USAGE)?,
        },
        ("repeat", Some(mode)) => Request::Repeat {
            mode: match mode.as_str() {
                "off" => audio::Repeat::Off,
                "all" => audio::Repeat::All,
                "one" => audio::Repeat::One,
                _ => return Err(USAGE.into()),
            },
        },
        ("shuffle", Some(mode)) => Request::Shuffle {
            on: match mode.as_str() {
                "on" => true,
                "off" => false,
                _ => return Err(USAGE.into()),
            },
        },
        ("volume", Some(percent)) => Request::Volume {
            percent: percent
                .parse::<u8>()
                .ok()
                .and_then(|percent| percent.try_into().ok())
                .ok_or(USAGE)?,
        },
        _ => return Err(USAGE.into()),
    };
    client::run(&request)
}

struct ServeOptions {
    library: PathBuf,
    /// Where the source process keeps its copies.
    copies: Option<PathBuf>,
    audio: audio::Config,
    /// Network control. Off without its options.
    lan: Option<LanOptions>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LanOptions {
    /// Where the key, the certificate and the pairings are kept.
    pub(crate) state: PathBuf,
    pub(crate) listener: LanListener,
    /// Tell the network that this player is here. A first step for tests.
    pub(crate) announce: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LanListener {
    Address(SocketAddr),
    /// Already open, and passed by systemd. It decides the address.
    Systemd,
    /// Network control is off, but there can be a key. So its folder is kept shut, and
    /// the helpers keep their limits.
    None,
}

fn serve_options(mut args: impl Iterator<Item = OsString>) -> Result<ServeOptions, &'static str> {
    let (mut library, mut device, mut ffmpeg, mut aplay) = (None, None, None, None);
    let mut speakers = None;
    let mut copies = None;
    let (mut state, mut lan_address, mut lan_listener) = (None, None, None);
    let mut announce = false;
    while let Some(name) = args.next() {
        let slot = match name.to_str() {
            Some("--library") => &mut library,
            Some("--device") => &mut device,
            Some("--ffmpeg") => &mut ffmpeg,
            Some("--aplay") => &mut aplay,
            Some("--speakers") => &mut speakers,
            Some("--source-cache") => &mut copies,
            Some("--state") => &mut state,
            Some("--lan-address") => &mut lan_address,
            Some("--lan-listener") => &mut lan_listener,
            Some("--announce") if !announce => {
                announce = true;
                continue;
            }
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
    let sink = match (speakers, device, aplay) {
        (Some(address), None, None) => audio::Sink::Speakers(speakers_address(&address)?),
        (None, device, aplay) => audio::Sink::Card {
            aplay: absolute(aplay)?,
            device: device_name(device)?,
        },
        _ => return Err("speakers_or_device"),
    };
    Ok(ServeOptions {
        library: absolute(library)?,
        copies: match copies {
            Some(copies) => Some(absolute(Some(copies))?),
            None => None,
        },
        audio: audio::Config {
            ffmpeg: absolute(ffmpeg)?,
            sink,
            helpers: audio::Helpers::default(),
        },
        lan: lan_options(state, lan_address, lan_listener, announce)?,
    })
}

fn speakers_address(value: &OsStr) -> Result<Address, &'static str> {
    value
        .to_str()
        .and_then(|value| Address::new(value.parse().ok()?))
        .ok_or("speakers_address_refused")
}

fn device_name(device: Option<OsString>) -> Result<String, &'static str> {
    device
        .and_then(|name| name.into_string().ok())
        .filter(|name| {
            (1..=128).contains(&name.len())
                && !name.starts_with('-')
                && !name.chars().any(char::is_control)
        })
        .ok_or(USAGE)
}

fn lan_options(
    state: Option<OsString>,
    address: Option<OsString>,
    listener: Option<OsString>,
    announce: bool,
) -> Result<Option<LanOptions>, &'static str> {
    if announce && address.is_none() {
        return Err(announce::Refused::NeedsAddress.category());
    }
    let listener = match (address, listener) {
        (None, None) if state.is_none() => return Ok(None),
        (None, None) => return Err("lan_listener_missing"),
        (Some(_), Some(_)) => return Err("lan_listener_ambiguous"),
        (Some(address), None) => LanListener::Address(lan_address(&address)?),
        (None, Some(source)) if source == "systemd" => LanListener::Systemd,
        (None, Some(source)) if source == "none" => LanListener::None,
        (None, Some(_)) => return Err("lan_listener_unknown"),
    };
    let state = PathBuf::from(state.ok_or("state_option_missing")?);
    if !state.is_absolute() {
        return Err("state_directory_refused");
    }
    if let (true, LanListener::Address(address)) = (announce, &listener) {
        // The certificate and the announcement know one address.
        if address.ip().is_unspecified() {
            return Err(announce::Refused::NeedsAddress.category());
        }
        announce::check(address.ip()).map_err(announce::Refused::category)?;
    }
    Ok(Some(LanOptions {
        state,
        listener,
        announce,
    }))
}

fn lan_address(value: &OsStr) -> Result<SocketAddr, &'static str> {
    let address = value.to_str().and_then(|value| value.parse().ok());
    let address: SocketAddr = address.ok_or("lan_address_invalid")?;
    if address.ip().is_unspecified() {
        return listens_everywhere(address);
    }
    private_address(address)
}

/// All addresses of this computer. The service then lets in only who is at home.
pub(crate) fn listens_everywhere(address: SocketAddr) -> Result<SocketAddr, &'static str> {
    match address.port() {
        ..1024 => Err("lan_port_refused"),
        _ => Ok(address),
    }
}

/// One address that the LAN service can listen on, and that a certificate can
/// name. It accepts the same ones, and refuses all others later.
pub(crate) fn private_address(address: SocketAddr) -> Result<SocketAddr, &'static str> {
    let private = match address.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        // A link-local one means nothing without the name of an interface.
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    };
    let scoped = matches!(address, SocketAddr::V6(v6) if v6.scope_id() != 0);
    if !private || scoped {
        return Err("lan_address_not_private");
    }
    if address.port() < 1024 {
        return Err("lan_port_refused");
    }
    Ok(address)
}

/// A private directory for one unit test.
#[cfg(test)]
pub(crate) struct Scratch(pub(crate) PathBuf);

#[cfg(test)]
impl Scratch {
    pub(crate) fn new() -> Self {
        Self::below(&std::env::temp_dir())
    }

    /// A backup into memory is refused, and on some systems `/tmp` is in memory.
    fn on_disk() -> Self {
        let program = std::env::current_exe().unwrap();
        // The last one is below the target folder of Cargo.
        let places = [
            std::env::temp_dir(),
            "/var/tmp".into(),
            program.parent().unwrap().to_owned(),
        ];
        let is_on_disk = |place: &&PathBuf| {
            std::fs::File::open(place).is_ok_and(|place| !backup::spool::in_memory(&place))
        };
        let place = places.iter().find(is_on_disk);
        Self::below(place.unwrap_or_else(|| {
            panic!("this test needs a folder on a disk, but these are in memory: {places:?}")
        }))
    }

    /// As the runtime folder of a user is.
    pub(crate) fn in_memory() -> Self {
        Self::below(std::path::Path::new("/dev/shm"))
    }

    fn below(parent: &std::path::Path) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = parent.join(format!(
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
        // A failed test can leave a folder closed, which could not be removed then.
        fn open_up(path: &std::path::Path) {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir()) {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
                let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
                entries.for_each(|entry| open_up(&entry.path()));
            }
        }
        open_up(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: [&str; 8] = [
        "--library",
        "/music",
        "--device",
        "default",
        "--ffmpeg",
        "/bin/ffmpeg",
        "--aplay",
        "/bin/aplay",
    ];

    fn lan(extra: &[&str]) -> Result<Option<LanOptions>, &'static str> {
        let args = PLAYER.iter().chain(extra).map(OsString::from);
        serve_options(args).map(|options| options.lan)
    }

    #[test]
    fn sound_goes_to_a_card_or_to_speakers_but_not_both() {
        const BASE: [&str; 4] = ["--library", "/music", "--ffmpeg", "/bin/ffmpeg"];
        let sink = |extra: &[&str]| {
            let args = BASE.iter().chain(extra).map(OsString::from);
            serve_options(args).map(|options| options.audio.sink)
        };
        let address = Address::new("192.168.1.20:5004".parse().unwrap()).unwrap();
        let speakers = ["--speakers", "192.168.1.20:5004"];
        assert_eq!(sink(&speakers), Ok(audio::Sink::Speakers(address)));
        for card in [["--device", "default"], ["--aplay", "/bin/aplay"]] {
            assert_eq!(sink(&[speakers, card].concat()), Err("speakers_or_device"));
            assert_eq!(sink(&card), Err(USAGE));
        }
        assert_eq!(sink(&[]), Err(USAGE));
        for refused in ["", "192.168.1.20", "192.0.2.1:5004", "[fd00::1]:5004"] {
            let result = sink(&["--speakers", refused]);
            assert_eq!(result, Err("speakers_address_refused"), "{refused}");
        }
    }

    #[test]
    fn network_control_is_off_without_its_options() {
        assert_eq!(lan(&[]), Ok(None));
    }

    #[test]
    fn takes_one_private_address_or_the_listener_of_systemd() {
        for address in [
            "192.168.1.20:8443",
            "10.0.0.2:1024",
            "172.16.0.1:65535",
            "169.254.3.4:8443",
            "127.0.0.1:8443",
            "[fd00::1]:8443",
            "[::1]:8443",
            "[::]:8443",
            "0.0.0.0:8443",
        ] {
            assert_eq!(
                lan(&["--state", "/state", "--lan-address", address]),
                Ok(Some(LanOptions {
                    state: "/state".into(),
                    listener: LanListener::Address(address.parse().unwrap()),
                    announce: false,
                })),
                "{address}"
            );
        }
        assert_eq!(
            lan(&["--lan-listener", "systemd", "--state", "/state"]),
            Ok(Some(LanOptions {
                state: "/state".into(),
                listener: LanListener::Systemd,
                announce: false,
            }))
        );
        assert_eq!(
            lan(&["--lan-listener", "none", "--state", "/state"]),
            Ok(Some(LanOptions {
                state: "/state".into(),
                listener: LanListener::None,
                announce: false,
            }))
        );
    }

    /// A first step for tests: only with an own address, and only if it is the only one of
    /// its card.
    #[test]
    fn announces_only_when_told_and_where_it_can() {
        let with = |more: &[&str]| lan(&[&["--state", "/state", "--announce"], more].concat());
        // Not an address of this computer: the player waits for it, as without this.
        let away = ["--lan-address", "192.0.2.1:8443"];
        assert_eq!(with(&away), Err("lan_address_not_private"));
        let away = ["--lan-address", "10.254.253.252:8443"];
        assert!(with(&away).unwrap().unwrap().announce);
        for (more, category) in [
            (&[][..], "announce_needs_lan_address"),
            (&["--lan-listener", "systemd"], "announce_needs_lan_address"),
            (&["--lan-listener", "none"], "announce_needs_lan_address"),
            (
                &["--lan-address", "127.0.0.1:8443"],
                "announce_not_on_loopback",
            ),
            (&["--lan-address", "[fd00::1]:8443"], "announce_needs_ipv4"),
            (
                &["--lan-address", "[::]:8443"],
                "announce_needs_lan_address",
            ),
            (
                &["--lan-address", "0.0.0.0:8443"],
                "announce_needs_lan_address",
            ),
            (&["--lan-address", "10.0.0.2:8443", "--announce"], USAGE),
        ] {
            assert_eq!(with(more), Err(category), "{more:?}");
        }
    }

    #[test]
    fn refuses_other_addresses() {
        for (address, category) in [
            ("", "lan_address_invalid"),
            ("192.168.1.20", "lan_address_invalid"),
            ("192.168.1.20:", "lan_address_invalid"),
            ("192.168.1.20:65536", "lan_address_invalid"),
            ("192.168.001.20:8443", "lan_address_invalid"),
            ("player.invalid:8443", "lan_address_invalid"),
            ("fd00::1:8443", "lan_address_invalid"),
            ("[::]:443", "lan_port_refused"),
            ("0.0.0.0:0", "lan_port_refused"),
            ("192.0.2.1:8443", "lan_address_not_private"),
            ("224.0.0.1:8443", "lan_address_not_private"),
            ("255.255.255.255:8443", "lan_address_not_private"),
            ("[2001:db8::1]:8443", "lan_address_not_private"),
            ("[::ffff:192.168.1.20]:8443", "lan_address_not_private"),
            ("[fe80::1]:8443", "lan_address_not_private"),
            ("[fe80::1%2]:8443", "lan_address_not_private"),
            ("[fd00::1%2]:8443", "lan_address_not_private"),
            ("192.168.1.20:0", "lan_port_refused"),
            ("192.168.1.20:1023", "lan_port_refused"),
        ] {
            let result = lan(&["--state", "/state", "--lan-address", address]);
            assert_eq!(result, Err(category), "{address}");
        }
    }

    #[test]
    fn refuses_incomplete_or_contradictory_network_options() {
        const ADDRESS: [&str; 2] = ["--lan-address", "192.168.1.20:8443"];
        let cases: [(&[&str], &str); 10] = [
            (&["--state", "/state"], "lan_listener_missing"),
            (&ADDRESS, "state_option_missing"),
            (&["--lan-listener", "systemd"], "state_option_missing"),
            (&["--lan-listener", "none"], "state_option_missing"),
            (
                &[ADDRESS[0], ADDRESS[1], "--lan-listener", "none"],
                "lan_listener_ambiguous",
            ),
            (
                &["--state", "/state", "--lan-listener", "other"],
                "lan_listener_unknown",
            ),
            (
                &[ADDRESS[0], ADDRESS[1], "--lan-listener", "systemd"],
                "lan_listener_ambiguous",
            ),
            (
                &["--state", "state", ADDRESS[0], ADDRESS[1]],
                "state_directory_refused",
            ),
            (&["--state", "/a", "--state", "/b"], USAGE),
            (&["--state"], USAGE),
        ];
        for (extra, category) in cases {
            assert_eq!(lan(extra), Err(category), "{extra:?}");
        }
    }
}
