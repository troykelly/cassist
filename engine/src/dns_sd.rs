// SPDX-License-Identifier: Apache-2.0
//! Finding and offering services on the local network: multicast DNS (RFC 6762) with
//! service discovery (RFC 6763). Uses only the interfaces it is given, and sends
//! nothing unless something is offered or looked for.
//!
//! IPv4 only for now; IPv6 addresses in answers are passed on. A name on the network
//! proves nothing about who uses it.

mod core;
mod wire;

use self::core::{Core, Outgoing, To};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

pub(crate) const PORT: u16 = 5353;
const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MAX_DATAGRAM: usize = 9_000;
/// `MSG_DONTROUTE`, the same number on Linux and macOS.
const DONT_ROUTE: i32 = 4;

/// Something this computer offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// For people, 1 to 63 bytes. If somebody else has it, a number is added.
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
    /// The interface where it was seen.
    pub interface: Ipv4Addr,
    pub host: String,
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
    Advertise(Service, watch::Sender<Option<String>>),
    Txt(watch::Sender<Option<String>>, Vec<(String, String)>),
    /// The other side of `mpsc` ends once the goodbye is on its way.
    Withdraw(
        watch::Sender<Option<String>>,
        Option<std::sync::mpsc::Sender<()>>,
    ),
    Browse(String, Option<String>, watch::Sender<Arc<Vec<Found>>>),
    Unbrowse(watch::Sender<Arc<Vec<Found>>>),
}

/// Multicast DNS on some interfaces. Ends, with goodbyes, once this and all that came
/// from it are dropped.
#[derive(Clone)]
pub struct DnsSd {
    commands: mpsc::UnboundedSender<Command>,
}

/// Offered until dropped.
pub struct Advert {
    commands: mpsc::UnboundedSender<Command>,
    key: watch::Sender<Option<String>>,
}

/// Looks until dropped.
pub struct Browser {
    commands: mpsc::UnboundedSender<Command>,
    key: watch::Sender<Arc<Vec<Found>>>,
    found: watch::Receiver<Arc<Vec<Found>>>,
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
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
    /// `host` is the name under `.local` for this computer's addresses, without dots.
    /// It should not be the one that the system itself uses.
    pub fn open(host: &str, interfaces: &[Ipv4Addr]) -> io::Result<Self> {
        if !label(host) || host.len() > 50 || host.contains('.') || interfaces.is_empty() {
            return Err(invalid("invalid host name or no interface"));
        }
        let sockets = interfaces
            .iter()
            .map(|&interface| open(interface))
            .collect::<io::Result<Vec<_>>>()?;
        let mut seed = [0; 8];
        getrandom::fill(&mut seed).map_err(|_| io::Error::other("no random numbers"))?;
        let core = Core::new(
            host.to_owned(),
            interfaces.to_vec(),
            u64::from_ne_bytes(seed),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let (commands, receiver) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("dns-sd".into())
            .spawn(move || runtime.block_on(run(core, sockets, receiver)))?;
        Ok(Self { commands })
    }

    pub fn advertise(&self, service: Service) -> io::Result<Advert> {
        if !label(&service.name)
            || !kind_is_valid(&service.kind)
            || !service.subtypes.iter().all(|s| label(s))
            || service.port == 0
            || !txt_is_valid(&service.txt)
        {
            return Err(invalid("invalid service"));
        }
        let key = watch::channel(None).0;
        self.send(Command::Advertise(service, key.clone()))?;
        Ok(Advert {
            commands: self.commands.clone(),
            key,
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

    /// Waits until the list has changed since the last call.
    pub async fn changed(&mut self) -> Arc<Vec<Found>> {
        // The sender is ours, so it is never gone.
        let _ = self.found.changed().await;
        self.found.borrow_and_update().clone()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Unbrowse(self.key.clone()));
    }
}

/// Bound to the group, so nothing sent to this computer alone arrives here, and nothing
/// from other interfaces. Other programs can use the port as well.
fn open(interface: Ipv4Addr) -> io::Result<Socket> {
    if interface.is_unspecified() || interface.is_multicast() || interface.is_broadcast() {
        return Err(invalid("not an interface address"));
    }
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    #[cfg(target_os = "linux")]
    socket.set_multicast_all_v4(false)?;
    socket.bind(&SocketAddr::from((GROUP, PORT)).into())?;
    socket.join_multicast_v4(&GROUP, &interface)?;
    socket.set_multicast_if_v4(&interface)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_ttl_v4(255)?;
    // Other programs on this computer must hear us.
    socket.set_multicast_loop_v4(true)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// Only to somebody on the same network, never through a router: whoever forges the sender
/// of a question must not make us send to the world (RFC 6762, section 11).
fn send_near(socket: &tokio::net::UdpSocket, bytes: &[u8], to: SocketAddr) -> io::Result<usize> {
    socket2::SockRef::from(socket).send_to_with_flags(bytes, &to.into(), DONT_ROUTE)
}

struct Owner {
    core: Core,
    sockets: Vec<Arc<tokio::net::UdpSocket>>,
    adverts: Vec<(u64, watch::Sender<Option<String>>)>,
    browses: Vec<(u64, watch::Sender<Arc<Vec<Found>>>)>,
    /// Dropped after the next messages were sent.
    waiting: Vec<std::sync::mpsc::Sender<()>>,
    /// The state of the records that was published.
    revision: u64,
    started: Instant,
}

async fn run(core: Core, sockets: Vec<Socket>, mut commands: mpsc::UnboundedReceiver<Command>) {
    let sockets: io::Result<Vec<_>> = sockets
        .into_iter()
        .map(|s| tokio::net::UdpSocket::from_std(s.into()).map(Arc::new))
        .collect();
    let Ok(sockets) = sockets else { return };
    // Bounded: a flood is dropped by the kernel, not collected here.
    let (sender, mut datagrams) = mpsc::channel(64);
    for (interface, socket) in sockets.iter().enumerate() {
        tokio::spawn(read(interface, socket.clone(), sender.clone()));
    }
    let mut owner = Owner {
        core,
        sockets,
        adverts: Vec::new(),
        browses: Vec::new(),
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
                    owner.send(out).await;
                    return;
                }
            },
            Some((interface, from, message)) = datagrams.recv() => {
                let now = owner.now();
                owner.core.receive(interface, from, message, now, &mut out);
            }
            () = sleep => {}
        }
        let now = owner.now();
        owner.core.poll(now, &mut out);
        owner.send(out).await;
        owner.waiting.clear();
        owner.publish();
    }
}

async fn read(
    interface: usize,
    socket: Arc<tokio::net::UdpSocket>,
    sender: mpsc::Sender<(usize, SocketAddr, wire::Message)>,
) {
    let mut bytes = vec![0; MAX_DATAGRAM];
    loop {
        match socket.recv_from(&mut bytes).await {
            Ok((len, from)) => {
                if let Ok(message) = wire::Message::read(&bytes[..len]) {
                    if sender.send((interface, from, message)).await.is_err() {
                        return;
                    }
                }
            }
            // An error of an earlier send, or an interface that is down for now.
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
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
            Command::Advertise(service, key) => {
                self.adverts.push((self.core.advertise(service, now), key));
            }
            Command::Txt(key, txt) => {
                if let Some((id, _)) = self.adverts.iter().find(|(_, k)| k.same_channel(&key)) {
                    self.core.set_txt(*id, txt, now);
                }
            }
            Command::Withdraw(key, sent) => {
                self.waiting.extend(sent);
                if let Some(at) = self.adverts.iter().position(|(_, k)| k.same_channel(&key)) {
                    self.core.withdraw(self.adverts.swap_remove(at).0, now, out);
                }
            }
            Command::Browse(kind, subtype, key) => {
                let id = self.core.browse(&kind, subtype.as_deref(), now);
                self.browses.push((id, key));
            }
            Command::Unbrowse(key) => {
                if let Some(at) = self.browses.iter().position(|(_, k)| k.same_channel(&key)) {
                    self.core.stop(self.browses.swap_remove(at).0);
                }
            }
        }
    }

    async fn send(&self, out: Vec<Outgoing>) {
        for outgoing in out {
            let socket = &self.sockets[outgoing.interface];
            let bytes = outgoing.message.write();
            // Lost is lost: everything here is repeated.
            let _ = match outgoing.to {
                To::Group => {
                    let group = SocketAddrV4::new(GROUP, PORT);
                    socket.send_to(&bytes, group).await
                }
                To::One(address) => send_near(socket, &bytes, address),
            };
        }
    }

    fn publish(&mut self) {
        for (id, key) in &self.adverts {
            let name = self.core.advertised(*id);
            key.send_if_modified(|old| {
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

    #[tokio::test]
    async fn sends_nothing_through_a_router() {
        let near = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await.unwrap();
        assert!(send_near(&socket, b"x", near.local_addr().unwrap()).is_ok());
        // Reserved for documentation (RFC 5737), so on no network of this computer.
        assert!(send_near(&socket, b"x", "192.0.2.1:9".parse().unwrap()).is_err());
    }
}
