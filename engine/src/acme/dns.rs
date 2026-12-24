// SPDX-License-Identifier: Apache-2.0
//! The few questions to DNS that ACME needs. Asks the resolvers of this computer, and
//! for the proof itself the servers that are responsible for the zone, because every
//! resolver on the way may remember an old answer.

use super::problem::Code;
use domain::{
    base::{iana::Rcode, Message, ParsedName, Rtype},
    rdata::{Aaaa, Cname, Ns, Txt, A},
};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    time::timeout,
};

const TRY: Duration = Duration::from_secs(4);
const TRIES: usize = 2;
const MAX_CNAMES: usize = 8;
const MAX_SERVERS: usize = 12;

/// A complete message. `domain` reads it where it is.
struct Packet(Vec<u8>);

impl Packet {
    fn read(&self) -> Message<&[u8]> {
        Message::from_octets(self.0.as_slice()).expect("checked before")
    }

    /// One question, as in RFC 1035, section 4.1.
    fn question(about: &str, kind: Rtype, recurse: bool) -> Option<Self> {
        let mut bytes = vec![0; 12];
        getrandom::fill(&mut bytes[..2]).ok()?;
        bytes[2] = u8::from(recurse);
        bytes[5] = 1;
        for label in about.split('.') {
            let length = u8::try_from(label.len()).ok();
            bytes.push(length.filter(|length| (1..=63).contains(length))?);
            bytes.extend_from_slice(label.as_bytes());
        }
        bytes.push(0);
        if bytes.len() > 12 + 255 {
            return None;
        }
        bytes.extend_from_slice(&kind.to_int().to_be_bytes());
        bytes.extend_from_slice(&[0, 1]);
        Some(Self(bytes))
    }

    /// The answer to exactly this question.
    fn answer(bytes: Vec<u8>, question: &Self) -> Option<Self> {
        Message::from_octets(bytes.as_slice()).ok()?;
        let answer = Self(bytes);
        answer.read().is_answer(&question.read()).then_some(answer)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Dns {
    /// Those of this computer if it is empty.
    pub(super) resolvers: Vec<SocketAddr>,
    /// Of the responsible servers. Always 53, but for tests.
    pub(super) port: u16,
}

/// What the responsible servers say about a proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    /// Every server that answered has it.
    Everywhere,
    NotYet,
    /// None could be asked, for example because the network allows only its own
    /// resolver.
    Unknown,
}

/// In small letters and without the last dot.
fn text(name: &ParsedName<&[u8]>) -> String {
    name.to_string().trim_end_matches('.').to_ascii_lowercase()
}

/// The name itself, then without its first label, and so on. Not the last one alone.
pub(super) fn parents(name: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(name), |name| Some(name.split_once('.')?.1))
        .filter(|name| name.contains('.'))
}

impl Dns {
    /// Where a proof for `start` has to be written: at the end of its CNAMEs.
    pub(super) async fn follow(&self, start: &str) -> Result<String, Code> {
        let mut current = start.to_owned();
        for _ in 0..=MAX_CNAMES {
            let answer = self.ask(&current, Rtype::CNAME).await?;
            let next = answer.read().answer().ok().and_then(|records| {
                let mut records = records.limit_to::<Cname<ParsedName<&[u8]>>>().flatten();
                let record = records.find(|record| text(record.owner()) == current)?;
                Some(text(record.data().cname()))
            });
            match next {
                Some(next) => current = next,
                None => return Ok(current),
            }
        }
        Err(Code::ZoneNotFound)
    }

    /// The addresses of the servers that are responsible for `of`.
    pub(super) async fn responsible(&self, of: &str) -> Result<Vec<SocketAddr>, Code> {
        for zone in parents(of) {
            let answer = self.ask(zone, Rtype::NS).await?;
            let servers: Vec<String> = match answer.read().answer() {
                Ok(records) => records
                    .limit_to::<Ns<ParsedName<&[u8]>>>()
                    .flatten()
                    .filter(|record| text(record.owner()) == zone)
                    .map(|record| text(record.data().nsdname()))
                    .take(MAX_SERVERS)
                    .collect(),
                Err(_) => Vec::new(),
            };
            if servers.is_empty() {
                continue;
            }
            let mut addresses = Vec::new();
            for server in &servers {
                // One that has no address is left out.
                addresses.extend(self.addresses(server).await.unwrap_or_default());
            }
            addresses.truncate(MAX_SERVERS);
            return Ok(addresses);
        }
        Ok(Vec::new())
    }

    async fn addresses(&self, host: &str) -> Result<Vec<SocketAddr>, Code> {
        let v4 = self.ask(host, Rtype::A).await?;
        let v4 = v4.read();
        let v4 = v4.answer().map_err(|_| Code::NoInternet)?;
        let v4 = v4.limit_to::<A>().flatten();
        let mut found: Vec<IpAddr> = v4.map(|record| record.data().addr().into()).collect();
        // Many homes have no IPv6, so only if there is nothing else.
        if found.is_empty() {
            let v6 = self.ask(host, Rtype::AAAA).await?;
            let v6 = v6.read();
            let v6 = v6.answer().map_err(|_| Code::NoInternet)?;
            let v6 = v6.limit_to::<Aaaa>().flatten();
            found = v6.map(|record| record.data().addr().into()).collect();
        }
        let found = found.into_iter().take(2);
        Ok(found.map(|ip| SocketAddr::new(ip, self.port)).collect())
    }

    /// Asks the responsible servers themselves, all at once.
    pub(super) async fn look(&self, servers: &[SocketAddr], at: &str, value: &str) -> Seen {
        let questions = servers.iter().map(|server| async move {
            let answer = exchange(*server, at, Rtype::TXT, false).await?;
            let answer = answer.read();
            // A resolver on the way may answer from its memory, which can be old.
            if !answer.header().aa() {
                return None;
            }
            let code = answer.header().rcode();
            // Any other one, such as a refusal, says nothing about the record.
            if code != Rcode::NOERROR && code != Rcode::NXDOMAIN {
                return None;
            }
            let mut records = answer.answer().ok()?.limit_to::<Txt<&[u8]>>().flatten();
            let is_there = records.any(|record| {
                text(record.owner()) == at
                    && record.data().iter().flatten().copied().eq(value.bytes())
            });
            Some(is_there)
        });
        let answers = futures_util::future::join_all(questions).await;
        let mut known = answers.into_iter().flatten().peekable();
        if known.peek().is_none() {
            return Seen::Unknown;
        }
        match known.all(|is_there| is_there) {
            true => Seen::Everywhere,
            false => Seen::NotYet,
        }
    }

    /// Asks the resolvers of this computer, one after the other.
    async fn ask(&self, about: &str, kind: Rtype) -> Result<Packet, Code> {
        let system;
        let resolvers = match self.resolvers.is_empty() {
            true => {
                system = system_resolvers();
                &system
            }
            false => &self.resolvers,
        };
        for resolver in resolvers {
            if let Some(answer) = exchange(*resolver, about, kind, true).await {
                if matches!(
                    answer.read().header().rcode(),
                    Rcode::NOERROR | Rcode::NXDOMAIN
                ) {
                    return Ok(answer);
                }
            }
        }
        Err(Code::NoInternet)
    }
}

async fn exchange(server: SocketAddr, about: &str, kind: Rtype, recurse: bool) -> Option<Packet> {
    let question = Packet::question(about, kind, recurse)?;
    for _ in 0..TRIES {
        match timeout(TRY, over_udp(server, &question)).await {
            Ok(Some(answer)) if answer.read().header().tc() => {
                return timeout(TRY, over_tcp(server, &question)).await.ok()?;
            }
            Ok(Some(answer)) => return Some(answer),
            // Refused at once: no use in asking again.
            Ok(None) => return None,
            Err(_) => {}
        }
    }
    None
}

async fn over_udp(server: SocketAddr, question: &Packet) -> Option<Packet> {
    let any: SocketAddr = match server {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(any).await.ok()?;
    // From here on, only this server is heard.
    socket.connect(server).await.ok()?;
    socket.send(&question.0).await.ok()?;
    let mut buffer = vec![0; 4096];
    loop {
        let length = socket.recv(&mut buffer).await.ok()?;
        if let Some(answer) = Packet::answer(buffer[..length].to_vec(), question) {
            return Some(answer);
        }
    }
}

async fn over_tcp(server: SocketAddr, question: &Packet) -> Option<Packet> {
    let mut stream = TcpStream::connect(server).await.ok()?;
    let length = u16::try_from(question.0.len()).ok()?;
    let message = [&length.to_be_bytes(), question.0.as_slice()].concat();
    stream.write_all(&message).await.ok()?;
    let length = stream.read_u16().await.ok()?;
    let mut answer = vec![0; length.into()];
    stream.read_exact(&mut answer).await.ok()?;
    Packet::answer(answer, question)
}

fn system_resolvers() -> Vec<SocketAddr> {
    // Read each time, because it changes with the network.
    parse(&std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default())
}

fn parse(conf: &str) -> Vec<SocketAddr> {
    let servers = conf.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let server = (words.next()? == "nameserver").then(|| words.next())??;
        Some(SocketAddr::new(server.parse().ok()?, 53))
    });
    servers.take(3).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_resolvers_of_this_computer() {
        let conf = "# nameserver 192.0.2.9\nsearch home\nnameserver 127.0.0.53\n\
                    nameserver fe80::1%eth0\nnameserver ::1\nnameserver nonsense\n";
        let expected: Vec<SocketAddr> = vec![
            "127.0.0.53:53".parse().unwrap(),
            "[::1]:53".parse().unwrap(),
        ];
        assert_eq!(parse(conf), expected);
        assert!(parse("").is_empty());
    }

    /// As from a hostile server: cut, too long, pointing in a circle, or about
    /// something else.
    #[test]
    fn reads_only_the_answer_to_its_question() {
        let question = Packet::question("a.example.com", Rtype::TXT, true).unwrap();
        assert!(Packet::answer(question.0.clone(), &question).is_none());
        let mut good = question.0.clone();
        good[2] |= 0x80;
        assert!(Packet::answer(good.clone(), &question).is_some());
        for at in [0, 1, 20, good.len() - 1] {
            let mut other = good.clone();
            other[at] ^= 1;
            assert!(Packet::answer(other, &question).is_none(), "{at}");
        }
        for length in 0..good.len() {
            assert!(Packet::answer(good[..length].to_vec(), &question).is_none());
        }
        // One record that says it is there, and is not, or names itself.
        good[7] = 1;
        for tail in [
            &[][..],
            &[0xc0, 0x1f][..],
            &[0xc0, 0x0c, 0, 16, 0, 1, 0, 0, 0, 9, 0xff, 0xff][..],
        ] {
            let bytes = [good.as_slice(), tail].concat();
            let answer = Packet::answer(bytes, &question).unwrap();
            let answer = answer.read();
            let records = answer.answer().unwrap().limit_to::<Txt<&[u8]>>();
            assert_eq!(records.flatten().count(), 0);
        }
        for name in ["", ".", "a..b", &"x".repeat(64), &"abc.".repeat(70)] {
            assert!(Packet::question(name, Rtype::A, true).is_none(), "{name}");
        }
    }

    #[test]
    fn names_the_zones_that_a_name_can_be_in() {
        let of = |name| parents(name).collect::<Vec<_>>();
        assert_eq!(
            of("a.b.example.com"),
            ["a.b.example.com", "b.example.com", "example.com"]
        );
        assert!(of("localhost").is_empty());
    }
}
