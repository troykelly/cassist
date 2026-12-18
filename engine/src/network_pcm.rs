//! Big-endian RTP linear PCM sample conversion shared by packetization and fanout.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    L16,
    L24,
}

impl Encoding {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::L16 => 2,
            Self::L24 => 3,
        }
    }
}

pub(crate) fn encode_l16(sample: f32) -> [u8; 2] {
    // Rust saturates the conversion and maps NaN to zero.
    ((sample * 32768.0).round() as i16).to_be_bytes()
}

pub(crate) fn encode_l24(sample: f32) -> [u8; 3] {
    let [_, a, b, c] = ((sample * 8_388_608.0).round() as i32)
        .clamp(-8_388_608, 8_388_607)
        .to_be_bytes();
    [a, b, c]
}

pub(crate) fn encode(encoding: Encoding, samples: &[f32], bytes: &mut [u8]) {
    match encoding {
        Encoding::L16 => {
            for (dst, &sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
                *dst = encode_l16(sample);
            }
        }
        Encoding::L24 => {
            for (dst, &sample) in bytes.as_chunks_mut::<3>().0.iter_mut().zip(samples) {
                *dst = encode_l24(sample);
            }
        }
    }
}

pub(crate) fn decode(encoding: Encoding, bytes: &[u8], samples: &mut [f32]) {
    match encoding {
        Encoding::L16 => {
            for (dst, &word) in samples.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *dst = f32::from(i16::from_be_bytes(word)) / 32768.0;
            }
        }
        Encoding::L24 => {
            for (dst, &[a, b, c]) in samples.iter_mut().zip(bytes.as_chunks::<3>().0) {
                // Left-align to sign extend without a branch.
                let value = i32::from_be_bytes([a, b, c, 0]) >> 8;
                *dst = value as f32 / 8_388_608.0;
            }
        }
    }
}
