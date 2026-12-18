use cassist_engine::{
    aes67_sdp::{Description, Error, Origin, Transmit},
    broadcast_clock::{self as bc, BroadcastClock, Domain, Epoch, Observation, Profile},
    rtp::{Aes67Pcm, Encoding, Packet, PcmFormat},
};

const GM: [u8; 8] = [2, 0, 0, 255, 254, 0, 0, 1];
const NOW: u64 = 100_000_000;
// At NOW the first 32-bit RTP wrap is 16 frames away (before offset).
const TAI: u64 = 89_478_385_000_000;
const SDP: &str = "v=0\r\no=- 1 2 IN IP4 192.0.2.1\r\ns=Test stereo\r\nt=0 0\r\nm=audio 5004 RTP/AVP 98\r\nc=IN IP4 239.1.2.3/1\r\na=sendonly\r\na=rtpmap:98 L24/48000/2\r\na=ptime:1\r\na=maxptime:1\r\na=ts-refclk:ptp=IEEE1588-2008:02-00-00-FF-FE-00-00-01:12\r\na=mediaclk:direct=4294967295\r\n";
fn domain(profile: Profile) -> Domain {
    Domain {
        profile,
        number: 12,
        grandmaster: GM,
        time_base: 7,
    }
}
fn clock(profile: Profile, rate: u32) -> (BroadcastClock, Epoch) {
    let mut result = BroadcastClock::new(bc::Config {
        sample_rate: rate.try_into().unwrap(),
        max_age_ns: 1_000_000_000.try_into().unwrap(),
        min_spacing_ns: NOW.try_into().unwrap(),
        horizon_frames: rate.try_into().unwrap(),
        max_error_ns: 100_000.try_into().unwrap(),
        max_rate_error_ppb: 1000,
    })
    .unwrap();
    let domain = domain(profile);
    let epoch = result.arm(domain, 0).unwrap();
    for i in 0..2 {
        let now = i * NOW;
        result
            .observe(
                now,
                Observation {
                    epoch,
                    domain,
                    monotonic_ns: now,
                    frame: i * u64::from(rate) / 10,
                    network_ns: TAI + now,
                    error_ns: 0,
                    locked: true,
                    traceable: true,
                },
            )
            .unwrap();
    }
    (result, epoch)
}

#[test]
fn parses_scoped_connection_and_preserves_media_clock_offset() {
    let desc = Description::parse(SDP.as_bytes()).unwrap();
    let expected = Aes67Pcm::new(Encoding::L24, 98, 48_000, 2, 48).unwrap();
    assert_eq!(desc.pcm(), expected);
    assert_eq!(desc.destination(), "239.1.2.3:5004".parse().unwrap());
    assert_eq!(desc.offset(), u32::MAX);
    assert_eq!(
        Description::parse(SDP.replace("ptime:1", "ptime:1.000").as_bytes()),
        Ok(desc)
    );
    let session_clocks = SDP.replace("m=audio 5004 RTP/AVP 98\r\nc=IN IP4 239.1.2.3/1\r\na=sendonly\r\na=rtpmap:98 L24/48000/2\r\na=ptime:1\r\na=maxptime:1\r\n", "") + "m=audio 5004 RTP/AVP 98\r\nc=IN IP4 239.1.2.3/1\r\na=rtpmap:98 L24/48000/2\r\na=ptime:1\r\n";
    assert_eq!(Description::parse(session_clocks.as_bytes()), Ok(desc));
    let session_level = SDP
        .replace("c=IN IP4 239.1.2.3/1\r\n", "")
        .replace("t=0 0", "c=IN IP4 239.1.2.3/1\r\nt=0 0");
    assert_eq!(Description::parse(session_level.as_bytes()), Ok(desc));
    assert_eq!(
        Description::parse(SDP.replace("\r\n", "\n").as_bytes()),
        Ok(desc)
    );
    assert_eq!(desc.check_domain(domain(Profile::Aes67Ptp)), Ok(()));
    assert_eq!(
        desc.check_domain(domain(Profile::SmpteSt2059)),
        Err(Error::ClockMismatch)
    );
    assert_eq!(
        desc.check_domain(domain(Profile::Gptp8021As)),
        Err(Error::ClockMismatch)
    );
    assert_eq!(
        desc.check_domain(Domain {
            number: 0,
            ..domain(Profile::Aes67Ptp)
        }),
        Err(Error::ClockMismatch)
    );
    assert_eq!(
        desc.check_domain(Domain {
            grandmaster: [4; 8],
            ..domain(Profile::Aes67Ptp)
        }),
        Err(Error::ClockMismatch)
    );
}

#[test]
fn canonical_tx_and_actual_packets_share_parsed_timestamp_phase() {
    let (mut clock, epoch) = clock(Profile::Aes67Ptp, 48_000);
    for (encoding, offset) in [(Encoding::L16, 0), (Encoding::L24, u32::MAX)] {
        let pcm = Aes67Pcm::new(encoding, 98, 48_000, 2, 48).unwrap();
        let tx = Transmit::new(
            Origin {
                address: "192.0.2.1".parse().unwrap(),
                session: 1,
                revision: 2,
            },
            "239.1.2.3:5004".parse().unwrap(),
            pcm,
            offset,
            &mut clock,
            epoch,
            NOW,
        )
        .unwrap();
        let sdp = tx.sdp(&mut clock, NOW).unwrap();
        assert!(sdp.ends_with("\r\n"));
        let desc = Description::parse(sdp.as_bytes()).unwrap();
        assert_eq!(desc.pcm(), pcm);
        assert_eq!(desc.offset(), offset);
        // Independent integer expectation at the 1588 epoch, modulo RTP wrap.
        let expected = u32::MAX - 15;
        let start = tx.rtp_start(&mut clock, NOW, 4800, 1, 65535).unwrap();
        assert_eq!(start.timestamp, expected.wrapping_add(offset));
        let reference = desc.rtp_reference(&mut clock, epoch, NOW, 4801).unwrap();
        assert_eq!(reference.timestamp, start.timestamp.wrapping_add(1));
        let mut packetizer = tx.packetizer(&mut clock, NOW, 4800, 1, 65535).unwrap();
        packetizer
            .push(4800..4896, &[0.; 192], |packet| {
                let p = Packet::parse(packet).unwrap();
                assert_eq!(p.payload_type, 98);
                assert_eq!(p.payload.len(), PcmFormat::from(pcm).payload_bytes());
                let frame = clock.rtp_frame(reference, NOW, p.timestamp).unwrap();
                assert_eq!(frame, if p.sequence == 65535 { 4800 } else { 4848 });
            })
            .unwrap();
        assert_eq!(tx.sdp(&mut clock, NOW).unwrap(), sdp);
    }
    let desc = Description::parse(SDP.as_bytes()).unwrap();
    clock.suspend(epoch, NOW).unwrap();
    assert_eq!(
        desc.rtp_reference(&mut clock, epoch, NOW, 4800),
        Err(Error::Clock(bc::Error::Unqualified))
    );
}

#[test]
fn rejects_incompatible_or_ambiguous_descriptions() {
    for (old, new) in [
        ("v=0", "v=1"),
        ("t=0 0", "t=0 5"),
        ("IN IP4 239.1.2.3/1", "IN IP4 192.0.2.1"),
        ("239.1.2.3/1", "239.1.2.3/4"),
        ("239.1.2.3/1", "239.1.2.3/1/2"),
        ("5004 RTP/AVP 98", "5004 RTP/SAVP 98"),
        ("5004 RTP/AVP 98", "5004 RTP/AVP 98 99"),
        ("5004 RTP/AVP 98", "0 RTP/AVP 98"),
        ("rtpmap:98", "rtpmap:99"),
        ("L24/48000/2", "L24/48000/1"),
        ("L24/48000/2", "L16/44100/2"),
        ("ptime:1\r\n", "ptime:0.125\r\n"),
        ("a=sendonly", "a=recvonly"),
        (
            "a=sendonly",
            "a=source-filter: incl IN IP4 239.1.2.3 192.0.2.1",
        ),
        ("IEEE1588-2008", "IEEE802.1AS-2011"),
        ("IEEE1588-2008", "IEEE1588-2019"),
        (":12\r\n", "\r\n"),
        (":12\r\n", ":128\r\n"),
        ("FE-00", "GG-00"),
        ("direct=4294967295", "direct"),
        ("direct=4294967295", "direct=4294967296"),
        ("direct=4294967295", "direct=0 rate=1/2"),
        ("direct=4294967295", "sender"),
        ("a=ptime:1", "a=ptime:1\r\na=ptime:1"),
        ("a=sendonly", "a=sendonly\r\na=sendrecv"),
    ] {
        assert!(
            Description::parse(SDP.replace(old, new).as_bytes()).is_err(),
            "accepted {new}"
        );
    }
    assert!(Description::parse(format!("{SDP}m=audio 5006 RTP/AVP 98\r\n").as_bytes()).is_err());
    assert!(Description::parse(SDP.replace("Test stereo", "bad\0name").as_bytes()).is_err());
    assert!(Description::parse(SDP.trim_end().as_bytes()).is_err());
    assert_eq!(Description::parse(&[b'x'; 8193]), Err(Error::Bound));
}

#[test]
fn signalling_does_not_substitute_for_clock_profile_rate_or_live_epoch() {
    let parsed = Description::parse(SDP.as_bytes()).unwrap();
    for (profile, rate) in [
        (Profile::RavennaPtp, 48000),
        (Profile::SmpteSt2059, 48000),
        (Profile::Gptp8021As, 48000),
        (Profile::Aes67Ptp, 44100),
    ] {
        let (mut clock, epoch) = clock(profile, rate);
        assert_eq!(
            parsed.rtp_reference(&mut clock, epoch, NOW, 0),
            Err(Error::ClockMismatch)
        );
    }
    let (mut clock, epoch) = clock(Profile::Aes67Ptp, 48_000);
    let fresh = clock.arm(domain(Profile::Aes67Ptp), NOW).unwrap();
    assert_eq!(
        parsed.rtp_reference(&mut clock, epoch, NOW, 0),
        Err(Error::Clock(bc::Error::StaleEpoch))
    );
    assert_eq!(
        parsed.rtp_reference(&mut clock, fresh, NOW, 0),
        Err(Error::Clock(bc::Error::Unqualified))
    );
}

#[test]
#[ignore = "informational release-profile setup cost probe"]
fn measure_aes67_sdp() {
    use std::{hint::black_box, time::Instant};
    const ITER: u32 = 100_000;
    let (mut clock, epoch) = clock(Profile::Aes67Ptp, 48_000);
    let desc = Description::parse(SDP.as_bytes()).unwrap();
    let tx = Transmit::new(
        desc.origin(),
        desc.destination(),
        desc.pcm(),
        desc.offset(),
        &mut clock,
        epoch,
        NOW,
    )
    .unwrap();
    let expected_len = tx.sdp(&mut clock, NOW).unwrap().len();
    let mut parse_ns = [0.; 5];
    let mut write_ns = [0.; 5];
    for i in 0..5 {
        let start = Instant::now();
        for _ in 0..ITER {
            black_box(Description::parse(black_box(SDP.as_bytes())).unwrap());
        }
        parse_ns[i] = start.elapsed().as_secs_f64() * 1e9 / f64::from(ITER);
        let start = Instant::now();
        for _ in 0..ITER {
            black_box(tx.sdp(black_box(&mut clock), NOW).unwrap());
        }
        write_ns[i] = start.elapsed().as_secs_f64() * 1e9 / f64::from(ITER);
    }
    parse_ns.sort_by(f64::total_cmp);
    write_ns.sort_by(f64::total_cmp);
    println!("SDP parse {:.1} ns, qualified export {:.1} ns, input {} / output {expected_len} bytes, retained description {} bytes", parse_ns[2], write_ns[2], SDP.len(), std::mem::size_of::<Description>());
}
