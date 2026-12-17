//! Bounded RTP data transport (RFC 3550) for fixed-duration L16 PCM (RFC 3551).
//! Session parameters are supplied out of band. There is no RTCP, SDP, clock
//! recovery, authentication or physical presentation evidence in this module.

use crate::Programme;
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    ops::Range,
};

const HEADER: usize = 12;
/// RTP header, options and payload, excluding UDP/IP headers. Leaves room for
/// 48 bytes of UDP/base IPv6 headers under the IPv6 minimum MTU of 1280 bytes.
pub const MAX_DATAGRAM: usize = 1232;
/// Maximum number of packet positions retained per source.
pub const MAX_WINDOW: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Format,
    Block,
    Datagram,
    Payload,
    ForeignSource,
    Duplicate,
    OutsideWindow,
    Timestamp,
}

/// A mono or stereo L16 session with fixed packet duration and no DTX.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct L16 {
    payload_type: u8,
    rate: u32,
    channels: usize,
    frames: usize,
}

impl L16 {
    pub fn new(payload_type: u8, rate: u32, channels: usize, frames: usize) -> Result<Self, Error> {
        let mapping = matches!(payload_type, 96..=127)
            || (rate == 44_100 && matches!((payload_type, channels), (10, 2) | (11, 1)));
        if !mapping
            || rate == 0
            || !matches!(channels, 1 | 2)
            || frames == 0
            || frames > (MAX_DATAGRAM - HEADER) / (2 * channels)
        {
            return Err(Error::Format);
        }
        Ok(Self {
            payload_type,
            rate,
            channels,
            frames,
        })
    }

    pub fn frames_per_packet(self) -> usize {
        self.frames
    }
    pub fn samples_per_packet(self) -> usize {
        self.frames * self.channels
    }

    /// Check the local programme format. This does not align clocks or resample.
    pub fn check_programme(self, programme: &Programme) -> Result<(), Error> {
        if programme.sample_rate().get() != self.rate
            || programme.config.channels.get() != self.channels
        {
            return Err(Error::Format);
        }
        Ok(())
    }
}

/// Parsed fixed header and borrowed payload. CSRCs, extensions and padding are
/// validated for bounds and skipped; their contents are not interpreted.
#[derive(Debug)]
pub struct Packet<'a> {
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub payload: &'a [u8],
}

impl<'a> Packet<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        if !(HEADER..=MAX_DATAGRAM).contains(&bytes.len()) || bytes[0] >> 6 != 2 {
            return Err(Error::Datagram);
        }
        let mut start = HEADER + usize::from(bytes[0] & 0x0f) * 4;
        if bytes[0] & 0x10 != 0 {
            let extension = bytes.get(start..start + 4).ok_or(Error::Datagram)?;
            let words = u16::from_be_bytes([extension[2], extension[3]]);
            start += 4 + usize::from(words) * 4;
        }
        let mut end = bytes.len();
        if bytes[0] & 0x20 != 0 {
            let padding = usize::from(bytes[end - 1]);
            if padding == 0 {
                return Err(Error::Datagram);
            }
            end = end.checked_sub(padding).ok_or(Error::Datagram)?;
        }
        let payload = bytes.get(start..end).ok_or(Error::Datagram)?;
        Ok(Self {
            payload_type: bytes[1] & 0x7f,
            sequence: u16::from_be_bytes([bytes[2], bytes[3]]),
            timestamp: word(&bytes[4..8]),
            ssrc: word(&bytes[8..12]),
            payload,
        })
    }
}

fn word(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Caller-supplied RFC 3550 independently random initial fields for a new RTP
/// session. Keep these through programme seeks; do not derive from wall time.
#[derive(Clone, Copy, Debug)]
pub struct RtpStart {
    pub ssrc: u32,
    pub sequence: u16,
    pub timestamp: u32,
}

/// An output tap. Supply consecutive render ranges and their interleaved PCM.
/// Keeps at most one partial packet across render boundaries.
pub struct Packetizer {
    format: L16,
    next_frame: u64,
    sequence: u16,
    timestamp: u32,
    filled: usize,
    bytes: [u8; MAX_DATAGRAM],
}

impl Packetizer {
    pub fn new(format: L16, start_frame: u64, start: RtpStart) -> Self {
        let mut bytes = [0; MAX_DATAGRAM];
        bytes[0] = 0x80;
        bytes[1] = format.payload_type;
        bytes[8..12].copy_from_slice(&start.ssrc.to_be_bytes());
        Self {
            format,
            next_frame: start_frame,
            sequence: start.sequence,
            timestamp: start.timestamp,
            filled: 0,
            bytes,
        }
    }

    pub fn for_programme(
        format: L16,
        programme: &Programme,
        start: RtpStart,
    ) -> Result<Self, Error> {
        format.check_programme(programme)?;
        Ok(Self::new(format, programme.head(), start))
    }

    /// Encode each full packet once. The callback borrows the packet until it
    /// returns; use bounded, non-blocking delivery outside the real-time renderer.
    /// A dropped datagram still consumes its sequence and timestamp. Work is
    /// proportional to the input block; invalid blocks make no state change.
    pub fn push(
        &mut self,
        frames: Range<u64>,
        pcm: &[f32],
        mut emit: impl FnMut(&[u8]),
    ) -> Result<(), Error> {
        let channels = self.format.channels;
        if frames.start != self.next_frame
            || pcm.is_empty()
            || !pcm.len().is_multiple_of(channels)
            || frames.end.checked_sub(frames.start) != Some((pcm.len() / channels) as u64)
        {
            return Err(Error::Block);
        }
        let len = self.format.samples_per_packet() * 2;
        let mut remaining = pcm;
        while !remaining.is_empty() {
            let count = remaining.len().min((len - self.filled) / 2);
            let left = HEADER + self.filled;
            let (pairs, _) = self.bytes[left..left + count * 2].as_chunks_mut::<2>();
            for (dst, sample) in pairs.iter_mut().zip(&remaining[..count]) {
                // Rust's float-to-int cast saturates, and maps NaN to zero.
                *dst = ((*sample * 32768.0).round() as i16).to_be_bytes();
            }
            remaining = &remaining[count..];
            self.filled += count * 2;
            if self.filled == len {
                self.bytes[2..4].copy_from_slice(&self.sequence.to_be_bytes());
                self.bytes[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
                self.sequence = self.sequence.wrapping_add(1);
                self.timestamp = self.timestamp.wrapping_add(self.format.frames as u32);
                self.filled = 0;
                emit(&self.bytes[..HEADER + len]);
            }
        }
        self.next_frame = frames.end;
        Ok(())
    }
}

struct Slot {
    present: bool,
    bytes: [u8; MAX_DATAGRAM - HEADER],
}

#[derive(Clone, Copy)]
struct Cursor {
    ssrc: u32,
    sequence: u16,
    timestamp: u32,
    slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playout {
    Audio,
    Silence,
}

/// Single-source jitter buffer. Insert datagrams before the local deadline;
/// pull exactly one packet interval on every deadline (including stalls). A
/// pull never waits. The caller chooses initial delay and supplies the clock.
pub struct Receiver {
    format: L16,
    expected_ssrc: Option<u32>,
    cursor: Option<Cursor>,
    slots: Box<[Slot]>,
}

impl Receiver {
    pub fn new(format: L16, window: usize, expected_ssrc: Option<u32>) -> Result<Self, Error> {
        if !(1..=MAX_WINDOW).contains(&window) {
            return Err(Error::Format);
        }
        let slots = (0..window)
            .map(|_| Slot {
                present: false,
                bytes: [0; MAX_DATAGRAM - HEADER],
            })
            .collect();
        Ok(Self {
            format,
            expected_ssrc,
            cursor: None,
            slots,
        })
    }

    /// Discard old packets and map the next valid packet to a fresh arrival
    /// anchor. Call only on an explicit rejoin/timeout policy, never on a lone
    /// out-of-window packet. The local render clock is not reset.
    pub fn rejoin(&mut self) {
        self.cursor = None;
        for slot in &mut self.slots {
            slot.present = false;
        }
    }

    pub fn insert(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let packet = Packet::parse(bytes)?;
        if packet.payload_type != self.format.payload_type
            || packet.payload.len() != self.format.samples_per_packet() * 2
        {
            return Err(Error::Payload);
        }
        if self.expected_ssrc.is_some_and(|ssrc| ssrc != packet.ssrc) {
            return Err(Error::ForeignSource);
        }
        let cursor = self.cursor.get_or_insert(Cursor {
            ssrc: packet.ssrc,
            sequence: packet.sequence,
            timestamp: packet.timestamp,
            slot: 0,
        });
        if cursor.ssrc != packet.ssrc {
            return Err(Error::ForeignSource);
        }
        let offset = usize::from(packet.sequence.wrapping_sub(cursor.sequence));
        if offset >= self.slots.len() {
            return Err(Error::OutsideWindow);
        }
        if packet.timestamp
            != cursor
                .timestamp
                .wrapping_add((offset * self.format.frames) as u32)
        {
            return Err(Error::Timestamp);
        }
        let slot = (cursor.slot + offset) % self.slots.len();
        let slot = &mut self.slots[slot];
        if slot.present {
            return Err(Error::Duplicate);
        }
        slot.bytes[..packet.payload.len()].copy_from_slice(packet.payload);
        slot.present = true;
        Ok(())
    }

    /// Decode into caller-owned engine PCM. Render the silence case as a gap
    /// (`Programme::render(None, …)`), not as verified presentation evidence.
    pub fn pull(&mut self, pcm: &mut [f32]) -> Result<Playout, Error> {
        if pcm.len() != self.format.samples_per_packet() {
            return Err(Error::Block);
        }
        if let Some(cursor) = &mut self.cursor {
            let next_slot = (cursor.slot + 1) % self.slots.len();
            let slot = &mut self.slots[cursor.slot];
            cursor.slot = next_slot;
            cursor.sequence = cursor.sequence.wrapping_add(1);
            cursor.timestamp = cursor.timestamp.wrapping_add(self.format.frames as u32);
            if std::mem::take(&mut slot.present) {
                let (pairs, _) = slot.bytes[..pcm.len() * 2].as_chunks::<2>();
                for (dst, bytes) in pcm.iter_mut().zip(pairs) {
                    *dst = f32::from(i16::from_be_bytes(*bytes)) / 32768.0;
                }
                return Ok(Playout::Audio);
            }
        }
        pcm.fill(0.0);
        Ok(Playout::Silence)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Interface {
    V4(Ipv4Addr),
    V6(u32),
}

/// A local-scope group on one explicitly selected multicast interface.
#[derive(Clone, Copy, Debug)]
pub struct Group {
    destination: SocketAddr,
    interface: Interface,
}

impl Group {
    pub fn new(destination: SocketAddr, interface: Interface) -> io::Result<Self> {
        let valid = match (destination, interface) {
            (SocketAddr::V4(addr), Interface::V4(iface)) => {
                addr.ip().octets()[0] == 239
                    && !iface.is_unspecified()
                    && !iface.is_multicast()
                    && !iface.is_broadcast()
            }
            (SocketAddr::V6(addr), Interface::V6(iface)) => {
                addr.ip().is_multicast()
                    && matches!(addr.ip().octets()[1] & 0x0f, 1 | 2 | 3 | 4 | 5 | 8)
                    && iface != 0
                    && addr.scope_id() == iface
            }
            _ => false,
        };
        if !valid || destination.port() == 0 {
            return Err(invalid("invalid local multicast group, interface or port"));
        }
        Ok(Self {
            destination,
            interface,
        })
    }

    /// Take ownership of a dedicated, unconnected socket bound to a source
    /// address on the selected interface. The caller MUST set
    /// egress multicast interface before calling this (IP_MULTICAST_IF or
    /// IPV6_MULTICAST_IF); the standard library cannot set/check those options.
    /// For IPv6 the caller MUST also bound IPV6_MULTICAST_HOPS to at most one.
    /// Do not call with a default-route socket when these controls are missing.
    /// Loopback delivery is controlled by the caller's socket options.
    pub fn sender_from_configured_socket(
        self,
        socket: UdpSocket,
        ipv4_ttl: u8,
    ) -> io::Result<MulticastSender> {
        let local = socket.local_addr()?;
        let valid = match (local, self.interface) {
            (SocketAddr::V4(local), Interface::V4(iface)) => *local.ip() == iface,
            (SocketAddr::V6(local), Interface::V6(iface)) => {
                !local.ip().is_unspecified()
                    && !local.ip().is_multicast()
                    && local.ip().to_ipv4_mapped().is_none()
                    && (!local.ip().is_unicast_link_local() || local.scope_id() == iface)
            }
            _ => false,
        };
        if !valid || ipv4_ttl > 1 {
            return Err(invalid("invalid multicast source binding or TTL"));
        }
        if self.destination.is_ipv4() {
            socket.set_multicast_ttl_v4(u32::from(ipv4_ttl))?;
        }
        socket.set_nonblocking(true)?;
        Ok(MulticastSender {
            socket,
            destination: self.destination,
        })
    }

    /// Bind the dedicated group port and join membership on the given interface.
    /// The caller supplies the exact expected sender address and UDP source port.
    /// This is a filter, not an authentication mechanism. Use a unique destination
    /// port per flow; wildcard socket binds do not prove the destination group.
    pub fn join(self, peer: SocketAddr) -> io::Result<MulticastReceiver> {
        if peer.is_ipv4() != self.destination.is_ipv4()
            || peer.ip().is_multicast()
            || peer.ip().is_unspecified()
            || peer.port() == 0
            || matches!(peer, SocketAddr::V4(peer) if peer.ip().is_broadcast())
            || matches!((peer, self.interface), (SocketAddr::V6(peer), Interface::V6(iface))
                if peer.ip().to_ipv4_mapped().is_some() || (peer.ip().is_unicast_link_local() && peer.scope_id() != iface))
        {
            return Err(invalid("invalid expected multicast peer"));
        }
        let wildcard = if peer.is_ipv4() { "0.0.0.0" } else { "::" };
        let socket = UdpSocket::bind((wildcard, self.destination.port()))?;
        socket.set_nonblocking(true)?;
        match (self.destination, self.interface) {
            (SocketAddr::V4(addr), Interface::V4(iface)) => {
                socket.join_multicast_v4(addr.ip(), &iface)?
            }
            (SocketAddr::V6(addr), Interface::V6(iface)) => {
                socket.join_multicast_v6(addr.ip(), iface)?
            }
            _ => return Err(invalid("invalid multicast family")),
        }
        Ok(MulticastReceiver {
            socket,
            peer,
            bytes: [0; MAX_DATAGRAM + 1],
        })
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub struct MulticastSender {
    socket: UdpSocket,
    destination: SocketAddr,
}

impl MulticastSender {
    /// One non-blocking send. Do not retry indefinitely on the media deadline.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        if !(HEADER..=MAX_DATAGRAM).contains(&bytes.len()) {
            return Err(invalid("invalid RTP datagram size"));
        }
        if self.socket.send_to(bytes, self.destination)? != bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }
}

pub struct MulticastReceiver {
    socket: UdpSocket,
    peer: SocketAddr,
    bytes: [u8; MAX_DATAGRAM + 1],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receive {
    Idle,
    Accepted,
    Dropped(Error),
}

impl MulticastReceiver {
    /// Poll one datagram, including rejected traffic, so callers can bound work
    /// under flood. Drop the socket to leave the group. Create a new socket and
    /// call `Receiver::rejoin` to discard the old ingress and jitter queues.
    pub fn receive(&mut self, receiver: &mut Receiver) -> io::Result<Receive> {
        let (len, peer) = match self.socket.recv_from(&mut self.bytes) {
            Ok(result) => result,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(Receive::Idle),
            Err(err) => return Err(err),
        };
        if len > MAX_DATAGRAM {
            return Ok(Receive::Dropped(Error::Datagram));
        }
        // Flowinfo is not a source identity; a link-local scope is.
        if peer.ip() != self.peer.ip()
            || peer.port() != self.peer.port()
            || matches!((peer, self.peer), (SocketAddr::V6(actual), SocketAddr::V6(expected))
                if actual.ip().is_unicast_link_local() && actual.scope_id() != expected.scope_id())
        {
            return Ok(Receive::Dropped(Error::ForeignSource));
        }
        Ok(match receiver.insert(&self.bytes[..len]) {
            Ok(()) => Receive::Accepted,
            Err(err) => Receive::Dropped(err),
        })
    }
}
