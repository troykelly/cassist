use cassist_engine::{
    fanout::*,
    processing::{Domain, Format, Permission},
};

const SCOPE: Scope = Scope {
    domain: Domain(3),
    permission: Permission(9),
};

fn config(depth: usize, subscribers: usize) -> Config {
    Config {
        scope: SCOPE,
        format: Format {
            rate: 48_000.try_into().unwrap(),
            channels: 2,
        },
        max_frames: 4,
        history_blocks: depth,
        max_subscribers: subscribers,
    }
}

fn setup(start: u64, depth: usize, subscribers: usize) -> Fanout {
    Fanout::new(config(depth, subscribers), start, &[stereo(), swapped()]).unwrap()
}

fn stereo() -> Profile {
    Profile::l16(&[0, 1]).unwrap()
}
fn swapped() -> Profile {
    Profile::l16(&[1, 0]).unwrap()
}

fn block(fanout: &mut Fanout, sub: Subscription) -> Payload<'_> {
    match fanout.next(sub).unwrap() {
        Read::Block(block) => block,
        other => panic!("expected payload, got {other:?}"),
    }
}

#[test]
fn equivalent_subscribers_read_one_l16_payload_and_distinct_maps_encode_separately() {
    let mut f = setup(1000, 3, 4);
    let a = f.join(SCOPE, stereo()).unwrap();
    let b = f.join(SCOPE, stereo()).unwrap();
    let c = f.join(SCOPE, swapped()).unwrap();
    let stats = f
        .publish(
            f.producer(),
            1000,
            &[-1., 1., -0.5, 0.5, f32::NAN, f32::INFINITY],
        )
        .unwrap();
    assert_eq!(stats.encodes, 2);
    assert_eq!(stats.encoded_bytes, 24);
    let x = block(&mut f, a);
    assert_eq!(x.frames, 1000..1003);
    assert_eq!(
        x.bytes,
        [0x80, 0, 0x7f, 0xff, 0xc0, 0, 0x40, 0, 0, 0, 0x7f, 0xff]
    );
    let ptr = x.bytes.as_ptr();
    assert_eq!(block(&mut f, b).bytes.as_ptr(), ptr);
    assert_eq!(
        block(&mut f, c).bytes,
        [0x7f, 0xff, 0x80, 0, 0x40, 0, 0xc0, 0, 0x7f, 0xff, 0, 0]
    );
    assert!(matches!(f.next(a), Ok(Read::Empty)));
}

#[test]
fn stalled_reader_resyncs_at_live_head_without_interrupting_a_healthy_reader() {
    let mut f = setup(20, 2, 3);
    let slow = f.join(SCOPE, stereo()).unwrap();
    let fast = f.join(SCOPE, stereo()).unwrap();
    for start in 20..23 {
        assert_eq!(
            f.publish(f.producer(), start, &[0., 0.]).unwrap().encodes,
            1
        );
        assert_eq!(block(&mut f, fast).frames, start..start + 1);
    }
    assert!(matches!(
        f.next(slow),
        Ok(Read::Resync {
            expected: 20,
            live: 23
        })
    ));
    let late = f.join(SCOPE, stereo()).unwrap();
    assert!(matches!(f.next(late), Ok(Read::Empty)));
    assert_eq!(
        f.rejoin(
            Scope {
                permission: Permission(10),
                ..SCOPE
            },
            slow
        ),
        Err(Error::Scope)
    );
    let rejoin = f.rejoin(SCOPE, slow).unwrap();
    assert_eq!(f.next(slow).unwrap_err(), Error::StaleSubscription);
    assert!(matches!(f.next(rejoin), Ok(Read::Empty)));
    f.publish(f.producer(), 23, &[0., 0.]).unwrap();
    for sub in [rejoin, late, fast] {
        assert_eq!(block(&mut f, sub).frames, 23..24);
    }
}

#[test]
fn domain_grant_and_producer_lifetime_fail_closed() {
    let mut f = setup(0, 2, 2);
    let mut other = setup(0, 2, 2);
    let sub = f.join(SCOPE, stereo()).unwrap();
    assert_eq!(
        f.join(
            Scope {
                domain: Domain(4),
                ..SCOPE
            },
            stereo()
        ),
        Err(Error::Scope)
    );
    assert_eq!(
        f.join(
            Scope {
                permission: Permission(10),
                ..SCOPE
            },
            stereo()
        ),
        Err(Error::Scope)
    );
    assert_eq!(
        f.join(SCOPE, Profile::l16(&[0]).unwrap()),
        Err(Error::UnknownProfile)
    );
    assert_eq!(other.next(sub).unwrap_err(), Error::StaleSubscription);
    assert_eq!(
        f.publish(other.producer(), 0, &[0., 0.]),
        Err(Error::Producer)
    );
    assert_eq!(f.publish(f.producer(), 1, &[0., 0.]), Err(Error::Frame));
    assert_eq!(f.publish(f.producer(), 0, &[0.]), Err(Error::Block));
    assert_eq!(f.head(), 0);
    assert!(matches!(f.next(sub), Ok(Read::Empty)));
    f.publish(f.producer(), 0, &[0., 0.]).unwrap();
    f.cancel();
    assert_eq!(f.next(sub).unwrap_err(), Error::Closed);
    assert_eq!(f.join(SCOPE, stereo()), Err(Error::Closed));
    assert_eq!(f.publish(f.producer(), 1, &[0., 0.]), Err(Error::Closed));
}

#[test]
fn drain_tracks_a_fixed_cutoff_and_finish_keeps_only_already_queued_blocks() {
    let mut f = setup(2, 2, 2);
    let quitting = f.join(SCOPE, stereo()).unwrap();
    let staying = f.join(SCOPE, stereo()).unwrap();
    assert_eq!(f.join(SCOPE, stereo()), Err(Error::Capacity));
    f.publish(f.producer(), 2, &[0., 0.]).unwrap();
    f.drain(quitting).unwrap();
    f.publish(f.producer(), 3, &[0., 0.]).unwrap();
    f.finish();
    assert_eq!(f.join(SCOPE, stereo()), Err(Error::Closed));
    assert_eq!(f.publish(f.producer(), 4, &[0., 0.]), Err(Error::Closed));
    assert_eq!(block(&mut f, quitting).frames, 2..3);
    assert!(matches!(f.next(quitting), Ok(Read::Drained)));
    assert_eq!(f.next(quitting).unwrap_err(), Error::StaleSubscription);
    assert_eq!(block(&mut f, staying).frames, 2..3);
    assert_eq!(block(&mut f, staying).frames, 3..4);
    assert!(matches!(f.next(staying), Ok(Read::Drained)));
    assert_eq!(f.subscribers(), 0);
}

#[test]
fn drops_stop_unused_encodes_and_cancel_takes_priority_over_drain() {
    let mut f = setup(0, 1, 2);
    let healthy = f.join(SCOPE, stereo()).unwrap();
    let lost = f.join(SCOPE, swapped()).unwrap();
    assert_eq!(f.rejoin(SCOPE, healthy), Err(Error::NotStalled));
    assert_eq!(f.publish(f.producer(), 0, &[0., 0.]).unwrap().encodes, 2);
    block(&mut f, healthy);
    let stats = f.publish(f.producer(), 1, &[0., 0.]).unwrap();
    assert_eq!(stats.encodes, 1);
    assert_eq!(stats.dropped_subscribers, 1);
    assert_eq!(f.publish(f.producer(), 2, &[0., 0.]).unwrap().encodes, 0);
    f.drain(healthy).unwrap();
    assert!(matches!(
        f.next(healthy),
        Ok(Read::Resync {
            expected: 1,
            live: 3
        })
    ));
    assert_eq!(f.next(healthy).unwrap_err(), Error::StaleSubscription);
    f.disconnect(lost).unwrap();
    let replacement = f.join(SCOPE, swapped()).unwrap();
    assert_eq!(f.disconnect(lost), Err(Error::StaleSubscription));
    f.publish(f.producer(), 3, &[0., 0.]).unwrap();
    f.finish();
    f.cancel();
    f.finish();
    assert_eq!(f.next(replacement).unwrap_err(), Error::Closed);
}

#[test]
fn preflight_counts_reader_work_and_profile_storage_separately() {
    let one = Fanout::preflight(&config(2, 1), &[stereo()]).unwrap();
    let two = Fanout::preflight(&config(2, 2), &[stereo()]).unwrap();
    let many = Fanout::preflight(&config(2, MAX_SUBSCRIBERS), &[stereo()]).unwrap();
    assert_eq!(one.reader_slots_per_publish, 1);
    assert_eq!(two.reader_slots_per_publish, 2);
    assert_eq!(many.reader_slots_per_publish, MAX_SUBSCRIBERS);
    let per_reader = two.logical_metadata_bytes - one.logical_metadata_bytes;
    assert!(per_reader > 0);
    assert_eq!(
        many.logical_metadata_bytes,
        one.logical_metadata_bytes + per_reader * (MAX_SUBSCRIBERS - 1)
    );
    assert_eq!(one.retained_pcm_bytes, 32);
    assert_eq!(two.retained_pcm_bytes, one.retained_pcm_bytes);
    assert_eq!(many.retained_pcm_bytes, one.retained_pcm_bytes);

    let profiles = [stereo(), Profile::l16(&[0]).unwrap()];
    let distinct = Fanout::preflight(&config(2, 2), &profiles).unwrap();
    assert_eq!(
        distinct.reader_slots_per_publish,
        two.reader_slots_per_publish
    );
    assert!(distinct.logical_metadata_bytes > two.logical_metadata_bytes);
    assert_eq!(distinct.retained_pcm_bytes, 48);
    let fanout = Fanout::new(config(2, 2), 0, &profiles).unwrap();
    assert_eq!(fanout.payload_capacity_bytes(), distinct.retained_pcm_bytes);
}

#[test]
fn validates_profile_and_budget_bounds_and_does_not_wrap_the_timeline() {
    assert_eq!(Profile::l16(&[]), Err(Error::Profile));
    assert_eq!(Profile::l16(&[MAX_SUBSCRIBERS as u8]), Err(Error::Profile));
    let too_much: [_; MAX_PROFILES] = std::array::from_fn(|i| {
        Profile::l16(&[0, 1, 2, 3, 4, 5, (i / 8) as u8, (i % 8) as u8]).unwrap()
    });
    let oversized_pcm = Config {
        format: Format {
            channels: 8,
            ..config(2, 1).format
        },
        max_frames: 1024,
        history_blocks: MAX_HISTORY_BLOCKS,
        ..config(2, 1)
    };
    for (cfg, profiles, error) in [
        (
            config(2, 1),
            &[stereo(), stereo()][..],
            Error::DuplicateProfile,
        ),
        (
            config(2, 1),
            &[Profile::l16(&[2]).unwrap()][..],
            Error::Profile,
        ),
        (config(2, 1), &[][..], Error::Capacity),
        (
            config(2, MAX_SUBSCRIBERS + 1),
            &[stereo()][..],
            Error::Capacity,
        ),
        (oversized_pcm, &too_much[..], Error::Capacity),
    ] {
        assert_eq!(Fanout::preflight(&cfg, profiles), Err(error));
        assert_eq!(Fanout::new(cfg, 0, profiles).err(), Some(error));
    }
    let mut f = Fanout::new(config(2, 1), u64::MAX - 1, &[stereo()]).unwrap();
    let sub = f.join(SCOPE, stereo()).unwrap();
    assert_eq!(
        f.publish(f.producer(), u64::MAX - 1, &[1.; 4]),
        Err(Error::Frame)
    );
    f.publish(f.producer(), u64::MAX - 1, &[0.; 2]).unwrap();
    assert_eq!(block(&mut f, sub).frames, u64::MAX - 1..u64::MAX);
    assert_eq!(
        f.publish(f.producer(), u64::MAX, &[1.; 2]),
        Err(Error::Frame)
    );
}

#[test]
fn overlapping_fades_pack_the_final_mix_for_both_readers_without_playback_credit() {
    use cassist_engine::{
        announcement::{Limits, Mixer},
        Config as ProgrammeConfig, Input, Programme,
    };

    let mut programme = Programme::new(
        ProgrammeConfig {
            sample_rate: 48_000.try_into().unwrap(),
            channels: 2.try_into().unwrap(),
            max_block_frames: 4.try_into().unwrap(),
            history_blocks: 2.try_into().unwrap(),
            max_receivers: 1.try_into().unwrap(),
        },
        100,
    )
    .unwrap();
    let cohort = programme.arm(1.try_into().unwrap()).unwrap();
    let epoch = programme.select(50).unwrap();
    let mut mixer = Mixer::new(Limits {
        channels: 2.try_into().unwrap(),
        max_block_frames: 4.try_into().unwrap(),
        max_announcements: 2.try_into().unwrap(),
        max_clip_frames: 4.try_into().unwrap(),
        attack_frames: 2.try_into().unwrap(),
        release_frames: 4.try_into().unwrap(),
    })
    .unwrap();
    let live = mixer.begin_live(programme.head()).unwrap();
    let mut f = setup(programme.head(), 2, 2);
    let fast = f.join(SCOPE, stereo()).unwrap();
    let slow = f.join(SCOPE, stereo()).unwrap();
    let first = mixer.announce(live, 0.5, &[0.125; 4]).unwrap();
    mixer.announce(live, 0.0, &[0.25; 4]).unwrap();
    let mut pcm = [0.0; 4];
    let range = programme
        .render(
            Some(Input {
                epoch,
                start_frame: 50,
                samples: &[0.5; 4],
            }),
            &mut pcm,
        )
        .unwrap();
    mixer.mix(live, range.clone(), &mut pcm).unwrap();
    // The two attack frames duck the base to 0.5 and then 0.0;
    // both overlays contribute 0.375 independently of that envelope.
    assert_eq!(pcm, [0.625, 0.625, 0.375, 0.375]);
    assert_eq!(
        f.publish(f.producer(), range.start, &pcm).unwrap().encodes,
        1
    );
    for sub in [fast, slow] {
        let payload = block(&mut f, sub);
        assert_eq!(payload.frames, range);
        assert_eq!(payload.bytes, [0x50, 0, 0x50, 0, 0x30, 0, 0x30, 0]);
    }
    assert!(programme.checkpoint().is_none());
    assert!(programme.presented_through().is_none());
    assert_eq!(
        mixer.cancel(live, first),
        Err(cassist_engine::announcement::Error::StaleAnnouncement)
    );
    programme.presented(cohort, 0, range).unwrap();
    assert_eq!(programme.checkpoint().unwrap().confirmed_frames, 2);
}

#[test]
fn bounded_soak_with_staggered_readers_variable_blocks_and_reconfiguration() {
    let mut f = setup(0, 3, MAX_SUBSCRIBERS);
    let reserved = f.payload_capacity_bytes();
    assert_eq!(reserved, 2 * 4 * 2 * 2 * 3);
    let fast = f.join(SCOPE, stereo()).unwrap();
    let mut slow = f.join(SCOPE, swapped()).unwrap();
    let mut moderate = f.join(SCOPE, stereo()).unwrap();
    for i in 0..50_000 {
        let count = i % 4 + 1;
        let head = f.head();
        let end = head + count as u64;
        let pcm = [0.0, 1.0, 0.25, -0.25, 0.5, -0.5, -1.0, 0.0];
        let stats = f.publish(f.producer(), head, &pcm[..count * 2]).unwrap();
        assert!(stats.max_queue_blocks <= 3);
        assert_eq!(stats.encodes, usize::from(i % 7 < 3) + 1);
        assert_eq!(stats.dropped_subscribers, usize::from(i % 7 == 3));
        let fast_block = block(&mut f, fast);
        assert_eq!(fast_block.frames, head..end);
        assert_eq!(fast_block.bytes.len(), count * 4);
        match i % 3 {
            0 | 1 => (),
            _ => {
                let first = block(&mut f, moderate).frames;
                let second = block(&mut f, moderate).frames;
                let third = block(&mut f, moderate).frames;
                assert_eq!(
                    (first.end, second.end, third.end),
                    (second.start, third.start, end)
                );
            }
        }
        if i % 7 == 6 {
            assert!(matches!(f.next(slow), Ok(Read::Resync { live, .. }) if live == end));
            slow = f.rejoin(SCOPE, slow).unwrap();
        }
        if i % 15 == 14 {
            f.drain(moderate).unwrap();
            assert!(matches!(f.next(moderate), Ok(Read::Drained)));
            moderate = f.join(SCOPE, stereo()).unwrap();
        }
        assert_eq!(f.payload_capacity_bytes(), reserved);
    }
    f.finish();
    assert!(matches!(f.next(fast), Ok(Read::Drained)));
    f.cancel();
    let mut replacement = setup(f.head(), 3, 2);
    assert_eq!(
        replacement.publish(f.producer(), f.head(), &[0., 0.]),
        Err(Error::Producer)
    );
    assert_eq!(
        replacement.next(slow).unwrap_err(),
        Error::StaleSubscription
    );
}
