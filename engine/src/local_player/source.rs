// SPDX-License-Identifier: Apache-2.0
//! `player source`: copies audio from an Audiobookshelf server into a folder that
//! the player can play.
//!
//! This is a process of its own. It has the network and the API key of the server,
//! and never opens the player's state folder. The player and its helpers get
//! neither the key nor a connection, only complete files.

use super::{library::COPIES, owner::is_plain, protocol};
use crate::audiobookshelf::{Client, Error, Id, MediaType, Target};
use account::Account;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::OsString,
    io::{self, Write as _},
    net::IpAddr,
    path::{Path, PathBuf},
};
use tokio::signal::unix::{signal, SignalKind};

mod account;
pub(super) mod cache;
mod fetch;
pub(super) mod place;
mod removal;
pub(super) mod service;
pub(super) mod shelf;

/// What to tell the owner. Never holds anything that the server sent.
type Problem = &'static str;

const PAGE: u32 = 100;

const USAGE: Problem = "\
This command copies audio from an Audiobookshelf server. Run one of these:
cassist-engine player source add --account FILE --url https://SERVER < KEYFILE
cassist-engine player source list --account FILE
cassist-engine player source list --account FILE LIBRARY [PAGE]
cassist-engine player source episodes --account FILE PODCAST
cassist-engine player source fetch --account FILE --into FOLDER ITEM [EPISODE]
\"add\" also takes --address IP and --ca CERTIFICATES,
and --allow-plain-http for a server in your own network that has only http://.
Or keep one running, and then leave out --account:
cassist-engine player source serve --account FILE --cache FOLDER [--limit GIB]
cassist-engine player source play [--from-start] ITEM [EPISODE]
cassist-engine player source check";
const NOT_SHARED: Problem = "\
The player does not find the copy. Start it with --source-cache and the same folder
that the source service has after --cache. If it has that, run this again: the copy
may just have been removed.";
const OLD_PLAYER: Problem = "\
The player is of an older version than this command. Restart the player.";
const NOT_PLAYED: Problem = "\
The copy is ready, but the player did not start it. To check the player, run:
cassist-engine player status";
const FROM_START: &str = "--from-start";
const PLAIN_HTTP: &str = "--allow-plain-http";
const FLAGS: [&str; 2] = [FROM_START, PLAIN_HTTP];
/// In GiB.
const DEFAULT_LIMIT: u64 = 20;
const MAX_LIMIT: u64 = 16 * 1024;
const INTERNAL: Problem = "This command could not start. Run it again.";
const IN_THE_CLEAR: &str = "\
Without encryption, anybody in your network can read the API key and what you play,
and can use the key as you. Best give it to a user who may only read.
";
const KEY_REFUSED: Problem = "The server refused the API key. It may be wrong or expired.";
const TOO_SLOW: Problem = "The server did not answer in time.";
const NOT_REACHED: Problem = "\
The server could not be reached, the connection broke, or its certificate is not
trusted. If the server has a certificate of your own, add the account with --ca.
One that the server signed itself must say CA:FALSE: see the player's guide.";
const NOT_READY: Problem = "\
Something answers at this address, but says that the server is not ready. The server
may be off, or still starting.";
const STOPPED: Problem = "Stopped. Nothing was kept.";

pub(super) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let problem = match carry_out(args) {
        Ok(text) => match io::stdout().write_all(text.as_bytes()) {
            Ok(()) => return Ok(()),
            Err(_) => "The answer could not be shown.".into(),
        },
        Err(problem) => problem,
    };
    // Nobody may be listening. The exit status still tells.
    let _ = writeln!(io::stderr(), "{problem}");
    match exit_code(&problem) {
        1 => Err(io::ErrorKind::Other.into()),
        // Nothing is left to be done here.
        code => std::process::exit(code),
    }
}

/// So that a program can tell these apart without reading the sentences, which may change.
/// The guide lists them. The text of a service is that of the same version.
fn exit_code(problem: &str) -> i32 {
    match problem {
        KEY_REFUSED => 10,
        NOT_REACHED | TOO_SLOW | NOT_READY => 11,
        service::NOT_RUNNING => 12,
        account::EXISTS => 13,
        _ => 1,
    }
}

struct Args {
    options: HashMap<String, String>,
    names: Vec<String>,
    flags: HashSet<String>,
}

impl Args {
    /// Each of `known` takes a value, but for `FLAGS`. None may come twice.
    fn read(mut args: impl Iterator<Item = OsString>, known: &[&str]) -> Option<Self> {
        let mut read = Self {
            options: HashMap::new(),
            names: Vec::new(),
            flags: HashSet::new(),
        };
        while let Some(arg) = args.next() {
            let arg = arg.into_string().ok()?;
            let is_known = known.contains(&arg.as_str());
            if is_known && FLAGS.contains(&arg.as_str()) {
                if !read.flags.insert(arg) {
                    return None;
                }
            } else if is_known {
                let value = args.next()?.into_string().ok()?;
                if value.is_empty() || read.options.insert(arg, value).is_some() {
                    return None;
                }
            } else if arg.starts_with('-') || read.names.len() == 2 {
                return None;
            } else {
                read.names.push(arg);
            }
        }
        Some(read)
    }

    fn path(&self, option: &str) -> Option<PathBuf> {
        self.options.get(option).map(PathBuf::from)
    }

    fn library(&self) -> Result<Id, Problem> {
        self.id(0)?.ok_or(USAGE)
    }

    /// Counted from 1.
    fn page(&self) -> Result<u32, Problem> {
        match self.names.get(1) {
            Some(page) => page.parse().ok().filter(|page| *page > 0).ok_or(USAGE),
            None => Ok(1),
        }
    }

    fn id(&self, index: usize) -> Result<Option<Id>, Problem> {
        let name = self.names.get(index);
        name.map(|name| Id::new(name).map_err(|_| "This is no ID from the lists."))
            .transpose()
    }
}

fn carry_out(mut args: impl Iterator<Item = OsString>) -> Result<String, Cow<'static, str>> {
    let command = args.next().ok_or(USAGE)?;
    let command = command.to_str().ok_or(USAGE)?;
    let known: &[&str] = match command {
        "add" => &["--account", "--url", "--address", "--ca", PLAIN_HTTP],
        "list" | "episodes" => &["--account"],
        "fetch" => &["--account", "--into"],
        "serve" => &[
            "--account",
            "--cache",
            "--limit",
            "--socket",
            "--engine-user",
        ],
        "play" => &[FROM_START],
        "check" => &[],
        _ => return Err(USAGE.into()),
    };
    let args = Args::read(args, known).ok_or(USAGE)?;
    match args.path("--account") {
        Some(file) => with_account(command, &args, &file).map_err(Cow::from),
        None => with_service(command, &args),
    }
}

fn with_account(command: &str, args: &Args, file: &Path) -> Result<String, Problem> {
    // From here on this process holds the key. A helper of the player has the same
    // user and could otherwise read its memory.
    nix::sys::prctl::set_dumpable(false).map_err(|_| INTERNAL)?;
    // Before there is a runtime: finding the user makes one of its own, and this can
    // wait for input, a name or a lock. An early signal then simply ends it.
    let mut service = None;
    let account = match (command, args.names.len()) {
        // Before anything is asked or sent.
        ("add", 0) if file.symlink_metadata().is_ok() => return Err(account::EXISTS),
        ("add", 0) => new_account(args)?,
        ("list", _) | ("episodes", 1) | ("fetch", 1 | 2) => Account::open(file)?,
        ("serve", 0) => {
            let limit = args.options.get("--limit");
            let limit = limit.map_or(Some(DEFAULT_LIMIT), |limit| limit.parse().ok());
            let limit = limit.filter(|limit| (1..=MAX_LIMIT).contains(limit));
            let folder = args.path("--cache").ok_or(USAGE)?;
            let limit = limit.ok_or(USAGE)? << 30;
            // First of all, for whom this is.
            let place = match (args.path("--socket"), args.options.get("--engine-user")) {
                (None, None) => place::Place::take()?,
                (Some(socket), Some(user)) => place::Place::take_for(user, &socket)?,
                _ => return Err(USAGE),
            };
            service = Some((cache::Cache::open(&folder, limit)?, place));
            // Read once, before a player with network control starts.
            Account::open(file)?
        }
        _ => return Err(USAGE),
    };
    let client = account.client()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| INTERNAL)?;
    let work = async {
        if let Some((cache, place)) = service {
            return service::run(&client, cache, place).await;
        }
        match (command, args.names.len()) {
            ("add", _) => add(&client, &account, file).await,
            ("list", 0) => libraries(&client).await,
            ("list", _) => items(&client, &args.library()?, args.page()?).await,
            ("episodes", _) => episodes(&client, &args.library()?).await,
            _ => copy(&client, args).await,
        }
    };
    let result = runtime.block_on(async {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| INTERNAL)?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| INTERNAL)?;
        let mut hangup = signal(SignalKind::hangup()).map_err(|_| INTERNAL)?;
        // Dropping the work removes what is incomplete.
        tokio::select! {
            result = work => return result,
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
        match command {
            // This is how a service ends.
            "serve" => Ok(String::new()),
            _ => Err(STOPPED),
        }
    });
    // The disk may still be busy with something that nobody waits for.
    runtime.shutdown_background();
    result
}

/// Lets the running service do it. This process never sees the key.
fn with_service(command: &str, args: &Args) -> Result<String, Cow<'static, str>> {
    use service::Request;
    let first = || args.library().map(|id| id.as_str().to_owned());
    match (command, args.names.len()) {
        ("check", 0) => service::ask(&Request::Check {}),
        ("list", 0) => service::ask(&Request::Libraries {}),
        ("list", _) => service::ask(&Request::Items {
            library: first()?,
            page: args.page()?,
        }),
        ("episodes", 1) => service::ask(&Request::Episodes { podcast: first()? }),
        ("play", 1 | 2) => {
            let episode = args.id(1)?.map(|id| id.as_str().to_owned());
            let copy = service::copy(first()?, episode)?;
            play(
                &copy.name,
                copy.start.filter(|_| !args.flags.contains(FROM_START)),
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn play(name: &str, start: Option<(usize, u64)>) -> Result<String, Cow<'static, str>> {
    let path = format!("{COPIES}{name}");
    let played = super::client::ask(&protocol::Request::Play { path, start });
    let error = played.map(|response| response.error);
    match error.as_ref().map(Option::as_deref) {
        Ok(None) => Ok(String::new()),
        Ok(Some("not_found")) => Err(NOT_SHARED.into()),
        // It does not know the start.
        Ok(Some("malformed_request")) => Err(OLD_PLAYER.into()),
        _ => Err(NOT_PLAYED.into()),
    }
}

fn new_account(args: &Args) -> Result<Account, Problem> {
    let url = args.options.get("--url").ok_or(USAGE)?;
    let address = args.options.get("--address");
    let address: Option<IpAddr> = address
        .map(|address| {
            address
                .parse()
                .map_err(|_| "--address needs an IP address.")
        })
        .transpose()?;
    let plain_http = args.flags.contains(PLAIN_HTTP);
    Account::new(url, address, args.path("--ca").as_deref(), plain_http)
}

async fn add(client: &Client, account: &Account, file: &Path) -> Result<String, Problem> {
    if account.is_plain_http() {
        // Before the key is sent for the first time, also if the server refuses it.
        let _ = io::stderr().write_all(IN_THE_CLEAR.as_bytes());
    }
    // Before anything is saved, so that a wrong key is noticed now.
    let found = client.libraries().await.map_err(explain)?;
    account.save(file)?;
    Ok(format!(
        "\
The account is saved. Libraries that it can see: {}.
Its address is {}. If that changes, delete the file and add the account again.
The file holds the API key. Keep it like a password. It is closed, so that even you
cannot open it, and this command opens it only for a moment. But a player without
--state cannot keep a damaged music file from reading it: see the player's guide.
To see the libraries, run \"player source list\" with the same --account.
",
        found.len(),
        account.address()
    ))
}

async fn libraries(client: &Client) -> Result<String, Problem> {
    let mut text = String::new();
    for library in client.libraries().await.map_err(explain)? {
        let kind = match library.media_type {
            MediaType::Book => "books",
            MediaType::Podcast => "podcasts",
            MediaType::Other => continue,
        };
        let name = plain(&library.name);
        text.push_str(&format!("{}  {kind}  {name}\n", library.id.as_str()));
    }
    Ok(text)
}

async fn items(client: &Client, library: &Id, page: u32) -> Result<String, Problem> {
    let found = client.items(library, page.saturating_sub(1), PAGE).await;
    let found = found.map_err(explain)?;
    let mut text = String::new();
    for item in found.items.iter().filter(|item| !item.unavailable) {
        text.push_str(&row(&item.id, item.title.as_deref()));
    }
    if found.next_page.is_some() {
        text.push_str(&format!("There are more. The next page is {}.\n", page + 1));
    }
    Ok(text)
}

async fn episodes(client: &Client, podcast: &Id) -> Result<String, Problem> {
    let found = client.episodes(podcast).await.map_err(explain)?;
    let rows = found.iter();
    Ok(rows
        .map(|episode| row(&episode.id, episode.title.as_deref()))
        .collect())
}

async fn copy(client: &Client, args: &Args) -> Result<String, Problem> {
    let folder = args.path("--into").ok_or(USAGE)?;
    let item = args.id(0)?.ok_or(USAGE)?;
    let target = match args.id(1)? {
        Some(episode) => Target::episode(item, episode),
        None => Target::book(item),
    };
    let count = fetch::fetch(client, target, &folder).await?;
    Ok(format!(
        "\
Files copied: {count}. The folder is complete.
If it is inside your music folder, play it with \"cassist-engine player play\" and
its path from there.
"
    ))
}

fn row(id: &Id, title: Option<&str>) -> String {
    format!("{}  {}\n", id.as_str(), plain(title.unwrap_or("-")))
}

/// Text from the server, without what could control a terminal.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| is_plain(c.encode_utf8(&mut [0; 4])))
        .collect()
}

fn explain(error: Error) -> Problem {
    match error {
        Error::Unauthorized => KEY_REFUSED,
        Error::Forbidden => "The server does not allow this for the user of this API key.",
        Error::NotFound => "The server does not have this, or not for this user.",
        Error::Unplayable => "The server has no audio files for this.",
        Error::Unsupported => {
            "\
This is not a book, or not the podcast of that episode. For a podcast, give the
IDs of the podcast and of the episode."
        }
        Error::Redirect => {
            "\
The server sent this command to another address, which it does not follow.
Add the account again with the final address."
        }
        Error::Busy => "The server is still answering another request. Run this again.",
        Error::RateLimited => "The server asks to wait. Run this again in a few minutes.",
        Error::Transport(crate::url_source::Error::Timeout) => TOO_SLOW,
        // From a proxy in front of it, for example.
        Error::Response(502..=504) => NOT_READY,
        Error::Transport(crate::url_source::Error::Transport) => NOT_REACHED,
        _ => "The server gave an answer that this command cannot use.",
    }
}
