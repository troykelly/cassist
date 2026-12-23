//! Bounded RTP data transport (RFC 3550) for fixed-duration L16/L24 PCM.
//! Session parameters are supplied out of band. There is no RTCP, SDP, clock
//! recovery, authentication or physical presentation evidence in this module.

pub use crate::network_pcm::Encoding;
pub mod arrival;
pub mod session;
use crate::{fanout, network_pcm, Programme};
use socket2::{Domain, Protocol, SockAddr, SockRef, Socket, Type};
use std::{
    io::{self, IoSlice},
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
    /// A valid forward packet exceeded the window. The caller may explicitly
    /// rejoin to recover if this persists while playout advances.
    ResyncRequired,
    Timestamp,
}

/// A mono or stereo L16 session with fixed packet duration and no DTX.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct L16(PcmFormat);

/// Validated packet format accepted by the shared packetizer and receiver.
/// Construct via [`L16`] or [`Aes67Pcm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    encoding: Encoding,
    payload_type: u8,
    rate: u32,
    channels: usize,
    frames: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Narrow network PCM matrix for AES67 interoperability work, not negotiation
/// or assurance of profile compliance. Stereo, 48 kHz, 1 ms packet duration.
pub struct Aes67Pcm(PcmFormat);

impl Aes67Pcm {
    pub fn new(
        encoding: Encoding,
        payload_type: u8,
        rate: u32,
        channels: usize,
        frames: usize,
    ) -> Result<Self, Error> {
        if !matches!(payload_type, 96..=127) || rate != 48_000 || channels != 2 || frames != 48 {
            return Err(Error::Format);
        }
        Ok(Self(PcmFormat {
            encoding,
            payload_type,
            rate,
            channels,
            frames,
        }))
    }
}

impl From<Aes67Pcm> for PcmFormat {
    fn from(value: Aes67Pcm) -> Self {
        value.0
    }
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
        Ok(Self(PcmFormat {
            encoding: Encoding::L16,
            payload_type,
            rate,
            channels,
            frames,
        }))
    }

    pub fn frames_per_packet(self) -> usize {
        self.0.frames_per_packet()
    }
    pub fn samples_per_packet(self) -> usize {
        self.0.samples_per_packet()
    }

    pub fn check_programme(self, programme: &Programme) -> Result<(), Error> {
        self.0.check_programme(programme)
    }
}

impl From<L16> for PcmFormat {
    fn from(value: L16) -> Self {
        value.0
    }
}

impl PcmFormat {
    pub(crate) fn payload_type(self) -> u8 {
        self.payload_type
    }
    pub fn frames_per_packet(self) -> usize {
        self.frames
    }
    pub fn samples_per_packet(self) -> usize {
        self.frames * self.channels
    }
    pub fn encoding(self) -> Encoding {
        self.encoding
    }
    pub fn payload_bytes(self) -> usize {
        self.samples_per_packet() * self.encoding.bytes_per_sample()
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
    format: PcmFormat,
    next_frame: u64,
    sequence: u16,
    timestamp: u32,
    filled: usize,
    bytes: [u8; MAX_DATAGRAM],
}

impl Packetizer {
    pub fn new(format: impl Into<PcmFormat>, start_frame: u64, start: RtpStart) -> Self {
        let format = format.into();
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
        format: impl Into<PcmFormat>,
        programme: &Programme,
        start: RtpStart,
    ) -> Result<Self, Error> {
        let format = format.into();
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
        let len = self.format.payload_bytes();
        let width = self.format.encoding.bytes_per_sample();
        let mut remaining = pcm;
        while !remaining.is_empty() {
            let count = remaining.len().min((len - self.filled) / width);
            let left = HEADER + self.filled;
            network_pcm::encode(
                self.format.encoding,
                &remaining[..count],
                &mut self.bytes[left..left + count * width],
            );
            remaining = &remaining[count..];
            self.filled += count * width;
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

/// One RTP datagram, split into a per-sink header and a packed payload. A
/// transport must submit both slices atomically as one datagram.
pub struct Datagram<'a> {
    header: &'a [u8; HEADER],
    payload: &'a [u8],
}

impl Datagram<'_> {
    pub fn header(&self) -> &[u8] {
        self.header
    }

    pub fn payload(&self) -> &[u8] {
        self.payload
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PackedPoll {
    Empty,
    Block {
        packets: usize,
    },
    Drained {
        discarded: Option<Range<u64>>,
    },
    Resync {
        expected: u64,
        live: u64,
        discarded: Option<Range<u64>>,
    },
    Closed,
}

#[derive(Debug)]
pub enum PackedError {
    Fanout(fanout::Error),
    Payload(Error),
    Delivery {
        undelivered: Range<u64>,
        cause: io::Error,
    },
}

/// Transport state for one authorized fanout subscription. Create at the live
/// frame recorded at admission, and use a fresh RTP start on binding/rejoin.
/// A sink cannot substitute a different subscription during polling.
pub struct PackedOutput {
    producer: fanout::Producer,
    subscription: Option<fanout::Subscription>,
    framing: Framing<{ MAX_DATAGRAM - HEADER }>,
}

// Shared by standalone fanout readers and already-subscribed session slots.
struct Framing<const CAP: usize> {
    format: PcmFormat,
    profile: fanout::Profile,
    head: u64,
    sequence: u16,
    timestamp: u32,
    header: [u8; HEADER],
    partial: [u8; CAP],
    filled: usize,
}

impl PackedOutput {
    pub fn join(
        fanout: &mut fanout::Fanout,
        scope: fanout::Scope,
        format: impl Into<PcmFormat>,
        profile: fanout::Profile,
        start: RtpStart,
    ) -> Result<Self, PackedError> {
        let format = format.into();
        if format.channels != profile.channel_map().len()
            || format.encoding != profile.encoding()
            || format.rate != fanout.rate().get()
        {
            return Err(PackedError::Payload(Error::Format));
        }
        let frame = fanout.head();
        let subscription = fanout.join(scope, profile).map_err(PackedError::Fanout)?;
        Ok(Self {
            producer: fanout.producer(),
            subscription: Some(subscription),
            framing: Framing::new(format, profile, frame, start),
        })
    }

    /// Consume at most one fanout block. The engine owner serializes access;
    /// the callback must synchronously accept the packet (e.g. into a bounded
    /// handoff), must not block, and cannot retain borrowed data. Do not hold
    /// the render owner behind a network call. Call only when ready for a block.
    /// A callback failure disconnects this sink and returns its unsent range.
    /// No status here constitutes evidence of presentation.
    pub fn poll(
        &mut self,
        fanout: &mut fanout::Fanout,
        mut emit: impl FnMut(Datagram<'_>) -> io::Result<()>,
    ) -> Result<PackedPoll, PackedError> {
        let Some(subscription) = self.subscription else {
            return Ok(PackedPoll::Closed);
        };
        if fanout.producer() != self.producer {
            return Err(PackedError::Fanout(fanout::Error::Producer));
        }
        let result = match fanout.next(subscription) {
            Ok(fanout::Read::Block(payload)) => self.framing.block(payload, &mut emit),
            Ok(fanout::Read::Empty) => return Ok(PackedPoll::Empty),
            Ok(fanout::Read::Drained) => {
                self.subscription = None;
                return Ok(PackedPoll::Drained {
                    discarded: self.framing.discard_partial(),
                });
            }
            Ok(fanout::Read::Resync { expected, live }) => {
                let discarded = self.retire(fanout);
                return Ok(PackedPoll::Resync {
                    expected,
                    live,
                    discarded,
                });
            }
            Err(error) => Err(PackedError::Fanout(error)),
        };
        if result.is_err() {
            self.retire(fanout);
        }
        result
    }

    /// Revoke/abandon immediately, not a graceful drain. Does not transmit a
    /// partial interval. Bind a new adapter only after authorizing again.
    pub fn abandon(
        &mut self,
        fanout: &mut fanout::Fanout,
    ) -> Result<Option<Range<u64>>, fanout::Error> {
        if fanout.producer() != self.producer {
            return Err(fanout::Error::Producer);
        }
        Ok(self.retire(fanout))
    }

    /// Stop accepting future blocks at the current published boundary, while
    /// allowing this subscription's already buffered data to drain.
    pub fn drain(&mut self, fanout: &mut fanout::Fanout) -> Result<(), fanout::Error> {
        if fanout.producer() != self.producer {
            return Err(fanout::Error::Producer);
        }
        if let Some(subscription) = self.subscription {
            fanout.drain(subscription)?;
        }
        Ok(())
    }

    fn retire(&mut self, fanout: &mut fanout::Fanout) -> Option<Range<u64>> {
        if let Some(subscription) = self.subscription.take() {
            let _ = fanout.disconnect(subscription);
        }
        self.framing.discard_partial()
    }
}

impl<const CAP: usize> Framing<CAP> {
    fn new(format: PcmFormat, profile: fanout::Profile, frame: u64, start: RtpStart) -> Self {
        assert!(format.payload_bytes() <= CAP);
        let mut header = [0; HEADER];
        header[0] = 0x80;
        header[1] = format.payload_type;
        header[8..12].copy_from_slice(&start.ssrc.to_be_bytes());
        Self {
            format,
            profile,
            head: frame,
            sequence: start.sequence,
            timestamp: start.timestamp,
            header,
            partial: [0; CAP],
            filled: 0,
        }
    }

    fn discard_partial(&mut self) -> Option<Range<u64>> {
        let filled = std::mem::take(&mut self.filled);
        (filled != 0).then(|| {
            self.head
                - (filled / (self.format.channels * self.format.encoding.bytes_per_sample())) as u64
                ..self.head
        })
    }

    fn block(
        &mut self,
        payload: fanout::Payload<'_>,
        emit: &mut impl FnMut(Datagram<'_>) -> io::Result<()>,
    ) -> Result<PackedPoll, PackedError> {
        let stride = self.format.channels * self.format.encoding.bytes_per_sample();
        let packet_bytes = self.format.frames * stride;
        let mut rest = payload.bytes;
        if payload.profile != self.profile || payload.rate.get() != self.format.rate {
            return Err(PackedError::Payload(Error::Format));
        }
        if payload.frames.start != self.head
            || rest.is_empty()
            || !rest.len().is_multiple_of(stride)
            || payload.frames.end.checked_sub(self.head) != Some((rest.len() / stride) as u64)
        {
            return Err(PackedError::Payload(Error::Block));
        }
        let mut packet_start = self.head - (self.filled / stride) as u64;
        let mut packets = 0;
        while !rest.is_empty() {
            let bytes = if self.filled == 0 && rest.len() >= packet_bytes {
                // An aligned packet borrows the original fanout ring bytes.
                let (whole, tail) = rest.split_at(packet_bytes);
                rest = tail;
                whole
            } else {
                let copied = (packet_bytes - self.filled).min(rest.len());
                let (prefix, tail) = rest.split_at(copied);
                rest = tail;
                self.partial[self.filled..self.filled + copied].copy_from_slice(prefix);
                self.filled += copied;
                if self.filled != packet_bytes {
                    break;
                }
                &self.partial[..packet_bytes]
            };
            self.header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
            self.header[4..8].copy_from_slice(&self.timestamp.to_be_bytes());
            self.sequence = self.sequence.wrapping_add(1);
            self.timestamp = self.timestamp.wrapping_add(self.format.frames as u32);
            // Commit the progress of preceding packets before a possible error.
            self.head = packet_start + self.format.frames as u64;
            self.filled = 0;
            if let Err(cause) = emit(Datagram {
                header: &self.header,
                payload: bytes,
            }) {
                return Err(PackedError::Delivery {
                    undelivered: packet_start..payload.frames.end,
                    cause,
                });
            }
            packet_start = self.head;
            packets += 1;
        }
        self.head = payload.frames.end;
        Ok(PackedPoll::Block { packets })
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
    /// Furthest buffered offset before the first anchored pull. None after it.
    preroll: Option<usize>,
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
    format: PcmFormat,
    expected_ssrc: Option<u32>,
    cursor: Option<Cursor>,
    slots: Box<[Slot]>,
}

impl Receiver {
    pub fn new(
        format: impl Into<PcmFormat>,
        window: usize,
        expected_ssrc: Option<u32>,
    ) -> Result<Self, Error> {
        let format = format.into();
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

    // Advance an already anchored cursor without decoding missed intervals.
    // The arrival scheduler bounds count below the window before calling.
    fn discard(&mut self, count: usize) {
        debug_assert!(count < self.slots.len());
        if let Some(cursor) = &mut self.cursor {
            for _ in 0..count {
                self.slots[cursor.slot].present = false;
                cursor.slot = (cursor.slot + 1) % self.slots.len();
            }
            cursor.preroll = None;
            cursor.sequence = cursor.sequence.wrapping_add(count as u16);
            cursor.timestamp = cursor
                .timestamp
                .wrapping_add((count * self.format.frames) as u32);
        }
    }

    pub fn insert(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let packet = Packet::parse(bytes)?;
        if packet.payload_type != self.format.payload_type
            || packet.payload.len() != self.format.payload_bytes()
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
            preroll: Some(0),
        });
        if cursor.ssrc != packet.ssrc {
            return Err(Error::ForeignSource);
        }
        let delta = packet.sequence.wrapping_sub(cursor.sequence) as i16;
        let offset = usize::from(delta.unsigned_abs());
        let width = self.slots.len();
        if delta < 0 && !cursor.preroll.is_some_and(|last| last + offset < width) {
            return Err(Error::OutsideWindow);
        }
        if packet.timestamp
            != cursor
                .timestamp
                .wrapping_add_signed(i32::from(delta) * self.format.frames as i32)
        {
            return Err(Error::Timestamp);
        }
        if offset >= width {
            return Err(Error::ResyncRequired);
        }
        let slot = if delta < 0 {
            let slot = (cursor.slot + width - offset) % width;
            cursor.sequence = packet.sequence;
            cursor.timestamp = packet.timestamp;
            cursor.slot = slot;
            cursor.preroll = cursor.preroll.map(|last| last + offset);
            slot
        } else {
            cursor.preroll = cursor.preroll.map(|last| last.max(offset));
            (cursor.slot + offset) % width
        };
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
            cursor.preroll = None;
            cursor.slot = next_slot;
            cursor.sequence = cursor.sequence.wrapping_add(1);
            cursor.timestamp = cursor.timestamp.wrapping_add(self.format.frames as u32);
            if std::mem::take(&mut slot.present) {
                network_pcm::decode(
                    self.format.encoding,
                    &slot.bytes[..self.format.payload_bytes()],
                    pcm,
                );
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
                    && matches!(addr.ip().octets()[1] & 0x0f, 1 | 2)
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

    /// Open a dedicated sender bound to `source`. The kernel assigns a port if
    /// zero. Select the egress interface and limit TTL/hops before any send.
    /// `hops = 0` limits delivery to this host; `1` permits the local link.
    pub fn sender(
        self,
        source: SocketAddr,
        hops: u8,
        loopback: bool,
    ) -> io::Result<MulticastSender> {
        let valid = match (source, self.interface) {
            (SocketAddr::V4(local), Interface::V4(iface)) => *local.ip() == iface,
            (SocketAddr::V6(local), Interface::V6(iface)) => {
                !local.ip().is_unspecified()
                    && !local.ip().is_multicast()
                    && local.ip().to_ipv4_mapped().is_none()
                    && (!local.ip().is_unicast_link_local() || local.scope_id() == iface)
            }
            _ => false,
        };
        if !valid || hops > 1 {
            return Err(invalid("invalid multicast source binding or hop limit"));
        }
        let socket = Socket::new(
            Domain::for_address(source),
            Type::DGRAM,
            Some(Protocol::UDP),
        )?;
        match self.interface {
            Interface::V4(iface) => {
                socket.set_multicast_if_v4(&iface)?;
                socket.set_multicast_ttl_v4(u32::from(hops))?;
                socket.set_multicast_loop_v4(loopback)?;
            }
            Interface::V6(iface) => {
                socket.set_only_v6(true)?;
                socket.set_multicast_if_v6(iface)?;
                socket.set_multicast_hops_v6(u32::from(hops))?;
                socket.set_multicast_loop_v6(loopback)?;
            }
        }
        socket.bind(&source.into())?;
        socket.set_nonblocking(true)?;
        Ok(MulticastSender {
            socket: socket.into(),
            destination: self.destination.into(),
        })
    }

    /// Bind the dedicated group port and join membership on the given interface.
    /// The caller supplies the exact expected sender address and UDP source port.
    /// This is a filter, not an authentication mechanism. Bind to the group,
    /// never to a wildcard (including on platforms where group bind fails).
    pub fn join(self, peer: SocketAddr) -> io::Result<MulticastReceiver> {
        self.open(peer, false)
    }

    /// The same, but other sockets on this computer that also ask for it can join
    /// the same group and port. Each of them then gets every datagram.
    pub fn join_shared(self, peer: SocketAddr) -> io::Result<MulticastReceiver> {
        self.open(peer, true)
    }

    fn open(self, peer: SocketAddr, shared: bool) -> io::Result<MulticastReceiver> {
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
        let socket = Socket::new(
            Domain::for_address(self.destination),
            Type::DGRAM,
            Some(Protocol::UDP),
        )?;
        if self.destination.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        #[cfg(target_os = "linux")]
        if self.destination.is_ipv4() {
            socket.set_multicast_all_v4(false)?;
        } else {
            socket.set_multicast_all_v6(false)?;
        }
        socket.set_reuse_address(shared)?;
        socket.bind(&self.destination.into())?;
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
            socket: socket.into(),
            group: self,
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
    destination: SockAddr,
}

impl MulticastSender {
    #[allow(dead_code)] // Matched to transmit metadata by private output composition.
    pub(crate) fn destination(&self) -> Option<SocketAddr> {
        self.destination.as_socket()
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// One non-blocking send. Do not retry indefinitely on the media deadline.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        if !(HEADER..=MAX_DATAGRAM).contains(&bytes.len()) {
            return Err(invalid("invalid RTP datagram size"));
        }
        if SockRef::from(&self.socket).send_to(bytes, &self.destination)? != bytes.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }

    /// One nonblocking, vectored UDP send. No payload concatenation or retry.
    pub fn send_packed(&self, datagram: Datagram<'_>) -> io::Result<()> {
        let parts = [
            IoSlice::new(datagram.header),
            IoSlice::new(datagram.payload),
        ];
        let sent = SockRef::from(&self.socket).send_to_vectored(&parts, &self.destination)?;
        if sent != HEADER + datagram.payload.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }
}

pub struct MulticastReceiver {
    socket: UdpSocket,
    group: Group,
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
    /// Close the old socket (discarding queued datagrams), clear the jitter
    /// buffer, and join on a fresh socket. If join fails, the old ingress is
    /// still closed so callers can continue to render silence.
    pub fn rejoin(self, receiver: &mut Receiver) -> io::Result<Self> {
        let (group, peer) = (self.group, self.peer);
        drop(self);
        receiver.rejoin();
        group.join(peer)
    }

    /// For waiting until it is readable.
    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    /// Poll one datagram, including rejected traffic, so callers can bound work
    /// under flood. Drop the socket to leave the group.
    pub fn receive(&mut self, receiver: &mut Receiver) -> io::Result<Receive> {
        Ok(match self.datagram()? {
            None => Receive::Idle,
            Some(Err(err)) => Receive::Dropped(err),
            Some(Ok(bytes)) => match receiver.insert(bytes) {
                Ok(()) => Receive::Accepted,
                Err(err) => Receive::Dropped(err),
            },
        })
    }

    /// The same for callers with a buffer of their own. `None` if idle.
    pub fn receive_packet(&mut self) -> io::Result<Option<Result<Packet<'_>, Error>>> {
        Ok(self.datagram()?.map(|bytes| Packet::parse(bytes?)))
    }

    /// One datagram of the expected peer, whatever it contains.
    fn datagram(&mut self) -> io::Result<Option<Result<&[u8], Error>>> {
        let (len, peer) = match self.socket.recv_from(&mut self.bytes) {
            Ok(result) => result,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(err) => return Err(err),
        };
        if len > MAX_DATAGRAM {
            return Ok(Some(Err(Error::Datagram)));
        }
        // Flowinfo is not a source identity; a link-local scope is.
        if peer.ip() != self.peer.ip()
            || peer.port() != self.peer.port()
            || matches!((peer, self.peer), (SocketAddr::V6(actual), SocketAddr::V6(expected))
                if actual.ip().is_unicast_link_local() && actual.scope_id() != expected.scope_id())
        {
            return Ok(Some(Err(Error::ForeignSource)));
        }
        Ok(Some(Ok(&self.bytes[..len])))
    }
}
