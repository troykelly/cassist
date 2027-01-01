//! Bounded local fan-out for one authorized, continuous PCM upstream.
//!
//! Payload storage is shared; receiver queues, clocks and delivery evidence are
//! not. The trusted engine serializes all operations. No network I/O lives here.

use crate::{
    identity,
    network_pcm::{self, Encoding as PcmEncoding},
    processing::{Domain, Format, Permission, MAX_BLOCK_FRAMES, MAX_CHANNELS},
};
use std::{num::NonZeroU32, ops::Range};

pub const MAX_PROFILES: usize = 32;
pub const MAX_HISTORY_BLOCKS: usize = 64;
pub const MAX_SUBSCRIBERS: usize = 128;
pub const MAX_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

/// Trusted domain and authorization equivalence class, including grant version.
/// This is not a credential; derive it from engine state, not a network request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub domain: Domain,
    pub permission: Permission,
}

/// Headerless signed big-endian L16 or L24 PCM. The map identifies
/// input channels in wire order and may repeat a channel. Rate is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    map: [u8; MAX_CHANNELS],
    channels: u8,
    encoding: PcmEncoding,
}

impl Profile {
    pub fn l24(map: &[u8]) -> Result<Self, Error> {
        Self::new(PcmEncoding::L24, map)
    }

    pub fn l16(map: &[u8]) -> Result<Self, Error> {
        Self::new(PcmEncoding::L16, map)
    }

    fn new(encoding: PcmEncoding, map: &[u8]) -> Result<Self, Error> {
        if !(1..=MAX_CHANNELS).contains(&map.len())
            || map
                .iter()
                .any(|&channel| usize::from(channel) >= MAX_CHANNELS)
        {
            return Err(Error::Profile);
        }
        let mut result = Self {
            map: [0; MAX_CHANNELS],
            channels: map.len() as u8,
            encoding,
        };
        result.map[..map.len()].copy_from_slice(map);
        Ok(result)
    }

    pub fn channel_map(&self) -> &[u8] {
        &self.map[..usize::from(self.channels)]
    }

    pub fn encoding(&self) -> PcmEncoding {
        self.encoding
    }

    fn frame_bytes(self) -> usize {
        usize::from(self.channels) * self.encoding.bytes_per_sample()
    }
}

pub struct Config {
    pub scope: Scope,
    pub format: Format,
    pub max_frames: usize,
    pub history_blocks: usize,
    pub max_subscribers: usize,
}

/// Process-local binding to this upstream/playback lifetime. Mint a new fan-out
/// on incompatible upstream or grant changes; reject delayed blocks by binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Producer(u64);

/// Process-local handle for one subscription generation. Not receiver identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscription {
    id: u64,
    slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Capacity,
    Scope,
    Profile,
    DuplicateProfile,
    UnknownProfile,
    Producer,
    Block,
    Frame,
    StaleSubscription,
    NotStalled,
    Closed,
    IdentityExhausted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PublishStats {
    pub encodes: usize,
    /// Actual new payload bytes, excluding packet headers and retransmission.
    pub encoded_bytes: usize,
    pub dropped_subscribers: usize,
    /// Greatest readable depth immediately after publication, in whole blocks.
    pub max_queue_blocks: usize,
}

#[derive(Debug)]
pub struct Payload<'a> {
    pub frames: Range<u64>,
    pub rate: NonZeroU32,
    pub profile: Profile,
    pub bytes: &'a [u8],
}

#[derive(Debug)]
pub enum Read<'a> {
    Block(Payload<'a>),
    Empty,
    /// This subscription no longer receives blocks. Reset receiver transport
    /// state and rejoin at the then-current live head, or disconnect explicitly.
    Resync {
        expected: u64,
        live: u64,
    },
    Drained,
}

#[derive(Clone, Copy)]
struct Reader {
    id: u64,
    profile: usize,
    next: u64,
    expected: u64,
    end: Option<u64>,
    lost: bool,
}

#[derive(Clone, Copy)]
struct Encoding {
    profile: Profile,
    stride: usize,
    base: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Live,
    Finishing,
    Cancelled,
}

/// Fixed profile rings and independent reader cursors. A borrow of a payload
/// cannot survive another operation. Never hold it across blocking transport
/// work; adapters that need longer retention must use their own bounded storage.
pub struct Fanout {
    config: Config,
    producer: Producer,
    state: State,
    head: u64,
    seq: u64,
    profiles: Vec<Encoding>,
    payloads: Vec<u8>,
    ranges: Vec<Range<u64>>,
    readers: Vec<Option<Reader>>,
}

/// Logical storage and reader scan cost for one fan-out, not a CPU-time estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    /// Bytes for encoding records, block ranges and optional reader records;
    /// excludes inline state and allocator overhead.
    pub logical_metadata_bytes: usize,
    /// Bytes reserved for the PCM history rings of the unique profiles.
    pub retained_pcm_bytes: usize,
    /// Configured reader slots visited on each successful publish, even if empty.
    pub reader_slots_per_publish: usize,
}

struct Layout {
    encodings: [Encoding; MAX_PROFILES],
    cost: Cost,
}

impl Layout {
    fn validate(config: &Config, profiles: &[Profile]) -> Result<Self, Error> {
        let channels = usize::from(config.format.channels);
        if !(1..=MAX_BLOCK_FRAMES).contains(&config.max_frames)
            || !(1..=MAX_CHANNELS).contains(&channels)
            || !(1..=MAX_HISTORY_BLOCKS).contains(&config.history_blocks)
            || !(1..=MAX_SUBSCRIBERS).contains(&config.max_subscribers)
            || !(1..=MAX_PROFILES).contains(&profiles.len())
        {
            return Err(Error::Capacity);
        }
        let mut encodings = [Encoding {
            profile: profiles[0],
            stride: 0,
            base: 0,
        }; MAX_PROFILES];
        let mut capacity = 0;
        for (i, &profile) in profiles.iter().enumerate() {
            if profile
                .channel_map()
                .iter()
                .any(|&input| usize::from(input) >= channels)
            {
                return Err(Error::Profile);
            }
            if profiles[..i].contains(&profile) {
                return Err(Error::DuplicateProfile);
            }
            // Every term is capped above (including output channels by Profile).
            let stride = config.max_frames * profile.frame_bytes();
            encodings[i] = Encoding {
                profile,
                stride,
                base: capacity,
            };
            capacity += stride * config.history_blocks;
        }
        if capacity > MAX_PAYLOAD_BYTES {
            return Err(Error::Capacity);
        }
        Ok(Self {
            encodings,
            cost: Cost {
                logical_metadata_bytes: profiles.len() * std::mem::size_of::<Encoding>()
                    + config.history_blocks * std::mem::size_of::<Range<u64>>()
                    + config.max_subscribers * std::mem::size_of::<Option<Reader>>(),
                retained_pcm_bytes: capacity,
                reader_slots_per_publish: config.max_subscribers,
            },
        })
    }
}

impl Fanout {
    /// Validate the same layout used by `new`, without allocating or minting an identity.
    /// `profiles` lists unique encodings, not one entry per subscriber.
    pub fn preflight(config: &Config, profiles: &[Profile]) -> Result<Cost, Error> {
        Ok(Layout::validate(config, profiles)?.cost)
    }

    /// Preallocate all storage, off the render path. Profiles are unique within
    /// this one producer, rate, security domain and playback lifetime.
    pub fn new(config: Config, start: u64, profiles: &[Profile]) -> Result<Self, Error> {
        let layout = Layout::validate(&config, profiles)?;
        let mut encodings = reserved(profiles.len())?;
        encodings.extend_from_slice(&layout.encodings[..profiles.len()]);
        let capacity = layout.cost.retained_pcm_bytes;
        let mut payloads = reserved(capacity)?;
        payloads.resize(capacity, 0);
        let mut ranges = reserved(config.history_blocks)?;
        ranges.resize(config.history_blocks, 0..0);
        let mut readers = reserved(config.max_subscribers)?;
        readers.resize(config.max_subscribers, None);
        Ok(Self {
            config,
            producer: Producer(new_id()?),
            state: State::Live,
            head: start,
            seq: 0,
            profiles: encodings,
            payloads,
            ranges,
            readers,
        })
    }

    pub fn producer(&self) -> Producer {
        self.producer
    }
    pub fn head(&self) -> u64 {
        self.head
    }
    pub(crate) fn rate(&self) -> NonZeroU32 {
        self.config.format.rate
    }
    pub fn payload_capacity_bytes(&self) -> usize {
        self.payloads.len()
    }

    /// Outstanding cursors (including any stalled reader that needs to rejoin
    /// or disconnect). The owner can retire a finished fan-out when this is zero.
    pub fn subscribers(&self) -> usize {
        self.readers.iter().flatten().count()
    }

    /// A late join starts at the live frontier, not in retained history.
    pub fn join(&mut self, scope: Scope, profile: Profile) -> Result<Subscription, Error> {
        self.check_join(scope)?;
        let profile = self
            .profiles
            .iter()
            .position(|p| p.profile == profile)
            .ok_or(Error::UnknownProfile)?;
        let slot = self
            .readers
            .iter()
            .position(Option::is_none)
            .ok_or(Error::Capacity)?;
        self.install(slot, profile)
    }

    /// Replace a stalled reader's token with a new generation. The adapter
    /// must reset its transport and schedule the new join on the domain clock.
    pub fn rejoin(&mut self, scope: Scope, stalled: Subscription) -> Result<Subscription, Error> {
        self.check_join(scope)?;
        let reader = self.reader(stalled)?;
        if reader.end.is_some() || !reader.lost {
            return Err(Error::NotStalled);
        }
        self.install(stalled.slot, reader.profile)
    }

    /// Encode only profiles with a live reader, once each. Overrun permanently
    /// drops the lagging cursor until explicit rejoin. Invalid input changes
    /// neither history nor cursors. Submit PCM or explicit silence at `head`.
    pub fn publish(
        &mut self,
        producer: Producer,
        start: u64,
        pcm: &[f32],
    ) -> Result<PublishStats, Error> {
        if self.state != State::Live {
            return Err(Error::Closed);
        }
        if producer != self.producer {
            return Err(Error::Producer);
        }
        let channels = usize::from(self.config.format.channels);
        let frames = pcm.len() / channels;
        if frames == 0 || frames > self.config.max_frames || frames * channels != pcm.len() {
            return Err(Error::Block);
        }
        if start != self.head {
            return Err(Error::Frame);
        }
        let end = start.checked_add(frames as u64).ok_or(Error::Frame)?;
        // One or more frames per sequence number; a valid end also bounds seq+1.
        let next = self.seq + 1;
        let depth = self.config.history_blocks as u64;
        let mut stats = PublishStats::default();
        let mut active = 0u32;
        for reader in self.readers.iter_mut().flatten() {
            if reader.lost || reader.end == Some(reader.next) {
                continue;
            }
            if next - reader.next > depth {
                reader.lost = true;
                stats.dropped_subscribers += 1;
                continue;
            }
            if reader.end.is_none() {
                active |= 1 << reader.profile;
            }
            let unread = reader.end.unwrap_or(next) - reader.next;
            stats.max_queue_blocks = stats.max_queue_blocks.max(unread as usize);
        }
        let slot = self.slot(self.seq);
        self.ranges[slot] = start..end;
        // Only visit active profiles, independent of the configured profile count.
        while active != 0 {
            let i = active.trailing_zeros() as usize;
            active &= active - 1;
            let enc = &self.profiles[i];
            let len = frames * enc.profile.frame_bytes();
            let offset = enc.base + enc.stride * slot;
            pack_pcm(
                pcm,
                channels,
                enc.profile,
                &mut self.payloads[offset..offset + len],
            );
            stats.encodes += 1;
            stats.encoded_bytes += len;
        }
        self.seq = next;
        self.head = end;
        Ok(stats)
    }

    /// Consume one unread block, not proof of send or presentation. Call only
    /// with adapter capacity available. If delivery then fails, disconnect and
    /// join afresh rather than claiming that the missing frames were delivered.
    pub fn next(&mut self, subscription: Subscription) -> Result<Read<'_>, Error> {
        let reader = self.reader(subscription)?;
        if reader.lost {
            if reader.end.is_some() {
                self.readers[subscription.slot] = None;
            }
            return Ok(Read::Resync {
                expected: reader.expected,
                live: self.head,
            });
        }
        if reader.end == Some(reader.next) {
            self.readers[subscription.slot] = None;
            return Ok(Read::Drained);
        }
        if reader.next == self.seq {
            return Ok(Read::Empty);
        }
        let slot = self.slot(reader.next);
        let frames = self.ranges[slot].clone();
        let enc = &self.profiles[reader.profile];
        let len = (frames.end - frames.start) as usize * enc.profile.frame_bytes();
        let offset = enc.base + enc.stride * slot;
        self.readers[subscription.slot] = Some(Reader {
            next: reader.next + 1,
            expected: frames.end,
            ..reader
        });
        Ok(Read::Block(Payload {
            frames,
            rate: self.config.format.rate,
            profile: enc.profile,
            bytes: &self.payloads[offset..offset + len],
        }))
    }

    /// Detach at the current boundary without accepting further blocks. A
    /// later ring overwrite may still force resync. Drain is not for revocation.
    pub fn drain(&mut self, subscription: Subscription) -> Result<(), Error> {
        let mut reader = self.reader(subscription)?;
        reader.end = Some(reader.end.unwrap_or(self.seq));
        self.readers[subscription.slot] = Some(reader);
        Ok(())
    }

    /// Immediately invalidate one cursor (disconnect, revoke, or abandon).
    pub fn disconnect(&mut self, subscription: Subscription) -> Result<(), Error> {
        self.reader(subscription)?;
        self.readers[subscription.slot] = None;
        Ok(())
    }

    /// Gracefully seal this producer, letting readers drain pre-existing data.
    /// The owner decides when to disconnect non-draining readers and drop storage.
    pub fn finish(&mut self) {
        if self.state == State::Live {
            self.state = State::Finishing;
            for reader in self.readers.iter_mut().flatten() {
                reader.end = Some(reader.end.unwrap_or(self.seq));
            }
        }
    }

    /// Revoke all access immediately, including during graceful drain. Drop the
    /// fan-out to free storage; the adapter must separately discard its copies.
    pub fn cancel(&mut self) {
        self.state = State::Cancelled;
        self.readers.fill(None);
    }

    fn slot(&self, seq: u64) -> usize {
        (seq % self.config.history_blocks as u64) as usize
    }

    fn check_join(&self, scope: Scope) -> Result<(), Error> {
        if self.state != State::Live {
            return Err(Error::Closed);
        }
        if scope != self.config.scope {
            return Err(Error::Scope);
        }
        Ok(())
    }

    fn reader(&self, subscription: Subscription) -> Result<Reader, Error> {
        if self.state == State::Cancelled {
            return Err(Error::Closed);
        }
        self.readers
            .get(subscription.slot)
            .copied()
            .flatten()
            .filter(|reader| reader.id == subscription.id)
            .ok_or(Error::StaleSubscription)
    }

    fn install(&mut self, slot: usize, profile: usize) -> Result<Subscription, Error> {
        let id = new_id()?;
        self.readers[slot] = Some(Reader {
            id,
            profile,
            next: self.seq,
            expected: self.head,
            end: None,
            lost: false,
        });
        Ok(Subscription { id, slot })
    }
}

fn new_id() -> Result<u64, Error> {
    identity().map_err(|_| Error::IdentityExhausted)
}

fn reserved<T>(capacity: usize) -> Result<Vec<T>, Error> {
    let mut data = Vec::new();
    data.try_reserve_exact(capacity)
        .map_err(|_| Error::Capacity)?;
    Ok(data)
}

fn pack_pcm(input: &[f32], channels: usize, profile: Profile, out: &mut [u8]) {
    let map = profile.channel_map();
    match profile.encoding {
        PcmEncoding::L16 => {
            for (frame, bytes) in input
                .chunks_exact(channels)
                .zip(out.chunks_exact_mut(map.len() * 2))
            {
                for (&source, dest) in map.iter().zip(bytes.as_chunks_mut::<2>().0) {
                    *dest = network_pcm::encode_l16(frame[usize::from(source)]);
                }
            }
        }
        PcmEncoding::L24 => {
            for (frame, bytes) in input
                .chunks_exact(channels)
                .zip(out.chunks_exact_mut(map.len() * 3))
            {
                for (&source, dest) in map.iter().zip(bytes.as_chunks_mut::<3>().0) {
                    *dest = network_pcm::encode_l24(frame[usize::from(source)]);
                }
            }
        }
    }
}
