// SPDX-License-Identifier: Apache-2.0
//! Finding and offering services on the local network: multicast DNS (RFC 6762) with
//! service discovery (RFC 6763). Uses only the interfaces it is given, and sends
//! nothing unless something is offered or looked for.
//!
//! IPv4 and IPv6, on cards that can come and go. A name on the network proves nothing
//! about who uses it.

mod core;
mod wire;

pub use self::core::Direct;
use self::core::{Core, Link, Outgoing, Place, To};
use icu_normalizer::ComposingNormalizerBorrowed;
use socket2::{Domain, InterfaceIndexOrAddress, Protocol, Socket, Type};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

pub(crate) const PORT: u16 = 5353;
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);
const MAX_DATAGRAM: usize = 9_000;
/// `MSG_DONTROUTE`, the same number on Linux and macOS.
const DONT_ROUTE: i32 = 4;
/// After an error of a socket. It gets longer while errors go on.
const SHORT_PAUSE: Duration = Duration::from_millis(100);

/// Something this computer offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// For people, 1 to 63 bytes as composed Unicode. If somebody else has it, a number is added.
    pub name: String,
    /// Such as `_rtsp._tcp`.
    pub kind: String,
    /// Such as `_ravenna_session`.
    pub subtypes: Vec<String>,
    pub port: u16,
    /// Keys and values, each pair at most 255 bytes.
    pub txt: Vec<(String, String)>,
}

impl Service {
    /// With its name as the network knows it, or an error if it cannot be told.
    pub(crate) fn checked(mut self) -> io::Result<Self> {
        self.name = composed(&self.name);
        if !label(&self.name)
            || !kind_is_valid(&self.kind)
            || !self.subtypes.iter().all(|s| label(s))
            || self.port == 0
            || !txt_is_valid(&self.txt)
        {
            return Err(invalid("invalid service"));
        }
        Ok(self)
    }

    fn txt_strings(&self) -> Vec<Vec<u8>> {
        self.txt
            .iter()
            .map(|(key, value)| format!("{key}={value}").into_bytes())
            .collect()
    }
}

/// Something that another computer (or this one) offers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Found {
    pub name: String,
    /// The network card where it was seen.
    pub card: u32,
    pub host: String,
    /// The one that a stream is connected to comes first; see [`Needed::connected`].
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    /// Keys in small letters.
    pub txt: Vec<(String, String)>,
}

impl Found {
    /// The first value counts (RFC 6763, section 6.4).
    pub fn txt(&self, key: &str) -> Option<&str> {
        let entry = self.txt.iter().find(|(k, _)| k.eq_ignore_ascii_case(key));
        entry.map(|(_, value)| value.as_str())
    }
}

enum Command {
    Advertise(Service, watch::Sender<Option<String>>, watch::Sender<bool>),
    Txt(watch::Sender<Option<String>>, Vec<(String, String)>),
    /// The other side of `mpsc` ends once the goodbye is on its way.
    Withdraw(
        watch::Sender<Option<String>>,
        Option<std::sync::mpsc::Sender<()>>,
    ),
    Browse(String, Option<String>, watch::Sender<Arc<Vec<Found>>>),
    Unbrowse(watch::Sender<Arc<Vec<Found>>>),
    Again,
    /// The kind and the name.
    Need(u64, String, String),
    Look(u64),
    Connected(u64, SocketAddr),
    Release(u64),
    Cards(Vec<Card>, std::sync::mpsc::Sender<()>),
}

/// The two sockets for one card and one family of addresses, both on port 5353 and shared
/// with other programs. Nothing sent to this computer alone may arrive at them: it would
/// be lost for the system's own service.
#[derive(Debug)]
pub struct Pair {
    /// Bound to the group, and a member of it on this card only.
    pub receive: UdpSocket,
    /// Bound to an address of this card, a link-local one for IPv6. Connected to the
    /// group, with 255 as the number of routers for everything. Answers to one asker go
    /// out here as well.
    pub send: UdpSocket,
}

/// A network card to use.
#[derive(Debug)]
pub struct Card {
    /// The number that the system gives it.
    pub index: u32,
    /// The addresses to tell others, with the length of their networks.
    pub addresses: Vec<(IpAddr, u8)>,
    pub v4: Option<Pair>,
    pub v6: Option<Pair>,
}

/// Multicast DNS on some interfaces. Ends, with goodbyes, once this and all that came
/// from it are dropped.
#[derive(Clone)]
pub struct DnsSd {
    commands: mpsc::UnboundedSender<Command>,
    direct: watch::Receiver<Direct>,
    left_out: watch::Receiver<Option<Instant>>,
}

/// The word for a notice, if [`DnsSd::left_out`] was not long ago. Clients have the text.
pub const TOO_MANY_SERVICES: &str = "too_many_services";

/// Offered until dropped.
pub struct Advert {
    commands: mpsc::UnboundedSender<Command>,
    key: watch::Sender<Option<String>>,
    disputed: watch::Receiver<bool>,
}

/// Looks until dropped.
pub struct Browser {
    kind: String,
    commands: mpsc::UnboundedSender<Command>,
    key: watch::Sender<Arc<Vec<Found>>>,
    found: watch::Receiver<Arc<Vec<Found>>>,
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

/// The one form that the network knows for equal text, such as `ü` in place of `u` and two
/// dots (RFC 6762, section 16).
fn composed(text: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(text)
        .into_owned()
}

fn label(text: &str) -> bool {
    (1..=63).contains(&text.len()) && !text.chars().any(char::is_control)
}

fn kind_is_valid(kind: &str) -> bool {
    kind.split_once('.').is_some_and(|(name, protocol)| {
        // 15 letters and the underscore, but `_nmos-registration` exists.
        label(name) && name.starts_with('_') && matches!(protocol, "_tcp" | "_udp")
    })
}

fn txt_is_valid(txt: &[(String, String)]) -> bool {
    txt.iter()
        .map(|(k, v)| k.len() + v.len() + 2)
        .sum::<usize>()
        <= 1_000
        && txt.iter().all(|(key, value)| {
            !key.is_empty()
                && key.bytes().all(|b| (0x20..0x7f).contains(&b) && b != b'=')
                && key.len() + value.len() < 255
        })
}

impl DnsSd {
    /// On the cards with these addresses, with sockets of its own. For `host`, see
    /// [`DnsSd::start`].
    pub fn open(host: &str, interfaces: &[Ipv4Addr]) -> io::Result<Self> {
        if interfaces.is_empty() {
            return Err(invalid("no interface"));
        }
        let mut cards: Vec<Card> = Vec::new();
        for (at, &address) in interfaces.iter().enumerate() {
            let network = network_of(address);
            let name = network.as_ref().map(|n| n.name.as_str());
            let pair = open(address.into(), 0, name)?;
            cards.push(Card {
                // Without a number from the system, one that no card has.
                index: network.as_ref().map_or(u32::MAX - at as u32, |n| n.index),
                addresses: vec![(address.into(), network.map_or(32, |n| n.length))],
                v4: Some(pair),
                v6: None,
            });
        }
        let dns = Self::start(host)?;
        dns.set_cards(cards)?;
        Ok(dns)
    }

    /// Without a card at first; see [`DnsSd::set_cards`]. `host` is the name under `.local`
    /// for this computer's addresses, without dots. It should not be the one that the
    /// system itself uses.
    pub fn start(host: &str) -> io::Result<Self> {
        if !label(host) || host.len() > 50 || host.contains('.') {
            return Err(invalid("invalid host name"));
        }
        let mut seed = [0; 8];
        getrandom::fill(&mut seed).map_err(|_| io::Error::other("no random numbers"))?;
        let core = Core::new(host.to_owned(), u64::from_ne_bytes(seed));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let (commands, receiver) = mpsc::unbounded_channel();
        let (counts, direct) = watch::channel(Direct::default());
        let (leaves_out, left_out) = watch::channel(None);
        std::thread::Builder::new()
            .name("dns-sd".into())
            .spawn(move || runtime.block_on(run(core, receiver, (counts, leaves_out))))?;
        Ok(Self {
            commands,
            direct,
            left_out,
        })
    }

    /// The complete list of cards to use from now on. Call it again whenever a card came,
    /// went, has other addresses or was without its network: all names are then checked
    /// and told anew (RFC 6762, section 8). The answer comes, or its sender is gone, when
    /// the goodbyes were sent and the sockets of before are closed.
    pub fn set_cards(&self, cards: Vec<Card>) -> io::Result<std::sync::mpsc::Receiver<()>> {
        let mut seen = std::collections::HashSet::new();
        if !cards.iter().all(|c| c.index != 0 && seen.insert(c.index)) {
            return Err(invalid("a card without a number, or twice"));
        }
        for card in &cards {
            for pair in [&card.v4, &card.v6].into_iter().flatten() {
                pair.receive.set_nonblocking(true)?;
                pair.send.set_nonblocking(true)?;
            }
        }
        let (done, wait) = std::sync::mpsc::channel();
        self.send(Command::Cards(cards, done))?;
        Ok(wait)
    }

    /// Answers that went to one asker alone since the start.
    pub fn direct_answers(&self) -> Direct {
        *self.direct.borrow()
    }

    /// When services were last left out of the lists because of a limit. It moves on at most
    /// once a minute. Whoever is left out is heard again within an hour or so, so it is over
    /// if that was more than 75 minutes ago. See [`TOO_MANY_SERVICES`].
    pub fn left_out(&self) -> watch::Receiver<Option<Instant>> {
        self.left_out.clone()
    }

    pub fn advertise(&self, service: Service) -> io::Result<Advert> {
        let service = service.checked()?;
        let key = watch::channel(None).0;
        let (says, disputed) = watch::channel(false);
        self.send(Command::Advertise(service, key.clone(), says))?;
        Ok(Advert {
            commands: self.commands.clone(),
            key,
            disputed,
        })
    }

    pub fn browse(&self, kind: &str, subtype: Option<&str>) -> io::Result<Browser> {
        if !kind_is_valid(kind) || !subtype.is_none_or(label) {
            return Err(invalid("invalid service type"));
        }
        let (key, found) = watch::channel(Arc::new(Vec::new()));
        self.send(Command::Browse(
            kind.to_owned(),
            subtype.map(str::to_owned),
            key.clone(),
        ))?;
        Ok(Browser {
            kind: kind.to_owned(),
            commands: self.commands.clone(),
            key,
            found,
        })
    }

    fn send(&self, command: Command) -> io::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Advert {
    /// The name in use. `None` until it is certain that nobody else has it; changes if
    /// somebody turns up with it later.
    pub fn name(&self) -> watch::Receiver<Option<String>> {
        self.key.subscribe()
    }

    /// Others claim the name again and again, so there is no [`Advert::name`]. A faulty
    /// device does that, or somebody who wants to hide this one.
    pub fn is_disputed(&self) -> bool {
        *self.disputed.borrow()
    }

    /// Like dropping it, for a program that ends soon: `recv_timeout` on what this returns
    /// gives an error as soon as the goodbye was sent. Wait a second at most.
    pub fn withdraw(self) -> std::sync::mpsc::Receiver<()> {
        let (sent, wait) = std::sync::mpsc::channel();
        let _ = self
            .commands
            .send(Command::Withdraw(self.key.clone(), Some(sent)));
        wait
    }

    pub fn set_txt(&self, txt: Vec<(String, String)>) -> io::Result<()> {
        if !txt_is_valid(&txt) {
            return Err(invalid("invalid TXT record"));
        }
        self.commands
            .send(Command::Txt(self.key.clone(), txt))
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Drop for Advert {
    fn drop(&mut self) {
        // After `withdraw`, there is nothing left to do.
        let _ = self
            .commands
            .send(Command::Withdraw(self.key.clone(), None));
    }
}

impl Browser {
    /// All that is there now, in a fixed order.
    pub fn list(&self) -> Arc<Vec<Found>> {
        self.found.borrow().clone()
    }

    /// For a person who opens the list, or uses something that is missing in it: ask anew at
    /// once, at most once a minute. Never call it by a timer: the pauses between questions
    /// must grow (RFC 6762, section 5.2).
    pub fn search_again(&self) {
        let _ = self.commands.send(Command::Again);
    }

    /// A stream is set up with the service of this name. That alone gives it no preference,
    /// since anybody can say a name; see [`Needed::connected`].
    pub fn need(&self, name: &str) -> io::Result<Needed> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = composed(name);
        if !label(&name) {
            return Err(invalid("invalid name"));
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let _ = self
            .commands
            .send(Command::Need(id, self.kind.clone(), name));
        Ok(Needed {
            commands: self.commands.clone(),
            id,
        })
    }

    /// Waits until the list has changed since the last call.
    pub async fn changed(&mut self) -> Arc<Vec<Found>> {
        // The sender is ours, so it is never gone.
        let _ = self.found.changed().await;
        self.found.borrow_and_update().clone()
    }
}

/// Holds until dropped.
pub struct Needed {
    commands: mpsc::UnboundedSender<Command>,
    id: u64,
}

impl Needed {
    /// The stream is connected to this address and port, and got it as this service. Call it
    /// only once the other side has really answered there, never with what the list says.
    /// As long as the list agrees, the service does not have to go for others, and this
    /// address comes first. Forged records can still end it in the list, as for every name in
    /// multicast DNS, so the stream keeps its own address and never ends because of the list.
    /// If streams are connected to two computers under one name, the list shows the first.
    pub fn connected(&self, address: SocketAddr) {
        let _ = self.commands.send(Command::Connected(self.id, address));
    }

    /// Call it when the stream has lost its sound, when it hears something again, and when it
    /// is asked to play; never by a timer. If the service is missing, or goes missing later,
    /// that begins one new search, at most one a minute for everybody together.
    pub fn look(&self) {
        let _ = self.commands.send(Command::Look(self.id));
    }
}

impl Drop for Needed {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Release(self.id));
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Unbrowse(self.key.clone()));
    }
}

/// A card, and the length of its network.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Network {
    pub(crate) name: String,
    pub(crate) index: u32,
    pub(crate) length: u8,
}

/// The card with this address. Two cards can be in one network, such as cable and Wi-Fi at
/// home, so the table of routes alone does not tell.
pub(crate) fn network_of(address: Ipv4Addr) -> Option<Network> {
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    let has_it = |name: &str| {
        let path = std::path::Path::new("/sys/class/net").join(name);
        let index = std::fs::read_to_string(path.join("ifindex")).ok()?;
        let index = index.trim().parse().ok()?;
        let same = on_one_card(address, InterfaceIndexOrAddress::Index(index)).ok()?;
        same.then_some(index)
    };
    find_card(&table, address, has_it)
}

/// Of the cards that `has_it` gives a number, the one with the nearest network without a
/// router. Numbers in the table are in the order of the computer.
fn find_card(
    table: &str,
    address: Ipv4Addr,
    has_it: impl Fn(&str) -> Option<u32>,
) -> Option<Network> {
    let own = u32::from_ne_bytes(address.octets());
    let networks = table.lines().skip(1).filter_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        let number = |at: usize| u32::from_str_radix(fields.get(at)?, 16).ok();
        let (to, router, mask) = (number(1)?, number(2)?, number(7)?);
        if mask == 0 || router != 0 || own & mask != to {
            return None;
        }
        Some(Network {
            name: fields[0].to_owned(),
            index: has_it(fields[0])?,
            length: mask.count_ones() as u8,
        })
    });
    networks.max_by_key(|network| network.length)
}

/// Whether `other` is the card with `address`, or an address on it. A socket can join a group
/// only once on each card, and the system says so the second time. Nothing is sent to do
/// this: every computer listens to this group on each card anyway.
pub(crate) fn on_one_card(address: Ipv4Addr, other: InterfaceIndexOrAddress) -> io::Result<bool> {
    const ALL_HOSTS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 1);
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.join_multicast_v4(&ALL_HOSTS, &address)?;
    match socket.join_multicast_v4_n(&ALL_HOSTS, &other) {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => Ok(true),
        Err(error) => Err(error),
    }
}

impl Pair {
    /// `card` is the name of the network card and `index` its number. `address` is one of
    /// its own; for IPv6 it must be link-local.
    pub fn open(card: &str, index: u32, address: IpAddr) -> io::Result<Self> {
        open(address, index, Some(card))
    }
}

fn open(address: IpAddr, index: u32, card: Option<&str>) -> io::Result<Pair> {
    let usable = match address {
        IpAddr::V4(ip) => !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unicast_link_local() && index != 0,
    };
    if !usable {
        return Err(invalid("not an address of a card, or not link-local"));
    }
    let on_card = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => SocketAddr::from((ip, PORT)),
        IpAddr::V6(ip) => SocketAddrV6::new(ip, PORT, 0, index).into(),
    };
    let socket = |ip: IpAddr| {
        let domain = Domain::for_address(on_card(ip));
        let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
        if ip.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        socket.set_reuse_address(true)?;
        #[cfg(all(unix, not(target_os = "linux")))]
        socket.set_reuse_port(true)?;
        #[cfg(target_os = "linux")]
        if let Some(card) = card {
            socket.bind_device(Some(card.as_bytes()))?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = card;
        socket.bind(&on_card(ip).into())?;
        io::Result::Ok(socket)
    };
    let group = if address.is_ipv4() {
        GROUP.into()
    } else {
        GROUP_V6.into()
    };
    let (receive, send) = (socket(group)?, socket(address)?);
    // 255 for everything (section 11), and other programs on this computer must hear us.
    match address {
        IpAddr::V4(address) => {
            #[cfg(target_os = "linux")]
            receive.set_multicast_all_v4(false)?;
            receive.join_multicast_v4(&GROUP, &address)?;
            send.set_multicast_if_v4(&address)?;
            send.set_multicast_ttl_v4(255)?;
            send.set_ttl_v4(255)?;
            send.set_multicast_loop_v4(true)?;
        }
        IpAddr::V6(_) => {
            #[cfg(target_os = "linux")]
            receive.set_multicast_all_v6(false)?;
            receive.join_multicast_v6(&GROUP_V6, index)?;
            send.set_multicast_if_v6(index)?;
            send.set_multicast_hops_v6(255)?;
            send.set_unicast_hops_v6(255)?;
            send.set_multicast_loop_v6(true)?;
        }
    }
    // So it receives nothing: the group itself never sends.
    send.connect(&on_card(group).into())?;
    Ok(Pair {
        receive: receive.into(),
        send: send.into(),
    })
}

/// Only to somebody on the same network, never through a router: whoever forges the sender
/// of a question must not make us send to the world (RFC 6762, section 11). The core has
/// checked it already. For IPv6 the kernel ignores the flag, but there we send from a
/// link-local address, which no router may pass on.
fn send_near(socket: &tokio::net::UdpSocket, bytes: &[u8], to: SocketAddr) -> io::Result<usize> {
    socket2::SockRef::from(socket).send_to_with_flags(bytes, &to.into(), DONT_ROUTE)
}

/// A socket to send with. The task that receives ends with it.
struct Line {
    link: Link,
    send: tokio::net::UdpSocket,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Line {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// As it came: read one by one, so that many large ones never lie in memory together.
type Heard = (Link, SocketAddr, Vec<u8>);

struct Told {
    id: u64,
    name: watch::Sender<Option<String>>,
    disputed: watch::Sender<bool>,
}

struct Owner {
    core: Core,
    lines: Vec<Line>,
    heard: mpsc::Sender<Heard>,
    adverts: Vec<Told>,
    browses: Vec<(u64, watch::Sender<Arc<Vec<Found>>>)>,
    counts: watch::Sender<Direct>,
    left_out: watch::Sender<Option<Instant>>,
    /// Lines that are used once more, for goodbyes.
    old_lines: Vec<Line>,
    /// Dropped after the next messages were sent.
    waiting: Vec<std::sync::mpsc::Sender<()>>,
    /// The state of the records that was published.
    revision: u64,
    started: Instant,
}

async fn run(
    core: Core,
    mut commands: mpsc::UnboundedReceiver<Command>,
    (counts, left_out): (watch::Sender<Direct>, watch::Sender<Option<Instant>>),
) {
    // Bounded: a flood is dropped by the kernel, not collected here.
    let (heard, mut datagrams) = mpsc::channel(64);
    let mut owner = Owner {
        core,
        lines: Vec::new(),
        heard,
        adverts: Vec::new(),
        browses: Vec::new(),
        counts,
        left_out,
        old_lines: Vec::new(),
        waiting: Vec::new(),
        revision: 0,
        started: Instant::now(),
    };
    loop {
        let wake = owner
            .core
            .wake()
            .map(|at| owner.started + Duration::from_millis(at));
        let mut out = Vec::new();
        let sleep = async {
            match wake {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            command = commands.recv() => match command {
                Some(command) => owner.command(command, &mut out),
                None => {
                    let now = owner.now();
                    owner.core.withdraw_all(now, &mut out);
                    owner.send(out);
                    return;
                }
            },
            Some((link, from, bytes)) = datagrams.recv() => {
                if let Ok(message) = wire::Message::read(&bytes) {
                    let now = owner.now();
                    owner.core.receive(link, from, message, now, &mut out);
                }
            }
            () = sleep => {}
        }
        if owner.old_lines.is_empty() {
            let now = owner.now();
            owner.core.poll(now, &mut out);
        }
        owner.send(out);
        for mut line in std::mem::take(&mut owner.old_lines) {
            // Until the socket is really closed.
            line.reader.abort();
            let _ = (&mut line.reader).await;
        }
        owner.waiting.clear();
        owner.publish();
    }
}

async fn read(link: Link, socket: tokio::net::UdpSocket, heard: mpsc::Sender<Heard>) {
    let mut bytes = vec![0; MAX_DATAGRAM];
    let mut pause = SHORT_PAUSE;
    loop {
        match socket.recv_from(&mut bytes).await {
            Ok((len, from)) => {
                pause = SHORT_PAUSE;
                let bytes = bytes[..len].to_vec();
                if heard.send((link, from, bytes)).await.is_err() {
                    return;
                }
            }
            // An error of an earlier send, or a card that is down for now.
            Err(_) => {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(100 * SHORT_PAUSE);
            }
        }
    }
}

impl Owner {
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn command(&mut self, command: Command, out: &mut Vec<Outgoing>) {
        let now = self.now();
        match command {
            Command::Advertise(service, name, disputed) => {
                let id = self.core.advertise(service, now);
                self.adverts.push(Told { id, name, disputed });
            }
            Command::Txt(key, txt) => {
                if let Some(told) = self.adverts.iter().find(|a| a.name.same_channel(&key)) {
                    self.core.set_txt(told.id, txt, now);
                }
            }
            Command::Withdraw(key, sent) => {
                self.waiting.extend(sent);
                let mut all = self.adverts.iter();
                if let Some(at) = all.position(|a| a.name.same_channel(&key)) {
                    self.core
                        .withdraw(self.adverts.swap_remove(at).id, now, out);
                }
            }
            Command::Browse(kind, subtype, key) => {
                let id = self.core.browse(&kind, subtype.as_deref(), now);
                self.browses.push((id, key));
            }
            Command::Cards(cards, done) => {
                let mut lines = Vec::new();
                let mut places = Vec::new();
                for card in cards {
                    let mut sources = Vec::new();
                    let mut line = |pair: Option<Pair>, v6| {
                        let from = pair.as_ref().and_then(|p| p.send.local_addr().ok());
                        sources.extend(from.map(|a| a.ip()));
                        let link = Link {
                            card: card.index,
                            v6,
                        };
                        let line = pair.and_then(|pair| self.line(link, pair).ok());
                        let works = line.is_some();
                        lines.extend(line);
                        works
                    };
                    let (v4, v6) = (line(card.v4, false), line(card.v6, true));
                    places.push(Place {
                        card: card.index,
                        v4,
                        v6,
                        addresses: card.addresses,
                        sources,
                    });
                }
                self.old_lines = std::mem::replace(&mut self.lines, lines);
                self.core.set_places(places, now, out);
                self.waiting.push(done);
            }
            Command::Again => self.core.search_again(now),
            Command::Need(id, kind, name) => self.core.need(id, &kind, &name),
            Command::Look(id) => self.core.look_for(id, now),
            Command::Connected(id, address) => self.core.connected(id, address),
            Command::Release(id) => self.core.release(id),
            Command::Unbrowse(key) => {
                if let Some(at) = self.browses.iter().position(|(_, k)| k.same_channel(&key)) {
                    self.core.stop(self.browses.swap_remove(at).0);
                }
            }
        }
    }

    fn line(&self, link: Link, pair: Pair) -> io::Result<Line> {
        let receive = tokio::net::UdpSocket::from_std(pair.receive)?;
        let send = tokio::net::UdpSocket::from_std(pair.send)?;
        let reader = tokio::spawn(read(link, receive, self.heard.clone()));
        Ok(Line { link, send, reader })
    }

    /// Never waits: a card that does not take a message must not stop the others.
    fn send(&self, out: Vec<Outgoing>) {
        let lines = if self.old_lines.is_empty() {
            &self.lines
        } else {
            &self.old_lines
        };
        for outgoing in out {
            let Some(line) = lines.iter().find(|l| l.link == outgoing.link) else {
                continue;
            };
            let bytes = outgoing.message.write();
            // Lost is lost: everything here is repeated.
            let _ = match outgoing.to {
                To::Group => socket2::SockRef::from(&line.send).send(&bytes),
                To::One(address) => send_near(&line.send, &bytes, address),
            };
        }
    }

    fn publish(&mut self) {
        let counts = self.core.counts();
        self.counts.send_if_modified(|old| {
            let new = *old != counts;
            *old = counts;
            new
        });
        let last = self.core.left_out();
        let last = last.map(|at| self.started + Duration::from_millis(at));
        self.left_out.send_if_modified(|old| {
            let minute = Duration::from_secs(60);
            let new = last.is_some_and(|new| old.is_none_or(|old| new >= old + minute));
            if new {
                *old = last;
            }
            new
        });
        for told in &self.adverts {
            let disputed = self.core.disputed(told.id);
            told.disputed
                .send_if_modified(|old| std::mem::replace(old, disputed) != disputed);
            let name = self.core.advertised(told.id);
            told.name.send_if_modified(|old| {
                let new = *old != name;
                if new {
                    old.clone_from(&name);
                }
                new
            });
        }
        if self.revision == self.core.revision() {
            return;
        }
        self.revision = self.core.revision();
        for (id, key) in &self.browses {
            let found = self.core.found(*id);
            key.send_if_modified(|old| {
                let new = **old != found;
                if new {
                    *old = Arc::new(found);
                }
                new
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the kernel shows it on a computer with the lowest byte first.
    #[test]
    #[cfg(target_endian = "little")]
    fn the_nearest_network_counts() {
        let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
            eth0\t00000000\t010200C0\t0003\t0\t0\t0\t00000000\n\
            eth0\t000200C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\n\
            eth1\t000200C0\t00000000\t0001\t0\t0\t0\t80FFFFFF\n";
        let card = |name: &str, index, length| {
            let name = name.to_owned();
            Some(Network {
                name,
                index,
                length,
            })
        };
        let number = |name: &str| name.strip_prefix("eth")?.parse().ok();
        let find = |last| find_card(table, Ipv4Addr::new(192, 0, 2, last), number);
        assert_eq!(find(9), card("eth1", 1, 25));
        assert_eq!(find(200), card("eth0", 0, 24));
        let away = Ipv4Addr::new(198, 51, 100, 1);
        assert_eq!(find_card(table, away, number), None);
        // Cable and Wi-Fi in one network: the card that has the address counts, whichever
        // comes last in the table.
        let two = table.replace("80FFFFFF", "00FFFFFF");
        for (name, index) in [("eth0", 0), ("eth1", 1)] {
            let has_it = |asked: &str| (asked == name).then_some(index);
            let found = find_card(&two, Ipv4Addr::new(192, 0, 2, 9), has_it);
            assert_eq!(found, card(name, index, 24));
        }
        assert_eq!(find_card(&two, Ipv4Addr::new(192, 0, 2, 9), |_| None), None);
    }

    #[test]
    fn equal_text_gets_one_form() {
        assert_eq!(composed("Ku\u{308}che"), "K\u{fc}che");
        assert_eq!(composed("\u{1112}\u{1161}\u{11ab}"), "\u{d55c}");
        // These only look alike, so they stay as they are.
        assert_eq!(composed("\u{fb01}x 2\u{b2}"), "\u{fb01}x 2\u{b2}");
        // The length counts afterwards: 63 bytes here, and 93 before.
        let service = |name: String| Service {
            name,
            kind: "_x._tcp".into(),
            subtypes: Vec::new(),
            port: 1,
            txt: Vec::new(),
        };
        let dns = DnsSd::start("cassist-test").unwrap();
        let long = "u\u{308}".repeat(31);
        assert!(dns.advertise(service(format!("{long}x"))).is_ok());
        assert!(dns.advertise(service(format!("{long}xx"))).is_err());
    }

    #[test]
    fn a_name_that_cannot_exist_is_not_needed() {
        let dns = DnsSd::start("cassist-test").unwrap();
        let browser = dns.browse("_rtsp._tcp", None).unwrap();
        assert!(browser.need("").is_err());
        assert!(browser.need(&"x".repeat(64)).is_err());
        browser.need("Studio A").unwrap().look();
        assert!(dns.left_out().borrow().is_none());
    }

    #[test]
    fn cards_without_a_number_are_refused() {
        let dns = DnsSd::start("cassist-test").unwrap();
        let card = |index| Card {
            index,
            addresses: Vec::new(),
            v4: None,
            v6: None,
        };
        assert!(dns.set_cards(vec![card(0)]).is_err());
        assert!(dns.set_cards(vec![card(3), card(3)]).is_err());
        // Without any socket: no message, no error, and an end.
        let done = dns.set_cards(vec![card(3)]).unwrap();
        assert!(done.recv_timeout(Duration::from_secs(5)).is_err());
        assert_eq!(dns.direct_answers(), Direct::default());
    }

    #[tokio::test]
    async fn sends_nothing_through_a_router() {
        let near = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await.unwrap();
        assert!(send_near(&socket, b"x", near.local_addr().unwrap()).is_ok());
        // Reserved for documentation (RFC 5737), so on no network of this computer.
        assert!(send_near(&socket, b"x", "192.0.2.1:9".parse().unwrap()).is_err());
    }
}
