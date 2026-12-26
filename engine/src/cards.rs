//! The network cards of this computer, their addresses and the networks they are in.
//!
//! One reader for all who must know: which devices are at home, which addresses the
//! certificate covers, where Cassist announces itself, and when a stream must open its sockets
//! again. It hears of changes from the kernel and sleeps until then. For now it runs in the
//! engine; later in the service that opens all sockets.

use cassist_raw_ethernet::netlink::{messages, Message, Netlink, Received};
use nix::time::ClockId;
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::{AsFd, AsRawFd, RawFd},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{unix::AsyncFd, Interest},
    sync::watch,
    time::{sleep, timeout, timeout_at, Instant},
};

/// `None` until the first list could be read. If reading fails later, the last one stays for a
/// minute. Then it is `None` again: a list that nobody can check says no longer who is at home.
pub type Cards = Option<Arc<[Card]>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The kernel's number. Another one if the card is removed and comes back.
    pub index: u32,
    pub name: String,
    /// What it is, also in words for the owner. Who gets in is decided by `is_local` alone.
    pub seen: Seen,
    /// Only for a bridge, bond or team that is `Unclear`: the name of one port that keeps all of
    /// it closed. Always a port of its own, which can be taken out, and never a card below that. An
    /// unknown one before a known one, then the lowest number, so that it does not change by
    /// itself. What stands on the bridge, such as a VLAN, is `Unclear` too, but has none.
    /// A name can hold signs that control a terminal, as `name` can: clean both before showing.
    pub closed_by: Option<String>,
    /// Another number each time the card may have been away, however briefly: its link was
    /// lost, or it was switched off. Only "the same or not" means something.
    pub up: u64,
    pub addresses: Vec<Address>,
    /// Those that are reached without a router. Without fe80::/10, which every card has. To find
    /// out whether an address is in one of them, ask `network_of`.
    pub networks: Vec<Network>,
    /// Parts of `networks` that lead elsewhere: to a card that is not local, over a router, or
    /// nowhere.
    pub elsewhere: Vec<Network>,
}

/// What a card is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The only one that is local.
    Home,
    /// A cable or a stand-in that is only software, or a bridge with nothing else in it: of
    /// containers and virtual machines.
    Virtual,
    /// Of the kind "tun" are VPNs, and virtual machines too. The kernel does not tell them apart.
    Tunnel,
    Mobile,
    Loopback,
    /// Known not to be at home, and none of these. For example a car's CAN bus.
    Other,
    /// It could be local, but what it is, or one that it stands on, is not known here. What
    /// cannot be known is not at home, and the owner is told.
    Unclear,
}

impl Card {
    /// A real card, or a VLAN, bond, bridge or the like on one. Not a tunnel, and nothing that
    /// only containers or virtual machines are behind. No field of its own, so that it can never
    /// say something else than `seen`.
    pub fn is_local(&self) -> bool {
        self.seen == Seen::Home
    }

    /// The network of this card that has this address, unless the way there is another one.
    pub fn network_of(&self, address: IpAddr) -> Option<&Network> {
        let leads_elsewhere = self.elsewhere.iter().any(|part| part.has(address));
        let mut networks = self.networks.iter().filter(|_| !leads_elsewhere);
        networks.find(|network| network.has(address))
    }
}

/// An address of this computer that can be used. One that the kernel still checks, or found
/// twice in the network, is not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    pub address: IpAddr,
    pub length: u8,
    /// One of those that IPv6 changes now and then for privacy.
    pub temporary: bool,
    /// Still valid, but not for new connections of our own.
    pub deprecated: bool,
    /// As that of the card, for this address alone.
    pub up: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Network {
    pub address: IpAddr,
    pub length: u8,
}

impl Network {
    pub fn has(&self, address: IpAddr) -> bool {
        let (left, right, size) = match (self.address, address) {
            (IpAddr::V4(left), IpAddr::V4(right)) => {
                (u32::from(left).into(), u32::from(right).into(), 32)
            }
            (IpAddr::V6(left), IpAddr::V6(right)) => (u128::from(left), u128::from(right), 128),
            _ => return false,
        };
        // A length of 0 would shift by all bits, which is not allowed.
        let rest = u32::from(size - self.length.min(size));
        (left ^ right).checked_shr(rest).unwrap_or(0) == 0
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.has(other.address) || other.has(self.address)
    }
}

/// The card that has this address of ours.
pub fn card_of(cards: &[Card], address: IpAddr) -> Option<&Card> {
    let has = |card: &&Card| card.addresses.iter().any(|own| own.address == address);
    cards.iter().find(has)
}

/// Changes come in groups. An address that moves, for example to a new bridge, is away for up
/// to 35 ms (measured), and must not look gone.
const SETTLE: Duration = Duration::from_millis(100);
/// A card that never comes to rest is not read more often.
const PAUSE: Duration = Duration::from_secs(1);
/// The kernel answers at once. After this long, the answer is lost.
const ANSWER: Duration = Duration::from_secs(5);
/// After an error, longer each time.
const RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// While the kind of a card cannot be read, it is asked again, longer each time. Otherwise a
/// short fault would keep everybody out until something else changes.
const UNCLEAR: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const LONGEST_UNCLEAR: Duration = Duration::from_secs(600);
/// So long an old list still counts.
const TRUST: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 60 });

/// So many receives, before others have their turn.
const AT_ONCE: usize = 64;

/// Two clocks are never read at the same moment.
const SLEPT: Duration = Duration::from_millis(100);

/// More than that is no home. What is over is left out, so it lets nobody in.
const MOST_CARDS: usize = 64;
const MOST_ADDRESSES: usize = 32;
const MOST_NETWORKS: usize = 64;
/// All routes of the computer. More have only the routers of the Internet.
const MOST_ROUTES: usize = 10_000;
/// Nobody has a shorter one at home. Half of all addresses is a trick to replace the default
/// route.
const SHORTEST_IPV4: u8 = 8;
const SHORTEST_IPV6: u8 = 48;

/// Reads, and goes on until the last receiver is dropped. The first list is there at once,
/// if it can be read.
pub fn watch(runtime: &tokio::runtime::Handle) -> watch::Receiver<Cards> {
    let _guard = runtime.enter();
    let (tell, cards) = watch::channel(None);
    let first = News::open().and_then(|mut news| {
        news.ask()?;
        if let Some(list) = news.take()? {
            say(&tell, list);
        }
        Ok(news)
    });
    runtime.spawn(async move {
        tokio::select! {
            () = tell.closed() => {}
            () = follow(&tell, first, News::open) => {}
        }
    });
    cards
}

fn say(tell: &watch::Sender<Cards>, list: Vec<Card>) {
    tell.send_if_modified(|cards| {
        let is_new = cards.as_deref() != Some(&*list);
        if is_new {
            *cards = Some(list.into());
        }
        is_new
    });
}

async fn follow(
    tell: &watch::Sender<Cards>,
    mut news: io::Result<News>,
    mut open: impl FnMut() -> io::Result<News>,
) {
    let mut wait = RETRY;
    // Kept over an error, so that no number is used twice.
    let mut stamp = 0;
    let mut is_told = false;
    // Since when the list that was told is known to be old.
    let mut old_since = None;
    loop {
        let error = match news {
            Ok(mut news) => {
                news.reader.stamp = news.reader.stamp.max(stamp);
                news.old_since = old_since;
                let begin = Instant::now();
                let Err(error) = news.follow(tell).await;
                (stamp, old_since) = (news.reader.stamp, news.old_since);
                if begin.elapsed() > LONGEST_RETRY {
                    (wait, is_told) = (RETRY, false);
                }
                error
            }
            Err(error) => error,
        };
        if !is_told {
            log(&format!("cannot be read, trying again: {error}"));
            is_told = true;
        }
        take_back(tell, &mut old_since);
        sleep(wait).await;
        wait = (wait * 2).min(LONGEST_RETRY);
        news = open();
    }
}

/// Called whenever the list is old. After a minute, nobody knows any more who is at home.
fn take_back(tell: &watch::Sender<Cards>, old_since: &mut Option<Instant>) {
    if old_since.get_or_insert_with(Instant::now).elapsed() > TRUST {
        tell.send_if_modified(|cards| cards.take().is_some());
    }
}

/// Not `eprintln`, which panics if nobody takes it.
fn log(text: &str) {
    let _ = writeln!(io::stderr(), "cassist: network cards: {text}");
}

/// How long this computer has slept so far: only one of the two clocks goes on meanwhile.
fn asleep() -> Option<Duration> {
    let read = |clock: ClockId| Some(Duration::from(clock.now().ok()?));
    // In this order. Otherwise it is less than nothing on a computer that has never slept.
    let awake = read(ClockId::CLOCK_MONOTONIC)?;
    read(ClockId::CLOCK_BOOTTIME)?.checked_sub(awake)
}

/// Whether it slept between two of these.
fn has_slept(before: Option<Duration>, now: Option<Duration>) -> bool {
    matches!((before, now), (Some(before), Some(now)) if now > before + SLEPT)
}

/// When to ask again although nothing has changed.
#[derive(Default)]
struct Again {
    /// Set only while a card is unclear. So there is no timer otherwise.
    at: Option<Instant>,
    wait: Duration,
}

impl Again {
    fn after_a_list(&mut self, unclear: Unclear, now: Instant) {
        if unclear != Unclear::StillThere {
            // A new one does not wait as long as those that stay unclear.
            *self = Self::default();
        }
        if unclear != Unclear::None && self.at.is_none_or(|at| at <= now) {
            // A change in between does not put it off.
            self.wait = (self.wait * 2).clamp(UNCLEAR, LONGEST_UNCLEAR);
            self.at = Some(now + self.wait);
        }
    }
}

/// Whether there are cards whose kind is not known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Unclear {
    #[default]
    None,
    /// The same as in the list before, or fewer.
    StillThere,
    /// One that was not among them.
    New,
}

struct Socket(Netlink);

impl AsRawFd for Socket {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_fd().as_raw_fd()
    }
}

struct News {
    socket: AsyncFd<Socket>,
    buffer: Vec<u8>,
    reader: Reader,
    /// The last `take` left something there.
    has_more: bool,
    /// Some messages were lost, and not all that was there before has been taken yet. Until then
    /// the kernel drops further ones without a word.
    is_lost: bool,
    old_since: Option<Instant>,
}

impl News {
    /// Listens from here on. So whoever asks after this misses nothing in between.
    fn open() -> io::Result<Self> {
        // Deprecated only because a safe signature cannot require that the descriptor stays
        // open. `Socket` owns its own and never replaces it; the successor is an unsafe
        // function, which this crate forbids.
        #[allow(deprecated)]
        let socket = AsyncFd::with_interest(Socket(Netlink::open()?), Interest::READABLE)?;
        Ok(Self {
            socket,
            buffer: vec![0; 32 << 10],
            reader: Reader {
                is_old: true,
                ..Reader::default()
            },
            has_more: false,
            is_lost: false,
            old_since: None,
        })
    }

    async fn follow(&mut self, tell: &watch::Sender<Cards>) -> io::Result<Infallible> {
        let mut slept = asleep();
        let mut again = Again::default();
        loop {
            let begin = Instant::now();
            if !self.reader.is_asking() && self.reader.is_old {
                self.ask_anew(tell).await?;
            }
            while self.reader.is_asking() {
                if let Some(list) = self.take()? {
                    self.old_since = None;
                    say(tell, list);
                } else if self.reader.is_asking() {
                    match timeout(ANSWER, self.ready()).await {
                        Ok(ready) => ready?,
                        Err(_) => return Err(io::ErrorKind::TimedOut.into()),
                    }
                }
            }
            again.after_a_list(self.reader.unclear, Instant::now());
            while !self.reader.is_old {
                match again.at {
                    Some(at) => match timeout_at(at, self.ready()).await {
                        Ok(ready) => ready?,
                        Err(_) => {
                            self.reader.is_old = true;
                            break;
                        }
                    },
                    None => self.ready().await?,
                }
                // Nothing wakes this up only because the computer woke up. But then the kernel
                // tells much, also what is not new otherwise.
                let now = asleep();
                if has_slept(slept, now) {
                    self.reader.lose();
                }
                slept = now;
                self.take()?;
            }
            self.calm(begin + PAUSE).await?;
        }
    }

    /// Waits until nothing new has come for a moment, and at least until `earliest`. But not for
    /// ever: a card that never comes to rest is read all the same.
    async fn calm(&mut self, earliest: Instant) -> io::Result<()> {
        let latest = Instant::now() + PAUSE;
        let mut calm = Instant::now() + SETTLE;
        while let Ok(ready) = timeout_at(calm.max(earliest).min(latest), self.ready()).await {
            ready?;
            self.reader.is_old = false;
            self.take()?;
            if self.reader.is_old {
                calm = Instant::now() + SETTLE;
            }
            self.reader.is_old = true;
        }
        Ok(())
    }

    async fn ask_anew(&mut self, tell: &watch::Sender<Cards>) -> io::Result<()> {
        take_back(tell, &mut self.old_since);
        while self.is_lost {
            take_back(tell, &mut self.old_since);
            self.ready().await?;
            self.take()?;
        }
        self.ask()
    }

    fn ask(&mut self) -> io::Result<()> {
        let question = self.reader.ask();
        self.socket.get_ref().0.ask(&question)
    }

    /// Waits until there is something to take.
    async fn ready(&mut self) -> io::Result<()> {
        if self.has_more {
            // Others on this thread have their turn first.
            tokio::task::yield_now().await;
            self.has_more = false;
        } else {
            self.socket.readable().await?.clear_ready();
        }
        Ok(())
    }

    /// Takes in what is there, up to a limit. Gives a list once all questions have their answer.
    fn take(&mut self) -> io::Result<Option<Vec<Card>>> {
        let mut list = None;
        for _ in 0..AT_ONCE {
            let length = match self.socket.get_ref().0.receive(&mut self.buffer) {
                Ok(Received::Messages(length)) => length,
                Ok(Received::Lost) => {
                    self.is_lost = true;
                    self.reader.lose();
                    continue;
                }
                Ok(Received::TooLong) => return Err(io::ErrorKind::InvalidData.into()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.is_lost = false;
                    return Ok(list);
                }
                Err(error) => return Err(error),
            };
            for message in messages(&self.buffer[..length]) {
                match self.reader.take(&message?)? {
                    Next::Nothing => {}
                    Next::Ask(question) => self.socket.get_ref().0.ask(&question)?,
                    Next::List(all) => list = Some(all),
                }
            }
        }
        self.has_more = true;
        Ok(list)
    }
}

// Kernel messages, see rtnetlink(7) and linux/rtnetlink.h.
const ERROR: u16 = 2;
const DONE: u16 = 3;
const NEW_LINK: u16 = 16;
const DEL_LINK: u16 = 17;
const GET_LINK: u16 = 18;
const NEW_ADDRESS: u16 = 20;
const DEL_ADDRESS: u16 = 21;
const GET_ADDRESS: u16 = 22;
const NEW_ROUTE: u16 = 24;
const DEL_ROUTE: u16 = 25;
const GET_ROUTE: u16 = 26;
/// A part of an answer. Changes do not have it, and can carry any number.
const PART: u16 = 2;
/// Something changed while the kernel gave the answer, so it may not fit together.
const TORN: u16 = 16;
/// Of a new route: it took the place of another.
const REPLACED: u16 = 0x100;
/// A question for all that there is.
const ALL: u16 = 0x301;

const ETHERNET: u16 = 1;
/// Of modems.
const RAW_IP: u16 = 519;
const LOOPBACK: u16 = 772;

const IPV4: u8 = 2;
const IPV6: u8 = 10;

enum Next {
    Nothing,
    Ask(Vec<u8>),
    List(Vec<Card>),
}

/// What the messages say, without the socket.
#[derive(Default)]
struct Reader {
    number: u32,
    /// What was asked last. `None` if every answer is there.
    asked: Option<u16>,
    /// Something changed since the first question.
    is_old: bool,
    is_torn: bool,
    links: Vec<Link>,
    addresses: Vec<Own>,
    routes: Vec<Route>,
    /// Counts all that was away. So no two things ever have the same number, also a card or
    /// an address that comes back after it was forgotten here.
    stamp: u64,
    cards: HashMap<u32, (Link, u64)>,
    /// By their number: the name, and what it is, if that could be read.
    devices: HashMap<u32, (String, Option<Seen>)>,
    owns: HashMap<Key, (Own, u64)>,
    /// By the last list.
    unclear: Unclear,
    about: About,
    /// Cards that the computer with the tests does not have: each of its own can have a kind.
    #[cfg(test)]
    made_up: Vec<Link>,
}

/// What the kernel says about a card in its folder below `/sys`.
struct About(fn(&str) -> io::Result<String>);

impl Default for About {
    fn default() -> Self {
        Self(|name| std::fs::read_to_string(format!("/sys/class/net/{name}/uevent")))
    }
}

/// A card can have the same address twice, with two lengths.
type Key = (u32, IpAddr, u8);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Link {
    index: u32,
    name: String,
    /// What its frames are, by the numbers of linux/if_arp.h.
    carries: u16,
    /// What the kernel calls the kind of a card that is only software. Empty for a real one.
    kind: String,
    /// The card below this one, for example that of a VLAN.
    below: Option<u32>,
    /// The bridge or bond that this one belongs to.
    above: Option<u32>,
    is_on: bool,
    /// Now, by its cable or Wi-Fi. If it goes, only the routes change.
    has_link: bool,
    /// How often its link came up.
    ups: u32,
    /// Only for one without a kind: what its folder below /sys says. `Unclear` until it was asked,
    /// so that a mistake here shuts the door and never opens it.
    device: Seen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Own {
    index: u32,
    address: IpAddr,
    length: u8,
    temporary: bool,
    deprecated: bool,
    /// Not tentative, and nobody else has it.
    usable: bool,
}

impl Own {
    fn key(&self) -> Key {
        (self.index, self.address, self.length)
    }
}

impl Reader {
    fn is_asking(&self) -> bool {
        self.asked.is_some()
    }

    /// Begins anew with the first question.
    fn ask(&mut self) -> Vec<u8> {
        (self.is_old, self.is_torn) = (false, false);
        self.links.clear();
        self.addresses.clear();
        self.routes.clear();
        self.question(GET_LINK)
    }

    fn question(&mut self, kind: u16) -> Vec<u8> {
        self.asked = Some(kind);
        self.number = self.number.wrapping_add(1);
        // Zeroes: all families, all cards. So the kernel leaves out virtual functions, whose
        // list could have any length.
        let body = match kind {
            GET_LINK => 16,
            GET_ADDRESS => 8,
            _ => 12,
        };
        let mut out = (16 + body as u32).to_ne_bytes().to_vec();
        out.extend(kind.to_ne_bytes());
        out.extend(ALL.to_ne_bytes());
        out.extend(self.number.to_ne_bytes());
        out.resize(16 + body, 0);
        out
    }

    /// Some messages are missing: anything can have been away.
    fn lose(&mut self) {
        self.asked = None;
        self.is_old = true;
        for (_, up) in self.cards.values_mut() {
            self.stamp += 1;
            *up = self.stamp;
        }
        for (_, up) in self.owns.values_mut() {
            self.stamp += 1;
            *up = self.stamp;
        }
    }

    fn take(&mut self, message: &Message<'_>) -> io::Result<Next> {
        let is_answer = self.is_asking() && message.question == self.number;
        if message.flags & PART != 0 || matches!(message.kind, ERROR | DONE) {
            // An answer to an older question, which was given up.
            if !is_answer {
                return Ok(Next::Nothing);
            }
            self.is_torn |= message.flags & TORN != 0;
            return self.answer(message);
        }
        self.change(message);
        Ok(Next::Nothing)
    }

    fn answer(&mut self, message: &Message<'_>) -> io::Result<Next> {
        let body = message.body;
        // An answer that broke off ends with an error number.
        if message.kind == DONE && number::<4>(body, 0).is_some_and(|code| code != [0; 4]) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match (message.kind, self.asked) {
            (NEW_LINK, Some(GET_LINK)) => self.links.extend(link(body)),
            (NEW_ADDRESS, Some(GET_ADDRESS)) => self.addresses.extend(own(body)),
            (NEW_ROUTE, Some(GET_ROUTE)) => {
                self.routes.extend(route(body));
                if self.routes.len() > MOST_ROUTES {
                    return Err(io::Error::other("too many routes for a home"));
                }
            }
            (DONE, Some(GET_LINK)) => return Ok(Next::Ask(self.question(GET_ADDRESS))),
            (DONE, Some(GET_ADDRESS)) => return Ok(Next::Ask(self.question(GET_ROUTE))),
            (DONE, _) => {
                self.asked = None;
                // Asked again after a pause, since something is changing right now.
                self.is_old |= self.is_torn;
                if !self.is_torn {
                    return Ok(Next::List(self.list()));
                }
            }
            (ERROR, _) => return Err(io::ErrorKind::InvalidData.into()),
            _ => {}
        }
        Ok(Next::Nothing)
    }

    /// Only what is new counts: the kernel repeats much, for example when an address gets more
    /// time.
    fn change(&mut self, message: &Message<'_>) {
        let body = message.body;
        let is_new = match message.kind {
            NEW_LINK => link(body).is_some_and(|link| self.see_link(link)),
            DEL_LINK => link(body).is_some_and(|link| self.cards.remove(&link.index).is_some()),
            NEW_ADDRESS => own(body).is_some_and(|own| self.see_own(own)),
            DEL_ADDRESS => own(body).is_some_and(|own| self.owns.remove(&own.key()).is_some()),
            // If a route takes the place of another, only the new one is told. The old one may have
            // been one of ours.
            NEW_ROUTE | DEL_ROUTE => message.flags & REPLACED != 0 || route(body).is_some(),
            _ => false,
        };
        self.is_old |= is_new;
    }

    /// Whether anything is new.
    fn see_link(&mut self, mut link: Link) -> bool {
        // Only a whole list knows it. It is no change of the card, so it is not compared here.
        link.device = Seen::Unclear;
        let before = self.cards.get(&link.index);
        if before.is_some_and(|(before, _)| *before == link) {
            return false;
        }
        let up = match before {
            Some((before, up)) if (before.is_on, before.ups) == (link.is_on, link.ups) => *up,
            _ => {
                self.stamp += 1;
                self.stamp
            }
        };
        self.cards.insert(link.index, (link, up));
        true
    }

    fn see_own(&mut self, own: Own) -> bool {
        let key = own.key();
        let before = self.owns.get(&key);
        if before.is_some_and(|(before, _)| *before == own) {
            return false;
        }
        let up = match before {
            Some((before, up)) if before.usable == own.usable => *up,
            _ => {
                self.stamp += 1;
                self.stamp
            }
        };
        self.owns.insert(key, (own, up));
        true
    }

    fn list(&mut self) -> Vec<Card> {
        let mut links = std::mem::take(&mut self.links);
        #[cfg(test)]
        links.extend(self.made_up.iter().cloned());
        links.sort_unstable_by_key(|link| link.index);
        self.unclear = Unclear::None;
        for link in &mut links {
            // Only for those that nothing else speaks against, and once for each.
            if link.carries == ETHERNET && link.kind.is_empty() {
                let known = self
                    .devices
                    .get(&link.index)
                    .filter(|(name, _)| *name == link.name);
                let is = match known {
                    Some((_, Some(is))) => Some(*is),
                    // What could not be read is asked again with each list, but said only once.
                    known => device(link.index, &link.name, &self.about)
                        .inspect_err(|error| {
                            if known.is_none() {
                                log(&format!(
                                    "cannot tell what {:?} is, so nobody there is at home: {error}",
                                    link.name
                                ));
                            }
                        })
                        .ok(),
                };
                if is.is_none() {
                    let is_new = !matches!(known, Some((_, None)));
                    self.unclear = match self.unclear {
                        Unclear::New => Unclear::New,
                        _ if is_new => Unclear::New,
                        _ => Unclear::StillThere,
                    };
                }
                link.device = is.unwrap_or(Seen::Unclear);
                self.devices.insert(link.index, (link.name.clone(), is));
            }
        }
        self.devices
            .retain(|index, _| links.iter().any(|link| link.index == *index));
        for link in &links {
            self.see_link(link.clone());
        }
        let owns = std::mem::take(&mut self.addresses);
        for own in &owns {
            self.see_own(*own);
        }
        // What went is forgotten once the list is whole. What changed since it was asked for
        // makes it old, so there is another one soon.
        if !self.is_old {
            self.cards
                .retain(|index, _| links.iter().any(|link| link.index == *index));
            self.owns
                .retain(|key, _| owns.iter().any(|own| own.key() == *key));
        }
        let mut cards: Vec<_> = links
            .iter()
            .filter_map(|link| {
                let (_, up) = self.cards.get(&link.index)?;
                let seen = see(link, &links, 0);
                Some(Card {
                    index: link.index,
                    name: link.name.clone(),
                    seen,
                    closed_by: closed_by(link, &links, seen),
                    up: *up,
                    addresses: Vec::new(),
                    networks: Vec::new(),
                    elsewhere: Vec::new(),
                })
            })
            .collect();
        for own in owns.iter().filter(|own| own.usable) {
            let Some((_, up)) = self.owns.get(&own.key()) else {
                continue;
            };
            if let Some(card) = cards.iter_mut().find(|card| card.index == own.index) {
                card.addresses.push(Address {
                    address: own.address,
                    length: own.length,
                    temporary: own.temporary,
                    deprecated: own.deprecated,
                    up: *up,
                });
            }
        }
        let routes = std::mem::take(&mut self.routes);
        for route in routes.iter().filter(|route| route.makes_home()) {
            let is = |card: &&mut Card| Some(card.index) == route.card;
            if let Some(card) = cards.iter_mut().find(is) {
                card.networks.push(route.network);
            }
        }
        let local: HashSet<u32> = cards
            .iter()
            .filter(|c| c.is_local())
            .map(|c| c.index)
            .collect();
        for card in &mut cards {
            // The lasting ones first, and the networks that we have an address in.
            card.addresses
                .sort_unstable_by_key(|own| (own.deprecated, own.temporary, own.address));
            card.addresses.truncate(MOST_ADDRESSES);
            card.addresses
                .sort_unstable_by_key(|own| (own.address, own.length));
            card.networks.sort_unstable();
            card.networks.dedup();
            let own = &card.addresses;
            card.networks
                .sort_by_key(|network| !own.iter().any(|own| network.has(own.address)));
            card.networks.truncate(MOST_NETWORKS);
            card.networks.sort_unstable();
            if card.is_local() {
                find_elsewhere(card, &routes, &local);
            }
        }
        // A computer with many containers has many cards, but few of its own.
        cards.sort_by_key(|card| (!card.is_local(), card.index));
        cards.truncate(MOST_CARDS);
        cards.sort_unstable_by_key(|card| card.index);
        cards
    }
}

/// What lies in a network of this card, and leads neither there nor to another local card. That
/// one has it in its own list.
fn find_elsewhere(card: &mut Card, routes: &[Route], local: &HashSet<u32>) {
    let index = Some(card.index);
    let is_own = |route: &&Route| route.card == index && route.makes_home();
    let own: Vec<_> = routes.iter().filter(is_own).collect();
    let is_local = |route: &&Route| route.card.is_some_and(|card| local.contains(&card));
    for other in routes.iter().filter(|route| !is_local(route)) {
        // If there is a still more exact one of ours in it, that part is given up. So nobody gets
        // in who should not.
        if own.iter().any(|own| other.goes_before(own)) {
            card.elsewhere.push(other.network);
        }
    }
    card.elsewhere.sort_unstable();
    card.elsewhere.dedup();
    // What does not fit cannot be left out. The network that it lies in goes instead.
    let rest = card.elsewhere.len().min(MOST_NETWORKS);
    for over in card.elsewhere.split_off(rest) {
        card.networks.retain(|network| !network.overlaps(&over));
    }
}

/// Netlink does not tell this of a card without a kind. An error if nothing is known: whoever
/// hides these files must not open the door to a modem's network.
fn device(index: u32, name: &str, about: &About) -> io::Result<Seen> {
    // The kernel allows neither in a name. Checked, since it becomes a path.
    if name.is_empty() || name.starts_with('.') || name.contains('/') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    device_of(&about.0(name)?, index, name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "it says nothing about this card",
        )
    })
}

/// The text must name this very card, by its name and its number. The kernel always writes both.
/// But a hidden file can be empty, and after a change of names, or in another network namespace,
/// it can be about another card.
fn device_of(uevent: &str, index: u32, name: &str) -> Option<Seen> {
    let one = |word: &str| {
        let mut values = uevent.lines().filter_map(|line| line.strip_prefix(word));
        let first = values.next();
        // Said twice is not known either.
        values.next().is_none().then_some(first)
    };
    if one("INTERFACE=")? != Some(name) || one("IFINDEX=")? != Some(&index.to_string()) {
        return None;
    }
    Some(match one("DEVTYPE=")? {
        // An ordinary card says nothing. Wi-Fi does, and in some kernels a port of a built-in
        // switch.
        None | Some("wlan" | "dsa") => Seen::Home,
        Some("wwan") => Seen::Mobile,
        Some("l2tpeth") => Seen::Tunnel,
        Some("bluetooth") => Seen::Other,
        Some(_) => Seen::Unclear,
    })
}

/// By the kernel's kind, which nobody can choose for a card: a VPN that looks like Ethernet, as
/// that of ZeroTier or OpenVPN with "tap", is of the kind "tun" all the same. Most tunnels are no
/// Ethernet at all, such as WireGuard, Tailscale and PPP, so new ones raise no alarm either.
fn see(link: &Link, links: &[Link], depth: u8) -> Seen {
    // Whether it carries Ethernet or not.
    match link.kind.as_str() {
        "veth" | "netkit" | "dummy" | "ifb" | "vrf" | "ipvlan" | "ipvtap" | "macvtap" => {
            return Seen::Virtual
        }
        "tun" | "wireguard" | "ovpn" | "ppp" | "ipip" | "sit" | "gre" | "ip6tnl" | "ip6gre"
        | "vti" | "vti6" | "xfrm" | "gretap" | "ip6gretap" | "erspan" | "ip6erspan" | "vxlan"
        | "geneve" | "amt" => return Seen::Tunnel,
        "wwan" | "rmnet" => return Seen::Mobile,
        _ => {}
    }
    match link.carries {
        ETHERNET => {}
        LOOPBACK => return Seen::Loopback,
        RAW_IP => return Seen::Mobile,
        _ => return Seen::Other,
    }
    // Cards can stand on each other, but not for ever.
    if depth > 4 {
        return Seen::Unclear;
    }
    let of = |other: &Link| see(other, links, depth + 1);
    match link.kind.as_str() {
        "" => link.device,
        // A port of a switch that is built in.
        "dsa" => Seen::Home,
        // The one below can be in another network namespace. Then nothing is known about it.
        "vlan" | "macvlan" => links
            .iter()
            .find(|other| Some(other.index) == link.below)
            .map_or(Seen::Unclear, of),
        "bridge" | "bond" | "team" => {
            let ports = links.iter().filter(|other| other.above == Some(link.index));
            see_ports(ports.map(|port| (of(port), is_tun(port, links))))
        }
        // Such as "openvswitch", "macsec" or "batadv": a home can stand on these, but they do not
        // tell here.
        _ => Seen::Unclear,
    }
}

/// Whoever comes in by one port of a bridge, bond or team is in the same network as all others,
/// and cannot be told apart. So beside a port of the home there may only be more of them, and
/// those of containers and virtual machines on this computer. With anything else, such as a
/// tunnel, a modem or what is not known, it is not at home, and the owner is told.
///
/// "tun" may be there, as most virtual machines have it. A VPN of that kind, which somebody has
/// put into the bridge, looks the same: its members then count as at home.
fn see_ports(ports: impl Iterator<Item = (Seen, bool)>) -> Seen {
    let (mut home, mut foreign, mut unclear) = (false, None, false);
    for (seen, is_tun) in ports {
        match seen {
            Seen::Home => home = true,
            Seen::Virtual => {}
            Seen::Tunnel if is_tun => {}
            Seen::Unclear => unclear = true,
            Seen::Tunnel | Seen::Mobile | Seen::Loopback | Seen::Other => foreign = Some(seen),
        }
    }
    if unclear || home && foreign.is_some() {
        Seen::Unclear
    } else if home {
        Seen::Home
    } else {
        // Without a port of the home there is nobody of it, and nothing to tell. But a bond of
        // tunnels stays one: it can be a port of a bridge itself.
        foreign.unwrap_or(Seen::Virtual)
    }
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// Whether it is of the kind "tun", or a VLAN or the like on one. A bond of them alone is
/// `Virtual` already.
fn is_tun(link: &Link, links: &[Link]) -> bool {
    let mut on = link;
    // As deep as `see` looks.
    for _ in 0..5 {
        match on.kind.as_str() {
            "tun" => return true,
            "vlan" | "macvlan" => {}
            _ => return false,
        }
        match links.iter().find(|other| Some(other.index) == on.below) {
            Some(below) => on = below,
            None => return false,
        }
    }
    false
}

/// The port that keeps a whole bridge, bond or team closed. One that is not known is named before
/// one that is known to lead elsewhere.
fn closed_by(link: &Link, links: &[Link], seen: Seen) -> Option<String> {
    if seen != Seen::Unclear || !matches!(link.kind.as_str(), "bridge" | "bond" | "team") {
        return None;
    }
    let alone = |port: &Link| see_ports([(see(port, links, 1), is_tun(port, links))].into_iter());
    let mut known = None;
    for port in links.iter().filter(|other| other.above == Some(link.index)) {
        match alone(port) {
            Seen::Unclear => return Some(port.name.clone()),
            Seen::Home | Seen::Virtual => {}
            _ => known = known.or(Some(port)),
        }
    }
    known.map(|port| port.name.clone())
}

/// Kind and value of each part. Ends at the first one that is wrong.
fn parts(mut rest: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let length = usize::from(u16::from_ne_bytes(number(rest, 0)?));
        // Two bits say how it is written.
        let kind = u16::from_ne_bytes(number(rest, 2)?) & 0x3fff;
        let value = rest.get(4..length)?;
        rest = rest.get(length.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, value))
    })
}

fn word(value: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(value.try_into().ok()?))
}

fn text(value: &[u8]) -> Option<String> {
    let text = value.split(|&byte| byte == 0).next()?;
    Some(String::from_utf8_lossy(text).into_owned())
}

fn ip(family: u8, value: &[u8]) -> Option<IpAddr> {
    match family {
        IPV4 => Some(Ipv4Addr::from(<[u8; 4]>::try_from(value).ok()?).into()),
        IPV6 => Some(Ipv6Addr::from(<[u8; 16]>::try_from(value).ok()?).into()),
        _ => None,
    }
}

fn link(body: &[u8]) -> Option<Link> {
    // Bridges tell of their ports in messages of their own family: gone from a bridge is not
    // gone.
    if *body.first()? != 0 {
        return None;
    }
    let mut link = Link {
        index: u32::from_ne_bytes(number(body, 4)?),
        name: String::new(),
        carries: u16::from_ne_bytes(number(body, 2)?),
        kind: String::new(),
        below: None,
        above: None,
        is_on: u32::from_ne_bytes(number(body, 8)?) & 1 != 0,
        has_link: u32::from_ne_bytes(number(body, 8)?) & 0x1_0000 != 0,
        ups: 0,
        device: Seen::Unclear,
    };
    let mut is_elsewhere = false;
    for (kind, value) in parts(body.get(16..)?) {
        match kind {
            3 => link.name = text(value)?,
            5 => link.below = word(value),
            10 => link.above = word(value),
            18 => {
                for (kind, value) in parts(value) {
                    if kind == 1 {
                        link.kind = text(value)?;
                    }
                }
            }
            // The card below is in another network namespace, and its number means nothing.
            37 => is_elsewhere = true,
            // After each search for Wi-Fi networks, some kernels send a message with little more
            // than the name and this. It must not look as if the link had been away.
            11 => return None,
            47 => link.ups = word(value)?,
            _ => {}
        }
    }
    if is_elsewhere {
        link.below = None;
    }
    Some(link)
}

fn own(body: &[u8]) -> Option<Own> {
    let family = *body.first()?;
    let (mut local, mut address) = (None, None);
    let mut flags = u32::from(*body.get(2)?);
    for (kind, value) in parts(body.get(8..)?) {
        match kind {
            1 => address = ip(family, value),
            // Ours, if the other one is that of the far end.
            2 => local = ip(family, value),
            8 => flags = word(value)?,
            _ => {}
        }
    }
    let address = local.or(address)?;
    Some(Own {
        index: u32::from_ne_bytes(number(body, 4)?),
        address,
        length: *body.get(1)?,
        // The same bit means something else for IPv4.
        temporary: address.is_ipv6() && flags & 0x01 != 0,
        deprecated: flags & 0x20 != 0,
        usable: flags & (0x40 | 0x08) == 0,
    })
}

/// Which way packets take to a network. Not the default route: every other one goes before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Route {
    network: Network,
    /// `None` over a router, into a tunnel, nowhere, or only for some packets.
    card: Option<u32>,
    /// In a table that some rule can ask before the usual one, as VPNs do. The rules are not looked
    /// at, so this never makes a home, and only takes away from one.
    is_aside: bool,
    /// Only for packets from one network, or of one type of service. For those it goes before
    /// another one for the same network.
    is_partial: bool,
    /// Without a link, it can still be the way that packets take.
    has_link: bool,
    /// Of two that are the same otherwise, the kernel takes the lower one.
    metric: u32,
}

fn route(body: &[u8]) -> Option<Route> {
    let (family, length) = (*body.first()?, *body.get(1)?);
    let kind = *body.get(7)?;
    // Not if it is only for packets from one network, or of one type of service.
    let is_partial = *body.get(2)? != 0 || *body.get(3)? != 0;
    let mut is_direct = kind == 1 && !is_partial;
    let flags = u32::from_ne_bytes(number(body, 8)?);
    // Only remembered for one far end: not a route that somebody made.
    let is_cached = flags & 0x200 != 0;
    let mut table = u32::from(*body.get(4)?);
    let (mut address, mut index, mut metric) = (None, None, 0);
    for (kind, value) in parts(body.get(12..)?) {
        match kind {
            1 => address = ip(family, value),
            4 => index = word(value),
            // A router, in one of the ways to say so, or several of them. Or it goes into a tunnel.
            5 | 9 | 18 | 21 | 22 | 30 => is_direct = false,
            6 => metric = word(value)?,
            15 => table = word(value)?,
            _ => {}
        }
    }
    let address = address?;
    let is_no_home = match address {
        IpAddr::V4(address) => address.is_multicast(),
        IpAddr::V6(address) => address.is_multicast() || address.is_unicast_link_local(),
    };
    // 254 is the usual table. The others here hold our own addresses, or are asked after it. And
    // "throw" says: go on to the next table.
    //
    // Known limit: a default route in a table that is asked first is not seen here. wg-quick and
    // Tailscale let the home network go before theirs. Somebody who makes such a table by hand
    // without that sends his home into the tunnel, and what is in there counts as home.
    let is_aside = table != 254;
    let is_elsewhere = matches!(table, 0 | 253 | 255) || is_aside && kind == 9;
    if is_cached || is_elsewhere || length == 0 || is_no_home {
        return None;
    }
    Some(Route {
        network: Network { address, length },
        card: index.filter(|_| is_direct),
        is_aside,
        is_partial,
        has_link: flags & 0x11 == 0,
        metric,
    })
}

impl Route {
    fn makes_home(&self) -> bool {
        let shortest = match self.network.address {
            IpAddr::V4(_) => SHORTEST_IPV4,
            IpAddr::V6(_) => SHORTEST_IPV6,
        };
        !self.is_aside && self.has_link && self.network.length >= shortest
    }

    /// Whether packets to some addresses of `other` go this way instead.
    fn goes_before(&self, other: &Self) -> bool {
        let (ours, theirs) = (&self.network, &other.network);
        if self.is_aside {
            return ours.overlaps(theirs);
        }
        theirs.has(ours.address)
            && (ours.length > theirs.length
                || ours.length == theirs.length && (self.is_partial || self.metric <= other.metric))
    }
}

#[cfg(test)]
mod tests;
