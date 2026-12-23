// SPDX-License-Identifier: Apache-2.0
//! Packets of one stream that wait for their time.

use crate::{
    rtp::Packet,
    speaker_stream::{PACKET_FRAMES, PAYLOAD_TYPE},
};

/// 640 ms: more than the time by which packets are sent ahead. A power of two, so
/// that the place of a packet follows from its number across the wrap of that.
const PACKETS: usize = 128;
const BYTES: usize = PACKET_FRAMES * 4;

struct Slot {
    timestamp: u32,
    used: bool,
    /// As they arrived: most significant byte first.
    audio: [u8; BYTES],
}

pub(super) struct Buffer {
    slots: Box<[Slot]>,
    /// Number, timestamp and stream of the latest packet.
    latest: Option<(u16, u32, u32)>,
}

impl Buffer {
    pub(super) fn new() -> Self {
        let slots = (0..PACKETS).map(|_| Slot {
            timestamp: 0,
            used: false,
            audio: [0; BYTES],
        });
        Self {
            slots: slots.collect(),
            latest: None,
        }
    }

    /// Timestamp of the latest packet of this stream.
    pub(super) fn latest(&self, ssrc: u32) -> Option<u32> {
        let (_, timestamp, own) = self.latest?;
        (own == ssrc).then_some(timestamp)
    }

    /// Takes packets in any order. One of another stream begins anew.
    pub(super) fn insert(&mut self, packet: &Packet<'_>) {
        if packet.payload_type != PAYLOAD_TYPE || packet.payload.len() != BYTES {
            return;
        }
        let same = self.latest.filter(|latest| latest.2 == packet.ssrc);
        if same.is_none() {
            self.slots.iter_mut().for_each(|slot| slot.used = false);
        }
        // An old packet must neither lead the stream back nor replace a new one.
        let ahead = same.map_or(1, |latest| packet.timestamp.wrapping_sub(latest.1) as i32);
        if ahead > 0 {
            self.latest = Some((packet.sequence, packet.timestamp, packet.ssrc));
        } else if ahead.unsigned_abs() as usize >= PACKETS * PACKET_FRAMES {
            return;
        }
        let slot = &mut self.slots[usize::from(packet.sequence) % PACKETS];
        slot.timestamp = packet.timestamp;
        slot.used = true;
        slot.audio.copy_from_slice(packet.payload);
    }

    /// One frame of S16LE stereo, if its packet is here.
    pub(super) fn frame(&self, timestamp: u32) -> Option<[u8; 4]> {
        let (sequence, latest, _) = self.latest?;
        let frames = PACKET_FRAMES as i32;
        let ahead = timestamp.wrapping_sub(latest) as i32;
        let (packets, within) = (ahead.div_euclid(frames), ahead.rem_euclid(frames));
        let slot = &self.slots[usize::from(sequence.wrapping_add(packets as u16)) % PACKETS];
        // The place can hold a packet from a whole round before.
        if !slot.used || slot.timestamp != timestamp.wrapping_sub(within as u32) {
            return None;
        }
        let [a, b, c, d] = slot.audio.as_chunks::<4>().0[within as usize];
        Some([b, a, d, c])
    }
}
