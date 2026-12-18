//! Narrow, fail-closed SDP import/export for IPv4 AES67 stereo PCM routes.
//! This is signalling only: it neither joins groups nor establishes PTP lock.
use crate::{
    broadcast_clock::{self, BroadcastClock, Domain, Epoch, Profile, RtpReference},
    rtp::{Aes67Pcm, Encoding, Packetizer, PcmFormat, RtpStart},
};
use std::{
    fmt::Write,
    net::{Ipv4Addr, SocketAddrV4},
};

pub const MAX_BYTES: usize = 8192;
pub const MAX_LINES: usize = 64;
pub const MAX_LINE: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Bound,
    Syntax,
    Duplicate,
    Missing,
    Unsupported,
    ClockMismatch,
    Clock(broadcast_clock::Error),
}
impl From<broadcast_clock::Error> for Error {
    fn from(value: broadcast_clock::Error) -> Self {
        Self::Clock(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    pub address: Ipv4Addr,
    pub session: u64,
    pub revision: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reference {
    number: u8,
    gm: [u8; 8],
    offset: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Connection {
    group: Ipv4Addr,
    ttl: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Description {
    origin: Origin,
    destination: SocketAddrV4,
    ttl: u8,
    pcm: Aes67Pcm,
    reference: Reference,
}

fn decimal<T: std::str::FromStr>(s: &str) -> Result<T, Error> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Syntax);
    }
    s.parse().map_err(|_| Error::Syntax)
}
fn tokens<const N: usize>(s: &str) -> Result<[&str; N], Error> {
    let mut iter = s.split_ascii_whitespace();
    let mut result = [""; N];
    for item in &mut result {
        *item = iter.next().ok_or(Error::Syntax)?;
    }
    if iter.next().is_some() {
        return Err(Error::Unsupported);
    }
    Ok(result)
}
fn single<T>(slot: &mut Option<T>, value: T) -> Result<(), Error> {
    if slot.is_some() {
        return Err(Error::Duplicate);
    }
    *slot = Some(value);
    Ok(())
}
fn required<T>(slot: Option<T>) -> Result<T, Error> {
    slot.ok_or(Error::Missing)
}
fn scoped(group: Ipv4Addr) -> bool {
    group.octets()[0] == 239
}
fn host(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && ip.octets()[0] < 224
        && ip.octets()[0] != 0
}
fn parse_origin(s: &str) -> Result<Origin, Error> {
    let [user, session, revision, net, family, address] = tokens(s)?;
    if user != "-" || net != "IN" || family != "IP4" {
        return Err(Error::Unsupported);
    }
    let address = address.parse().map_err(|_| Error::Syntax)?;
    if !host(address) {
        return Err(Error::Unsupported);
    }
    Ok(Origin {
        address,
        session: decimal(session)?,
        revision: decimal(revision)?,
    })
}
fn parse_connection(s: &str) -> Result<Connection, Error> {
    let [net, family, destination] = tokens(s)?;
    if net != "IN" || family != "IP4" {
        return Err(Error::Unsupported);
    }
    let (group, ttl) = destination.split_once('/').ok_or(Error::Unsupported)?;
    let group = group.parse().map_err(|_| Error::Syntax)?;
    let ttl = decimal(ttl)?;
    if !scoped(group) || ttl != 1 {
        return Err(Error::Unsupported);
    }
    Ok(Connection { group, ttl })
}
fn parse_media(s: &str) -> Result<(u16, u8), Error> {
    let [media, port, transport, payload] = tokens(s)?;
    let port: u16 = decimal(port)?;
    let payload: u8 = decimal(payload)?;
    if media != "audio" || transport != "RTP/AVP" || port == 0 || !matches!(payload, 96..=127) {
        return Err(Error::Unsupported);
    }
    Ok((port, payload))
}
fn parse_mapping(s: &str) -> Result<(u8, Aes67Pcm), Error> {
    let [payload, mapping] = tokens(s)?;
    let payload = decimal(payload)?;
    let mut parts = mapping.split('/');
    let encoding = match parts.next() {
        Some("L16") => Encoding::L16,
        Some("L24") => Encoding::L24,
        _ => return Err(Error::Unsupported),
    };
    let rate = decimal(parts.next().ok_or(Error::Syntax)?)?;
    let channels = decimal(parts.next().ok_or(Error::Syntax)?)?;
    if parts.next().is_some() {
        return Err(Error::Syntax);
    }
    let pcm =
        Aes67Pcm::new(encoding, payload, rate, channels, 48).map_err(|_| Error::Unsupported)?;
    Ok((payload, pcm))
}
fn parse_clock(s: &str) -> Result<(u8, [u8; 8]), Error> {
    let value = s
        .strip_prefix("ptp=IEEE1588-2008:")
        .ok_or(Error::Unsupported)?;
    let (gm, number) = value.split_once(':').ok_or(Error::Unsupported)?;
    let number = decimal(number)?;
    let mut bytes = gm.split('-');
    let mut out = [0; 8];
    for byte in &mut out {
        let pair = bytes.next().ok_or(Error::Syntax)?;
        if pair.len() != 2 || !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Syntax);
        }
        *byte = u8::from_str_radix(pair, 16).map_err(|_| Error::Syntax)?;
    }
    if bytes.next().is_some() {
        return Err(Error::Syntax);
    }
    if number > 127 || !valid_gm(out) {
        return Err(Error::Unsupported);
    }
    Ok((number, out))
}
fn valid_gm(gm: [u8; 8]) -> bool {
    gm != [0; 8] && gm != [255; 8]
}

fn one_ms(s: &str) -> bool {
    match s.split_once('.') {
        None => s == "1",
        Some(("1", frac)) => !frac.is_empty() && frac.bytes().all(|b| b == b'0'),
        _ => false,
    }
}

#[derive(Default)]
struct Scope {
    connection: Option<Connection>,
    clock: Option<(u8, [u8; 8])>,
    offset: Option<u32>,
    direction: Option<()>,
}
// Narrow parser rejects conflicting cross-level attributes rather than
// silently acting on a different mapping; identical redundant values also
// fail. No source-specific filtering, alternate payloads or implicit clocks.
fn choose<T>(session: Option<T>, media: Option<T>) -> Result<Option<T>, Error> {
    match (session, media) {
        (Some(_), Some(_)) => Err(Error::Duplicate),
        (a, b) => Ok(a.or(b)),
    }
}
impl Description {
    pub fn parse(sdp: &[u8]) -> Result<Self, Error> {
        if sdp.len() > MAX_BYTES {
            return Err(Error::Bound);
        }
        let text = std::str::from_utf8(sdp).map_err(|_| Error::Syntax)?;
        let text = text.strip_suffix('\n').ok_or(Error::Syntax)?;
        let mut lines = text.split('\n');
        // RFC 8866 mandatory initial sequence.
        let clean = |line: &str| -> Result<(), Error> {
            if line.len() > MAX_LINE {
                return Err(Error::Bound);
            }
            if line.is_empty() || line.chars().any(char::is_control) {
                return Err(Error::Syntax);
            }
            Ok(())
        };
        let mut prefix = [""; 3];
        for line in &mut prefix {
            *line = lines.next().ok_or(Error::Missing)?;
            *line = line.strip_suffix('\r').unwrap_or(line);
            clean(line)?;
        }
        if prefix[0] != "v=0" {
            return Err(Error::Unsupported);
        }
        let origin = parse_origin(prefix[1].strip_prefix("o=").ok_or(Error::Syntax)?)?;
        if prefix[2]
            .strip_prefix("s=")
            .ok_or(Error::Syntax)?
            .is_empty()
        {
            return Err(Error::Syntax);
        }
        let mut session = Scope::default();
        let mut media = Scope::default();
        let mut m = None;
        let mut mapping = None;
        let mut ptime = None;
        let mut maxptime = None;
        let mut timing = None;
        let mut media_attributes = false;
        for (i, line) in lines.enumerate() {
            if i + 3 >= MAX_LINES {
                return Err(Error::Bound);
            }
            let line = line.strip_suffix('\r').unwrap_or(line);
            clean(line)?;
            if let Some(value) = line.strip_prefix("m=") {
                required(timing)?;
                single(&mut m, parse_media(value)?)?;
                continue;
            }
            let in_media = m.is_some();
            let scope = if in_media { &mut media } else { &mut session };
            if let Some(value) = line.strip_prefix("c=") {
                if (!in_media && timing.is_some()) || media_attributes {
                    return Err(Error::Syntax);
                }
                single(&mut scope.connection, parse_connection(value)?)?;
            } else if line == "t=0 0" && !in_media {
                single(&mut timing, ())?;
                continue;
            } else if !line.starts_with("a=") {
                return Err(Error::Unsupported);
            } else {
                required(timing)?;
                media_attributes |= in_media;
                Self::attribute(
                    line,
                    in_media,
                    scope,
                    &mut mapping,
                    &mut ptime,
                    &mut maxptime,
                )?;
            }
        }
        let (port, payload) = required(m)?;
        let (rtpmap, pcm) = required(mapping)?;
        if rtpmap != payload {
            return Err(Error::Unsupported);
        }
        required(ptime)?;
        let _ = choose(session.direction, media.direction)?;
        let connection = required(choose(session.connection, media.connection)?)?;
        let (number, gm) = required(choose(session.clock, media.clock)?)?;
        let offset = required(choose(session.offset, media.offset)?)?;
        Ok(Self {
            origin,
            destination: SocketAddrV4::new(connection.group, port),
            ttl: connection.ttl,
            pcm,
            reference: Reference { number, gm, offset },
        })
    }

    fn attribute(
        line: &str,
        in_media: bool,
        scope: &mut Scope,
        mapping: &mut Option<(u8, Aes67Pcm)>,
        ptime: &mut Option<()>,
        maxptime: &mut Option<()>,
    ) -> Result<(), Error> {
        if let Some(value) = line.strip_prefix("a=ts-refclk:") {
            single(&mut scope.clock, parse_clock(value)?)?;
        } else if let Some(value) = line.strip_prefix("a=mediaclk:direct=") {
            single(&mut scope.offset, decimal(value)?)?;
        } else if line == "a=sendonly" || line == "a=sendrecv" {
            single(&mut scope.direction, ())?;
        } else if let Some(value) = line.strip_prefix("a=rtpmap:").filter(|_| in_media) {
            single(mapping, parse_mapping(value)?)?;
        } else if in_media && line.strip_prefix("a=ptime:").is_some_and(one_ms) {
            single(ptime, ())?;
        } else if in_media && line.strip_prefix("a=maxptime:").is_some_and(one_ms) {
            single(maxptime, ())?;
        } else {
            return Err(Error::Unsupported);
        }
        Ok(())
    }
    pub fn origin(self) -> Origin {
        self.origin
    }
    pub fn destination(self) -> SocketAddrV4 {
        self.destination
    }
    pub fn ttl(self) -> u8 {
        self.ttl
    }
    pub fn pcm(self) -> Aes67Pcm {
        self.pcm
    }
    pub fn offset(self) -> u32 {
        self.reference.offset
    }
    pub fn check_domain(self, domain: Domain) -> Result<(), Error> {
        if domain.profile != Profile::Aes67Ptp
            || domain.number != self.reference.number
            || domain.grandmaster != self.reference.gm
        {
            return Err(Error::ClockMismatch);
        }
        Ok(())
    }
    /// Construct an epoch-scoped phase reference from the qualified TAI clock
    /// anchor, not from packet arrival time. Never infer a reference from SDP.
    pub fn rtp_reference(
        self,
        clock: &mut BroadcastClock,
        epoch: Epoch,
        now_ns: u64,
        frame: u64,
    ) -> Result<RtpReference, Error> {
        let (rate, anchor) = clock.qualified_anchor(epoch, now_ns, Some(frame))?;
        self.check_domain(anchor.domain)?;
        if rate != 48_000 {
            return Err(Error::ClockMismatch);
        }
        // Nearest sample grid point, consistent with the clock's conversion
        // convention. Compute phase once at the immutable qualification anchor
        // to preserve integer sample progression through ns rounding and wrap.
        let ticks =
            (u128::from(anchor.network_ns) * u128::from(rate) + 500_000_000) / 1_000_000_000;
        let timestamp = (ticks as u32)
            .wrapping_add(self.offset())
            .wrapping_add(frame.wrapping_sub(anchor.frame) as u32);
        Ok(RtpReference {
            epoch,
            frame,
            timestamp,
        })
    }
}

/// Fixed typed publication bound to the same live epoch and PCM configuration
/// used to derive its RTP start. Caller must withdraw on qualification loss;
/// SDP generation is not activation and does not manage sockets.
#[derive(Debug, Clone, Copy)]
pub struct Transmit {
    description: Description,
    epoch: Epoch,
    domain: Domain,
}
impl Transmit {
    pub fn new(
        origin: Origin,
        destination: SocketAddrV4,
        pcm: Aes67Pcm,
        offset: u32,
        clock: &mut BroadcastClock,
        epoch: Epoch,
        now_ns: u64,
    ) -> Result<Self, Error> {
        if !host(origin.address) || !scoped(*destination.ip()) || destination.port() == 0 {
            return Err(Error::Unsupported);
        }
        let (rate, anchor) = clock.qualified_anchor(epoch, now_ns, None)?;
        let domain = anchor.domain;
        if rate != 48_000
            || domain.profile != Profile::Aes67Ptp
            || domain.number > 127
            || !valid_gm(domain.grandmaster)
        {
            return Err(Error::ClockMismatch);
        }
        Ok(Self {
            description: Description {
                origin,
                destination,
                ttl: 1,
                pcm,
                reference: Reference {
                    number: domain.number,
                    gm: domain.grandmaster,
                    offset,
                },
            },
            epoch,
            domain,
        })
    }
    pub fn description(&self) -> Description {
        self.description
    }

    pub(crate) fn epoch(&self) -> Epoch {
        self.epoch
    }
    fn check(&self, clock: &mut BroadcastClock, now_ns: u64) -> Result<(), Error> {
        let (rate, anchor) = clock.qualified_anchor(self.epoch, now_ns, None)?;
        if rate != 48_000 || anchor.domain != self.domain {
            return Err(Error::ClockMismatch);
        }
        Ok(())
    }
    pub fn sdp(&self, clock: &mut BroadcastClock, now_ns: u64) -> Result<String, Error> {
        self.check(clock, now_ns)?;
        let desc = self.description;
        let pcm = PcmFormat::from(desc.pcm);
        let pt = pcm.payload_type();
        let encoding = match pcm.encoding() {
            Encoding::L16 => "L16",
            Encoding::L24 => "L24",
        };
        let mut out = String::with_capacity(512);
        write!(&mut out, "v=0\r\no=- {} {} IN IP4 {}\r\ns=AES67 PCM\r\nt=0 0\r\nm=audio {} RTP/AVP {pt}\r\nc=IN IP4 {}/{}\r\na=sendonly\r\na=rtpmap:{pt} {encoding}/48000/2\r\na=ptime:1\r\na=maxptime:1\r\na=ts-refclk:ptp=IEEE1588-2008:",desc.origin.session,desc.origin.revision,desc.origin.address,desc.destination.port(),desc.destination.ip(),desc.ttl).expect("String formatting");
        for (i, byte) in desc.reference.gm.into_iter().enumerate() {
            if i != 0 {
                out.push('-');
            }
            write!(&mut out, "{byte:02X}").expect("String formatting");
        }
        write!(
            &mut out,
            ":{}\r\na=mediaclk:direct={}\r\n",
            desc.reference.number,
            desc.offset()
        )
        .expect("String formatting");
        Ok(out)
    }
    pub fn rtp_start(
        &self,
        clock: &mut BroadcastClock,
        now_ns: u64,
        frame: u64,
        ssrc: u32,
        sequence: u16,
    ) -> Result<RtpStart, Error> {
        self.check(clock, now_ns)?;
        let reference = self
            .description
            .rtp_reference(clock, self.epoch, now_ns, frame)?;
        Ok(RtpStart {
            ssrc,
            sequence,
            timestamp: reference.timestamp,
        })
    }

    /// Construct the actual encoder with the advertised PCM and phase. The
    /// caller still owns scheduling, clock-loss teardown and socket binding.
    pub fn packetizer(
        &self,
        clock: &mut BroadcastClock,
        now_ns: u64,
        frame: u64,
        ssrc: u32,
        sequence: u16,
    ) -> Result<Packetizer, Error> {
        let start = self.rtp_start(clock, now_ns, frame, ssrc, sequence)?;
        Ok(Packetizer::new(self.description.pcm, frame, start))
    }
}
