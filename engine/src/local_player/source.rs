// SPDX-License-Identifier: Apache-2.0
//! `player source`: copies audio from an Audiobookshelf server into a folder that
//! the player can play.
//!
//! This is a process of its own. It has the network and the API key of the server,
//! and never opens the player's state folder. The player and its helpers get
//! neither the key nor a connection, only complete files.

use super::owner::is_plain;
use crate::audiobookshelf::{Error, Id, MediaType, Target};
use account::Account;
use std::{
    collections::HashMap,
    ffi::OsString,
    io::{self, Write as _},
    net::IpAddr,
    path::{Path, PathBuf},
};
use tokio::signal::unix::{signal, SignalKind};

mod account;
mod fetch;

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
\"add\" also takes --address IP and --ca CERTIFICATES.";
const INTERNAL: Problem = "This command could not start. Run it again.";
const STOPPED: Problem = "Stopped. Nothing was kept.";

pub(super) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let problem = match carry_out(args) {
        Ok(text) => match io::stdout().write_all(text.as_bytes()) {
            Ok(()) => return Ok(()),
            Err(_) => "The answer could not be shown.",
        },
        Err(problem) => problem,
    };
    // Nobody may be listening. The exit status still tells.
    let _ = writeln!(io::stderr(), "{problem}");
    Err(io::ErrorKind::Other.into())
}

struct Args {
    options: HashMap<String, String>,
    names: Vec<String>,
}

impl Args {
    /// Each of `known` takes a value, and none may come twice.
    fn read(mut args: impl Iterator<Item = OsString>, known: &[&str]) -> Option<Self> {
        let mut read = Self {
            options: HashMap::new(),
            names: Vec::new(),
        };
        while let Some(arg) = args.next() {
            let arg = arg.into_string().ok()?;
            if known.contains(&arg.as_str()) {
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

    fn id(&self, index: usize) -> Result<Option<Id>, Problem> {
        let name = self.names.get(index);
        name.map(|name| Id::new(name).map_err(|_| "This is no ID from the lists."))
            .transpose()
    }
}

fn carry_out(mut args: impl Iterator<Item = OsString>) -> Result<String, Problem> {
    let command = args.next().ok_or(USAGE)?;
    let command = command.to_str().ok_or(USAGE)?;
    let known: &[&str] = match command {
        "add" => &["--account", "--url", "--address", "--ca"],
        "list" | "episodes" => &["--account"],
        "fetch" => &["--account", "--into"],
        _ => return Err(USAGE),
    };
    let args = Args::read(args, known).ok_or(USAGE)?;
    let file = args.path("--account").ok_or(USAGE)?;
    // From here on this process holds the key. A helper of the player has the same
    // user and could otherwise read its memory.
    nix::sys::prctl::set_dumpable(false).map_err(|_| INTERNAL)?;
    // Before the signals are handled below: this can wait for input or for a name.
    let new = match (command, args.names.len()) {
        ("add", 0) => Some(new_account(&args)?),
        ("add", _) => return Err(USAGE),
        _ => None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| INTERNAL)?;
    let work = async {
        if let Some(account) = new {
            return add(account, &file).await;
        }
        match (command, args.names.len()) {
            ("list", 0) => libraries(&file).await,
            ("list", _) => items(&args, &file).await,
            ("episodes", 1) => episodes(&args, &file).await,
            ("fetch", 1 | 2) => copy(&args, &file).await,
            _ => Err(USAGE),
        }
    };
    runtime.block_on(async {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| INTERNAL)?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|_| INTERNAL)?;
        let mut hangup = signal(SignalKind::hangup()).map_err(|_| INTERNAL)?;
        // Dropping the work removes what is incomplete.
        tokio::select! {
            result = work => result,
            _ = interrupt.recv() => Err(STOPPED),
            _ = terminate.recv() => Err(STOPPED),
            _ = hangup.recv() => Err(STOPPED),
        }
    })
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
    Account::new(url, address, args.path("--ca").as_deref())
}

async fn add(account: Account, file: &Path) -> Result<String, Problem> {
    // Before anything is saved, so that a wrong key is noticed now.
    let found = account.client()?.libraries().await.map_err(explain)?;
    account.save(file)?;
    Ok(format!(
        "\
The account is saved. Libraries that it can see: {}.
Its address is {}. If that changes, delete the file and add the account again.
The file holds the API key. Keep it like a password. It is closed, so that even you
cannot open it, and this command opens it only for a moment.
To see the libraries, run \"player source list\" with the same --account.
",
        found.len(),
        account.address()
    ))
}

async fn libraries(file: &Path) -> Result<String, Problem> {
    let client = Account::open(file)?.client()?;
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

async fn items(args: &Args, file: &Path) -> Result<String, Problem> {
    let library = args.id(0)?.ok_or(USAGE)?;
    let page: u32 = match args.names.get(1) {
        Some(page) => page.parse().ok().filter(|page| *page > 0).ok_or(USAGE)?,
        None => 1,
    };
    let client = Account::open(file)?.client()?;
    let found = client.items(&library, page - 1, PAGE).await;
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

async fn episodes(args: &Args, file: &Path) -> Result<String, Problem> {
    let podcast = args.id(0)?.ok_or(USAGE)?;
    let client = Account::open(file)?.client()?;
    let found = client.episodes(&podcast).await.map_err(explain)?;
    let rows = found.iter();
    Ok(rows
        .map(|episode| row(&episode.id, episode.title.as_deref()))
        .collect())
}

async fn copy(args: &Args, file: &Path) -> Result<String, Problem> {
    let folder = args.path("--into").ok_or(USAGE)?;
    let item = args.id(0)?.ok_or(USAGE)?;
    let target = match args.id(1)? {
        Some(episode) => Target::episode(item, episode),
        None => Target::book(item),
    };
    let client = Account::open(file)?.client()?;
    let count = fetch::fetch(&client, target, &folder).await?;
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
        Error::Unauthorized => "The server refused the API key. It may be wrong or expired.",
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
Add the account again with the final https address."
        }
        Error::RateLimited => "The server asks to wait. Run this again in a few minutes.",
        Error::Transport(crate::url_source::Error::Timeout) => "The server did not answer in time.",
        Error::Transport(crate::url_source::Error::Transport) => {
            "\
The server could not be reached, the connection broke, or its certificate is not
trusted. If the server has a certificate of your own, add the account with --ca."
        }
        _ => "The server gave an answer that this command cannot use.",
    }
}
