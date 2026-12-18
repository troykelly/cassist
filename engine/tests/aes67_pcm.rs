use cassist_engine::{
    fanout, processing,
    rtp::{
        self, Aes67Pcm, Encoding, PackedOutput, Packet, Packetizer, Playout, Receiver, RtpStart,
    },
};

const START: RtpStart = RtpStart {
    ssrc: 42,
    sequence: u16::MAX,
    timestamp: u32::MAX - 23,
};
const SAMPLES: usize = 96;

fn format(encoding: Encoding) -> Aes67Pcm {
    Aes67Pcm::new(encoding, 98, 48_000, 2, 48).unwrap()
}

#[test]
fn admits_only_the_narrow_pcm_matrix() {
    for encoding in [Encoding::L16, Encoding::L24] {
        for (pt, rate, channels, frames) in [
            (10, 48_000, 2, 48),
            (128, 48_000, 2, 48),
            (98, 44_100, 2, 48),
            (98, 48_000, 1, 48),
            (98, 48_000, 8, 48),
            (98, 48_000, 2, 47),
            (98, 48_000, 2, 6),
        ] {
            assert_eq!(
                Aes67Pcm::new(encoding, pt, rate, channels, frames),
                Err(rtp::Error::Format)
            );
        }
        assert!(Aes67Pcm::new(encoding, 127, 48_000, 2, 48).is_ok());
    }
}

#[test]
fn wire_vectors_and_bit_exact_round_trip_survive_reorder_and_wrap() {
    for (encoding, scale, expected) in [
        (
            Encoding::L16,
            32768.0,
            &[0x80, 0x00, 0x7f, 0xff, 0xff, 0xff, 0x00, 0x01][..],
        ),
        (
            Encoding::L24,
            8388608.0,
            &[
                0x80, 0x00, 0x00, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x01,
            ][..],
        ),
    ] {
        let format = format(encoding);
        let mut tx = Packetizer::new(format, 900, START);
        let mut rx = Receiver::new(format, 4, Some(START.ssrc)).unwrap();
        let mut audio = [0.; 2 * SAMPLES];
        audio[..4].copy_from_slice(&[-1., (scale - 1.) / scale, -1. / scale, 1. / scale]);
        for (i, sample) in audio[4..].iter_mut().enumerate() {
            *sample = ((i as i32 * 381_503 + 1_234_567).rem_euclid(scale as i32 * 2) - scale as i32)
                as f32
                / scale;
        }
        let mut packets = Vec::new();
        tx.push(900..911, &audio[..22], |_| panic!("partial packet"))
            .unwrap();
        tx.push(911..996, &audio[22..], |bytes| packets.push(bytes.to_vec()))
            .unwrap();
        assert_eq!(packets.len(), 2);
        let first = Packet::parse(&packets[0]).unwrap();
        let second = Packet::parse(&packets[1]).unwrap();
        assert_eq!(&first.payload[..expected.len()], expected);
        assert_eq!(first.payload.len(), SAMPLES * (expected.len() / 4));
        assert_eq!((first.sequence, first.timestamp), (u16::MAX, u32::MAX - 23));
        assert_eq!((second.sequence, second.timestamp), (0, 24));
        rx.insert(&packets[1]).unwrap();
        rx.insert(&packets[0]).unwrap();
        assert_eq!(rx.insert(&packets[0]), Err(rtp::Error::Duplicate));
        let mut result = [0.; SAMPLES];
        for expected in audio.as_chunks::<SAMPLES>().0 {
            assert_eq!(rx.pull(&mut result), Ok(Playout::Audio));
            assert_eq!(&result, expected);
        }
        assert_eq!(rx.pull(&mut result), Ok(Playout::Silence));
        assert_eq!(result, [0.; SAMPLES]);
        assert_eq!(rx.insert(&packets[1]), Err(rtp::Error::OutsideWindow));
        rx.rejoin();
        assert_eq!(rx.pull(&mut result), Ok(Playout::Silence));
    }
}

#[test]
fn malformed_and_foreign_input_do_not_poison_the_playout_window() {
    let format = format(Encoding::L24);
    let mut tx = Packetizer::new(format, 0, START);
    let mut first = Vec::new();
    let mut next = Vec::new();
    let mut rx = Receiver::new(format, 4, Some(START.ssrc)).unwrap();
    tx.push(0..48, &[0.25; SAMPLES], |bytes| first.extend(bytes))
        .unwrap();
    tx.push(48..96, &[0.50; SAMPLES], |bytes| next.extend(bytes))
        .unwrap();
    assert_eq!(
        rx.insert(&first[..first.len() - 1]),
        Err(rtp::Error::Payload)
    );
    let mut bad = first.clone();
    bad[0] |= 0x10;
    bad[14..16].fill(0xff);
    assert_eq!(rx.insert(&bad), Err(rtp::Error::Datagram));
    let mut bad = first.clone();
    bad[1] = 99;
    assert_eq!(rx.insert(&bad), Err(rtp::Error::Payload));
    let mut bad = first.clone();
    bad[8] = 1;
    assert_eq!(rx.insert(&bad), Err(rtp::Error::ForeignSource));
    rx.insert(&first).unwrap();
    let mut bad = next.clone();
    bad[7] ^= 1;
    assert_eq!(rx.insert(&bad), Err(rtp::Error::Timestamp));
    rx.insert(&next).unwrap();
    let mut output = [0.; SAMPLES];
    for value in [0.25, 0.50] {
        assert_eq!(rx.pull(&mut output), Ok(Playout::Audio));
        assert_eq!(output, [value; SAMPLES]);
    }
}

#[test]
fn exhaustive_l24_wire_round_trip_is_bit_exact() {
    // Exercise each of the 2^24 integer codes in small borrowed packets. The
    // final packet wraps through the first codes again to fill its last frame.
    let format = format(Encoding::L24);
    let mut tx = Packetizer::new(format, 0, START);
    let mut rx = Receiver::new(format, 1, Some(START.ssrc)).unwrap();
    let mut original = [0; 12 + SAMPLES * 3];
    original[0] = 0x80;
    original[1] = 98;
    original[8..12].copy_from_slice(&START.ssrc.to_be_bytes());
    let mut pcm = [0.; SAMPLES];
    for (block, code) in (0u32..1 << 24).step_by(SAMPLES).enumerate() {
        original[2..4].copy_from_slice(&START.sequence.wrapping_add(block as u16).to_be_bytes());
        let frame = block as u64 * 48;
        original[4..8].copy_from_slice(&START.timestamp.wrapping_add(frame as u32).to_be_bytes());
        for (offset, bytes) in original[12..].as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let [_, a, b, c] = (code + offset as u32).to_be_bytes();
            *bytes = [a, b, c];
        }
        rx.insert(&original).unwrap();
        assert_eq!(rx.pull(&mut pcm), Ok(Playout::Audio));
        tx.push(frame..frame + 48, &pcm, |encoded| {
            assert_eq!(encoded, original)
        })
        .unwrap();
    }
}

#[test]
fn l24_clips_full_scale_and_encodes_ties_and_nonfinite_samples() {
    let mut tx = Packetizer::new(format(Encoding::L24), 0, START);
    let mut pcm = [0.; SAMPLES];
    pcm[..8].copy_from_slice(&[
        f32::NEG_INFINITY,
        -2.,
        1.,
        f32::INFINITY,
        f32::NAN,
        -0.0,
        -0.5 / 8_388_608.,
        0.5 / 8_388_608.,
    ]);
    tx.push(0..48, &pcm, |packet| {
        assert_eq!(
            &Packet::parse(packet).unwrap().payload[..24],
            &[
                0x80, 0, 0, 0x80, 0, 0, 0x7f, 0xff, 0xff, 0x7f, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0xff,
                0xff, 0xff, 0, 0, 1
            ]
        );
    })
    .unwrap();
}

#[test]
fn packed_fanout_separates_encoding_and_shares_l24_across_subscribers() {
    let scope = fanout::Scope {
        domain: processing::Domain(1),
        permission: processing::Permission(1),
    };
    let l16 = fanout::Profile::l16(&[1, 0]).unwrap();
    let l24 = fanout::Profile::l24(&[1, 0]).unwrap();
    let mut fanout = fanout::Fanout::new(
        fanout::Config {
            scope,
            format: processing::Format {
                rate: 48_000.try_into().unwrap(),
                channels: 2,
            },
            max_frames: 48,
            history_blocks: 3,
            max_subscribers: 4,
        },
        0,
        &[l16, l24],
    )
    .unwrap();
    assert!(matches!(
        PackedOutput::join(&mut fanout, scope, format(Encoding::L24), l16, START),
        Err(rtp::PackedError::Payload(rtp::Error::Format))
    ));
    let mut a = PackedOutput::join(&mut fanout, scope, format(Encoding::L24), l24, START).unwrap();
    let mut b = PackedOutput::join(
        &mut fanout,
        scope,
        format(Encoding::L24),
        l24,
        RtpStart { ssrc: 43, ..START },
    )
    .unwrap();
    let mut c = PackedOutput::join(&mut fanout, scope, format(Encoding::L16), l16, START).unwrap();
    let mut pcm = [0.; SAMPLES];
    for frame in pcm.as_chunks_mut::<2>().0 {
        frame.copy_from_slice(&[-1., 1. / 8388608.]);
    }
    let producer = fanout.producer();
    let stats = fanout.publish(producer, 0, &pcm).unwrap();
    assert_eq!((stats.encodes, stats.encoded_bytes), (2, 480));
    let mut first = None;
    for tap in [&mut a, &mut b] {
        tap.poll(&mut fanout, |packet| {
            assert_eq!(&packet.payload()[..6], &[0, 0, 1, 0x80, 0, 0]);
            let address = packet.payload().as_ptr() as usize;
            assert_eq!(*first.get_or_insert(address), address);
            Ok(())
        })
        .unwrap();
        tap.abandon(&mut fanout).unwrap();
    }
    c.poll(&mut fanout, |packet| {
        assert_eq!(&packet.payload()[..4], &[0, 0, 0x80, 0]);
        Ok(())
    })
    .unwrap();
    c.abandon(&mut fanout).unwrap();
    assert_eq!(fanout.subscribers(), 0);
}
