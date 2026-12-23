// SPDX-License-Identifier: Apache-2.0
//! One media clock for several speakers on a trusted local network.
//!
//! A speaker asks the sender for its time. Each answer limits the difference
//! between the two clocks from both sides, whatever the network did, and names
//! the time at which one sample is due. See `engine/shared-time.md`. This says
//! when a sample *should* be heard, never when it was.

use std::{
    cell::RefCell,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
};

/// Frames per second of every stream timed here.
pub const SAMPLE_RATE: u32 = 48_000;
/// Most by which the remote clock may run faster or slower than the local one, in
/// parts per billion of local time.
/// The limits of an [`Offset`] hold only while this is true.
pub const MAX_RATE_PPB: u32 = 500_000;
/// Questions about the time and their answers have this one size, so a forged one cannot
/// make the sender send more than was sent to it. For lost music, see [`Wanted`].
pub const MESSAGE_BYTES: usize = 56;

const SECOND: u64 = 1_000_000_000;
/// 73 years. Differences and sums of a few such times fit an `i64`.
const MAX_NS: u64 = i64::MAX as u64 / 4;
/// Ten minutes. Far below the 12 hours after which a timestamp is ambiguous.
const MAX_SPAN_FRAMES: u32 = 600 * SAMPLE_RATE;

const MAGIC: [u8; 4] = *b"CsTm";
const VERSION: u8 = 1;
const QUESTION: u8 = 1;
const ANSWER: u8 = 2;
const WANTED: u8 = 3;
/// Computers whose questions are remembered, and for how long.
const KNOWN: usize = 32;
const KNOWN_NS: u64 = 5 * SECOND;

/// One question and its answer, in nanoseconds. Each side reads its own clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exchange {
    /// Local time just before the question was sent.
    pub asked: u64,
    /// Remote time after the question arrived.
    pub received: u64,
    /// Remote time before the answer was sent.
    pub answered: u64,
    /// Local time after the answer arrived.
    pub heard: u64,
}

/// Remote time minus local time. The true value is at most `error_ns` away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    pub ns: i64,
    pub error_ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No pair of clocks within [`MAX_RATE_PPB`] can produce these times.
    Impossible,
    /// Older than an exchange already taken.
    Order,
}

/// A limit on the offset that held at one local time.
#[derive(Clone, Copy)]
struct Limit {
    at: u64,
    ns: i64,
}

/// How far an offset can move within `ns`, rounded up.
fn drift(ns: u64) -> u64 {
    let drift = u128::from(ns) * u128::from(MAX_RATE_PPB);
    // Never more than `ns` itself.
    drift.div_ceil(u128::from(SECOND)) as u64
}

impl Limit {
    fn above(self, now: u64) -> i64 {
        self.ns
            .saturating_add_unsigned(drift(now.abs_diff(self.at)))
    }

    fn below(self, now: u64) -> i64 {
        self.ns
            .saturating_sub_unsigned(drift(now.abs_diff(self.at)))
    }
}

#[derive(Clone, Copy)]
struct Limits {
    upper: Limit,
    lower: Limit,
    heard: u64,
}

impl Limits {
    fn agree(&self, now: u64) -> bool {
        self.lower.below(now) <= self.upper.above(now)
    }
}

/// Follows the offset between two clocks.
///
/// A question cannot arrive before it was sent, nor an answer. So each exchange
/// gives an upper and a lower limit, with no guess about how the delay divides
/// between both ways. Limits loosen with age, all at the same speed, so the
/// tightest one of each kind stays the tightest and nothing else is kept.
#[derive(Default)]
pub struct Estimator(Option<Limits>);

impl Estimator {
    /// Returns `true` if this contradicts what was known, for example after a
    /// computer slept. The old limits are then forgotten.
    pub fn submit(&mut self, exchange: Exchange) -> Result<bool, Error> {
        let Exchange {
            asked,
            received,
            answered,
            heard,
        } = exchange;
        if asked > heard || received > answered || heard > MAX_NS || answered > MAX_NS {
            return Err(Error::Impossible);
        }
        let new = Limits {
            upper: Limit {
                at: asked,
                ns: received as i64 - asked as i64,
            },
            lower: Limit {
                at: heard,
                ns: answered as i64 - heard as i64,
            },
            heard,
        };
        if !new.agree(heard) {
            return Err(Error::Impossible);
        }
        let Some(old) = self.0 else {
            self.0 = Some(new);
            return Ok(false);
        };
        if heard < old.heard {
            return Err(Error::Order);
        }
        let mut tightest = new;
        if old.upper.above(heard) < new.upper.above(heard) {
            tightest.upper = old.upper;
        }
        if old.lower.below(heard) > new.lower.below(heard) {
            tightest.lower = old.lower;
        }
        let contradicted = !tightest.agree(heard);
        self.0 = Some(if contradicted { new } else { tightest });
        Ok(contradicted)
    }

    /// The offset at local time `now`. Its error grows until the next good
    /// exchange, so an old one needs no expiry. `None` before the first one,
    /// or if `now` lies before the latest.
    pub fn offset(&self, now: u64) -> Option<Offset> {
        let limits = self.0.filter(|limits| now >= limits.heard)?;
        let (lower, upper) = (limits.lower.below(now), limits.upper.above(now));
        let width = upper.abs_diff(lower);
        Some(Offset {
            ns: lower.saturating_add_unsigned(width / 2),
            // One more, because clocks are read in whole nanoseconds.
            error_ns: width.div_ceil(2).saturating_add(1),
        })
    }
}

/// When the samples of one RTP stream are due on the sender's clock. It is fixed
/// for the life of the stream: a new line needs a new SSRC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeline {
    pub ssrc: u32,
    /// RTP timestamp of the first frame.
    pub timestamp: u32,
    /// Sender time at which the first frame is due. Speakers refuse one more than
    /// 73 years after the start of the clock.
    pub starts: u64,
}

impl Timeline {
    /// Sender time at which `frame`, counted from the first, is due.
    pub fn due(&self, frame: u64) -> Option<u64> {
        let ns = u128::from(frame) * u128::from(SECOND) / u128::from(SAMPLE_RATE);
        self.starts.checked_add(u64::try_from(ns).ok()?)
    }

    /// A recent point on the line, a whole number of seconds from its start.
    /// Those are exact, so rounding never adds up however long the stream runs.
    fn anchor(&self, now: u64) -> Anchor {
        let seconds = now.saturating_sub(self.starts) / SECOND;
        Anchor {
            ssrc: self.ssrc,
            timestamp: self
                .timestamp
                .wrapping_add((seconds as u32).wrapping_mul(SAMPLE_RATE)),
            due: self.starts + seconds * SECOND,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    ssrc: u32,
    timestamp: u32,
    due: u64,
}

impl Anchor {
    /// Sender time for a timestamp near this one, across its wrap.
    fn due(&self, timestamp: u32) -> Option<i64> {
        let frames = timestamp.wrapping_sub(self.timestamp) as i32;
        if frames.unsigned_abs() > MAX_SPAN_FRAMES {
            return None;
        }
        let ns = i64::from(frames) * SECOND as i64;
        Some(self.due as i64 + ns.div_euclid(i64::from(SAMPLE_RATE)))
    }
}

struct Answer {
    nonce: u64,
    clock: u64,
    received: u64,
    answered: u64,
    anchor: Option<Anchor>,
}

type Message = [u8; MESSAGE_BYTES];

fn message(kind: u8, nonce: u64) -> Message {
    let mut bytes = [0; MESSAGE_BYTES];
    bytes[..4].copy_from_slice(&MAGIC);
    bytes[4] = VERSION;
    bytes[5] = kind;
    bytes[8..16].copy_from_slice(&nonce.to_be_bytes());
    bytes
}

fn long(bytes: &Message, at: usize) -> u64 {
    u64::from_be_bytes(std::array::from_fn(|index| bytes[at + index]))
}

fn word(bytes: &Message, at: usize) -> u32 {
    u32::from_be_bytes(std::array::from_fn(|index| bytes[at + index]))
}

/// The nonce of a question. Every unused byte must be zero.
fn read_question(bytes: &[u8]) -> Option<u64> {
    let bytes: &Message = bytes.try_into().ok()?;
    let nonce = long(bytes, 8);
    (*bytes == message(QUESTION, nonce)).then_some(nonce)
}

/// Packets of music that a speaker did not get. It has the size of a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub ssrc: u32,
    /// Sequence number that belongs to the lowest bit of `missing`.
    pub first: u16,
    /// One bit for each packet from there on.
    pub missing: u64,
}

impl Wanted {
    pub fn write(&self) -> [u8; MESSAGE_BYTES] {
        let mut bytes = message(WANTED, self.missing);
        bytes[16..20].copy_from_slice(&self.ssrc.to_be_bytes());
        bytes[20..22].copy_from_slice(&self.first.to_be_bytes());
        bytes
    }

    fn read(bytes: &[u8]) -> Option<Self> {
        let bytes: &Message = bytes.try_into().ok()?;
        let wanted = Self {
            ssrc: word(bytes, 16),
            first: u16::from_be_bytes([bytes[20], bytes[21]]),
            missing: long(bytes, 8),
        };
        (wanted.write() == *bytes).then_some(wanted)
    }
}

impl Answer {
    fn write(&self) -> Message {
        let mut bytes = message(ANSWER, self.nonce);
        bytes[16..24].copy_from_slice(&self.clock.to_be_bytes());
        bytes[24..32].copy_from_slice(&self.received.to_be_bytes());
        bytes[32..40].copy_from_slice(&self.answered.to_be_bytes());
        if let Some(anchor) = self.anchor {
            bytes[6] = 1;
            bytes[40..44].copy_from_slice(&anchor.ssrc.to_be_bytes());
            bytes[44..48].copy_from_slice(&anchor.timestamp.to_be_bytes());
            bytes[48..56].copy_from_slice(&anchor.due.to_be_bytes());
        }
        bytes
    }

    fn read(bytes: &[u8]) -> Option<Self> {
        let bytes: &Message = bytes.try_into().ok()?;
        let anchor = Anchor {
            ssrc: word(bytes, 40),
            timestamp: word(bytes, 44),
            due: long(bytes, 48),
        };
        let answer = Self {
            nonce: long(bytes, 8),
            clock: long(bytes, 16),
            received: long(bytes, 24),
            answered: long(bytes, 32),
            anchor: (bytes[6] == 1).then_some(anchor),
        };
        // One spelling for each answer, so unused bytes and flags must be zero.
        (answer.write() == *bytes && anchor.due <= MAX_NS).then_some(answer)
    }
}

fn random() -> io::Result<u64> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("local entropy unavailable"))?;
    Ok(u64::from_ne_bytes(bytes))
}

/// Only a named address of this computer or its local network.
fn local(address: SocketAddr) -> io::Result<SocketAddr> {
    let allowed = match address.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    };
    if !allowed {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "shared time needs a private address",
        ));
    }
    Ok(address)
}

/// One datagram, if there is one. A longer one than any message is never taken
/// for a message, because one more byte is read.
fn receive(socket: &UdpSocket) -> io::Result<Option<([u8; MESSAGE_BYTES + 1], usize, SocketAddr)>> {
    let mut bytes = [0; MESSAGE_BYTES + 1];
    match socket.recv_from(&mut bytes) {
        Ok((length, from)) => Ok(Some((bytes, length, from))),
        // Nothing listens at the other end yet, or something on the way refused an
        // earlier message. That can pass, and was no datagram.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::HostUnreachable
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answered {
    /// No question is waiting.
    Nothing,
    /// Something else arrived, or the answer could not be sent. A speaker that
    /// gets none asks again.
    Dropped,
    Sent,
    /// A computer that lately asked for the time misses these packets.
    Wanted(Wanted, SocketAddr),
}

/// The sender's side. About those who ask, it keeps only their addresses, for a moment.
pub struct Responder {
    socket: UdpSocket,
    clock: u64,
    /// Who asked for the time, and when that was.
    known: RefCell<[Option<(IpAddr, u64)>; KNOWN]>,
}

impl Responder {
    pub fn bind(address: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(local(address)?)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            clock: random()?,
            known: RefCell::new([None; KNOWN]),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// For waiting until it is readable.
    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    /// Takes at most one datagram and never waits. `now` reads the clock of the
    /// timeline. Time that a question spent waiting here only widens the limits
    /// of the one who asked.
    pub fn answer(
        &self,
        timeline: Option<&Timeline>,
        mut now: impl FnMut() -> io::Result<u64>,
    ) -> io::Result<Answered> {
        let Some((bytes, length, from)) = receive(&self.socket)? else {
            return Ok(Answered::Nothing);
        };
        let received = now()?;
        let Some(nonce) = read_question(&bytes[..length]) else {
            let wanted = Wanted::read(&bytes[..length]);
            let wanted = wanted.filter(|_| self.knows(from.ip(), received));
            return Ok(wanted.map_or(Answered::Dropped, |wanted| Answered::Wanted(wanted, from)));
        };
        let anchor = timeline.map(|timeline| timeline.anchor(received));
        let answer = Answer {
            nonce,
            clock: self.clock,
            received,
            answered: now()?,
            anchor,
        };
        // The address of a question can be forged: never answer beyond the local
        // network, and failing to reach it says nothing about this socket.
        if local(from).is_err() {
            return Ok(Answered::Dropped);
        }
        Ok(match self.socket.send_to(&answer.write(), from) {
            Ok(MESSAGE_BYTES) => {
                self.remember(from.ip(), received);
                Answered::Sent
            }
            _ => Answered::Dropped,
        })
    }
}

impl Responder {
    /// Sends a packet of music again, to this speaker alone. It may be lost too.
    pub fn repeat(&self, packet: &[u8], to: SocketAddr) {
        let _ = self.socket.send_to(packet, to);
    }

    fn knows(&self, ip: IpAddr, now: u64) -> bool {
        let known = self.known.borrow();
        let mut known = known.iter().flatten();
        known.any(|(known, at)| *known == ip && now.saturating_sub(*at) < KNOWN_NS)
    }

    /// Replaces the one that asked longest ago, if there is no other place.
    fn remember(&self, ip: IpAddr, now: u64) {
        let mut known = self.known.borrow_mut();
        let own = known
            .iter()
            .position(|known| known.is_some_and(|(known, _)| known == ip));
        let oldest = || {
            let ages = known.iter().enumerate();
            ages.min_by_key(|(_, known)| known.map_or(0, |(_, at)| at + 1))
                .map_or(0, |(index, _)| index)
        };
        let place = own.unwrap_or_else(oldest);
        known[place] = Some((ip, now));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// No datagram is waiting.
    Nothing,
    /// Not the answer to the latest question, or one that cannot be true.
    Dropped,
    Answer {
        /// The clocks no longer fit what was known. Whatever was scheduled by
        /// the old offset must be scheduled again.
        restarted: bool,
    },
}

/// When a sample is due here. The true time is at most `error_ns` away. That
/// grows by 0.5 ms for each second between now and then, so ask again nearer it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    /// Local time. Negative if it was due before this clock began.
    pub ns: i64,
    pub error_ns: u64,
}

struct Question {
    nonce: u64,
    asked: u64,
}

/// The speaker's side: follows the clock and the stream of one sender.
pub struct Follower {
    socket: UdpSocket,
    question: Option<Question>,
    /// Chosen by the sender when it starts. Another one is another clock.
    clock: Option<u64>,
    estimator: Estimator,
    anchor: Option<Anchor>,
}

impl Follower {
    pub fn connect(sender: SocketAddr) -> io::Result<Self> {
        Ok(Self {
            socket: Self::open(sender)?,
            question: None,
            clock: None,
            estimator: Estimator::default(),
            anchor: None,
        })
    }

    /// Goes on with another socket from [`Self::open`] for the same sender, for
    /// example after this computer got a new address. Keeps what is known about the
    /// clock of the sender.
    pub fn replace_socket(&mut self, socket: UdpSocket) {
        self.socket = socket;
        self.question = None;
    }

    /// A socket that talks to this sender only.
    pub fn open(sender: SocketAddr) -> io::Result<UdpSocket> {
        let sender = local(sender)?;
        let any: IpAddr = if sender.is_ipv4() {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv6Addr::UNSPECIFIED.into()
        };
        let socket = UdpSocket::bind((any, 0))?;
        // The kernel then drops whatever comes from another address or port.
        socket.connect(sender)?;
        socket.set_nonblocking(true)?;
        Ok(socket)
    }

    /// For waiting until it is readable.
    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    /// Sends one question. An earlier one without an answer is given up. The
    /// caller chooses how often; the error grows by at most 0.5 ms a second.
    /// Leave more time between two questions than an answer takes, or none is ever
    /// the answer to the latest one. After an error, nothing was asked. That can
    /// pass, so try again later.
    pub fn ask(&mut self, mut now: impl FnMut() -> io::Result<u64>) -> io::Result<()> {
        let nonce = random()?;
        let bytes = message(QUESTION, nonce);
        self.question = None;
        let mut asked = now()?;
        let mut sent = self.socket.send(&bytes);
        if matches!(&sent, Err(error) if error.kind() == io::ErrorKind::ConnectionRefused) {
            // That was the news about an earlier question. This one was not sent.
            asked = now()?;
            sent = self.socket.send(&bytes);
        }
        if sent? != MESSAGE_BYTES {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.question = Some(Question { nonce, asked });
        Ok(())
    }

    /// Takes at most one datagram and never waits. An error of the network can
    /// pass. Limit how many are taken at once: anyone could send more.
    pub fn hear(&mut self, now: impl FnOnce() -> io::Result<u64>) -> io::Result<Heard> {
        let Some((bytes, length, _)) = receive(&self.socket)? else {
            return Ok(Heard::Nothing);
        };
        let heard = now()?;
        let Some(answer) = Answer::read(&bytes[..length]) else {
            return Ok(Heard::Dropped);
        };
        let Some(question) = self
            .question
            .take_if(|question| question.nonce == answer.nonce)
        else {
            return Ok(Heard::Dropped);
        };
        let exchange = Exchange {
            asked: question.asked,
            received: answer.received,
            answered: answer.answered,
            heard,
        };
        let another = self.clock.is_some_and(|clock| clock != answer.clock);
        let restarted = if another {
            let mut estimator = Estimator::default();
            if estimator.submit(exchange).is_err() {
                return Ok(Heard::Dropped);
            }
            self.estimator = estimator;
            true
        } else {
            match self.estimator.submit(exchange) {
                Ok(restarted) => restarted,
                Err(_) => return Ok(Heard::Dropped),
            }
        };
        self.clock = Some(answer.clock);
        self.anchor = answer.anchor;
        Ok(Heard::Answer { restarted })
    }

    pub fn offset(&self, now: u64) -> Option<Offset> {
        self.estimator.offset(now)
    }

    /// The stream that the sender named last.
    pub fn ssrc(&self) -> Option<u32> {
        self.anchor.map(|anchor| anchor.ssrc)
    }

    /// When the frame with this RTP timestamp is due on the local clock, as seen
    /// at local time `now`. `None` for another stream, before the first answer,
    /// or for a frame more than ten minutes from the point that this named.
    pub fn due(&self, ssrc: u32, timestamp: u32, now: u64) -> Option<Due> {
        let anchor = self.anchor.filter(|anchor| anchor.ssrc == ssrc)?;
        let offset = self.offset(now)?;
        let ns = anchor.due(timestamp)?.checked_sub(offset.ns)?;
        // The clocks also drift between `now` and then. The true time can lie
        // further away than `ns`, and they drift for that much longer.
        let away = ns.abs_diff(i64::try_from(now).ok()?);
        let error = u128::from(offset.error_ns) + u128::from(drift(away));
        let error =
            (error * u128::from(SECOND)).div_ceil(u128::from(SECOND - u64::from(MAX_RATE_PPB)));
        Some(Due {
            ns,
            // One more for the part of a nanosecond that was rounded away.
            error_ns: u64::try_from(error).ok()?.saturating_add(1),
        })
    }
}

/// Nanoseconds since this was made, by a clock that time services do not adjust.
/// The ordinary monotonic clock follows them and can leave [`MAX_RATE_PPB`]. It
/// does not count time during which the computer sleeps.
#[cfg(target_os = "linux")]
pub struct RawClock(std::time::Duration);

#[cfg(target_os = "linux")]
impl RawClock {
    pub fn new() -> io::Result<Self> {
        Self::read().map(Self)
    }

    fn read() -> io::Result<std::time::Duration> {
        use nix::time::{clock_gettime, ClockId};
        Ok(clock_gettime(ClockId::CLOCK_MONOTONIC_RAW)?.into())
    }

    pub fn now(&self) -> io::Result<u64> {
        let passed = Self::read()?.checked_sub(self.0);
        passed
            .and_then(|passed| u64::try_from(passed.as_nanos()).ok())
            .ok_or_else(|| io::Error::other("monotonic clock went back"))
    }
}
