use cassist_engine::{
    fanout::{Profile, Read, Scope},
    processing::{Domain, Permission},
    session::{
        output::{Error, OutputLimits, SessionOutput},
        End, Limits, State,
    },
    Config, Input, Tracking,
};
use std::num::{NonZeroU32, NonZeroUsize};

fn u(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}
fn n(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

fn output(history: usize, maps: &[&[u8]]) -> SessionOutput {
    let profiles: Vec<_> = maps.iter().map(|map| Profile::l16(map).unwrap()).collect();
    SessionOutput::new(
        Limits {
            programme: Config {
                sample_rate: u(48_000),
                channels: n(2),
                max_block_frames: n(8),
                history_blocks: n(8),
                max_receivers: n(4),
            },
            max_fade_frames: u(8),
            recovery_frames: u(2),
            max_announcements: n(2),
            max_clip_frames: n(8),
            attack_frames: u(1),
            release_frames: u(2),
        },
        OutputLimits {
            scope: Scope {
                domain: Domain(1),
                permission: Permission(2),
            },
            history_blocks: n(history),
        },
        10,
        &profiles,
    )
    .unwrap()
}

#[test]
fn exact_timer_prefix_is_shared_and_queue_drain_is_not_presentation() {
    let mut sink = output(4, &[&[0, 1], &[0, 1], &[1]]);
    let owner = sink.id();
    let endpoints: Vec<_> = (0..3).map(|i| sink.endpoint(i).unwrap()).collect();
    let epoch = sink.select(owner, 20).unwrap();
    sink.schedule(owner, 13, u(3), None).unwrap();
    let mut pcm = [99.; 8];
    let rendered = sink
        .render(
            owner,
            10,
            Some(Input {
                epoch,
                start_frame: 20,
                samples: &[0.5; 8],
            }),
            [None, None],
            &mut pcm,
        )
        .unwrap();
    assert_eq!(rendered.rendered.frames, 10..13);
    assert_eq!(rendered.rendered.primary_frames, 3);
    assert_eq!(rendered.published.encodes, 2);
    assert_eq!(rendered.published.encoded_bytes, 18);
    assert_eq!(sink.state(), State::Draining { through: 13 });
    assert_eq!(
        sink.presented(owner, endpoints[0], 10..13),
        Err(Error::Undelivered)
    );
    for (i, endpoint) in endpoints.iter().copied().enumerate() {
        let Read::Block(block) = sink.next(owner, endpoint).unwrap() else {
            panic!("missing timer tail")
        };
        assert_eq!(block.frames, 10..13);
        // Gains 1, 2/3 and 1/3 applied to 0.5 yield L16 words 16384, 10923 and 5461.
        let expected: &[u8] = if i < 2 {
            &[
                0x40, 0, 0x40, 0, 0x2a, 0xab, 0x2a, 0xab, 0x15, 0x55, 0x15, 0x55,
            ]
        } else {
            &[0x40, 0, 0x2a, 0xab, 0x15, 0x55]
        };
        assert_eq!(block.bytes, expected, "receiver {i}");
        assert!(matches!(sink.next(owner, endpoint), Ok(Read::Drained)));
    }
    assert_eq!(sink.subscribers(), 0);
    assert_eq!(sink.checkpoint(), None);
    for endpoint in endpoints.iter().copied().take(2) {
        sink.presented(owner, endpoint, 10..13).unwrap();
        assert_eq!(sink.checkpoint(), None);
    }
    sink.presented(owner, endpoints[2], 10..13).unwrap();
    assert_eq!(sink.checkpoint().unwrap().next_source_frame, 23);
    assert_eq!(sink.state(), State::Ended(End::TimerPresented));
}

#[test]
fn cancelling_an_active_fade_restores_both_shared_outputs_past_the_deadline() {
    let mut sink = output(4, &[&[0, 1], &[0, 1]]);
    let owner = sink.id();
    let endpoints = [sink.endpoint(0).unwrap(), sink.endpoint(1).unwrap()];
    let epoch = sink.select(owner, 20).unwrap();
    let timer = sink.schedule(owner, 14, u(4), None).unwrap();
    for start in [10, 13] {
        if start == 13 {
            sink.cancel_timer(owner, timer).unwrap();
        }
        let block = sink
            .render(
                owner,
                start,
                Some(Input {
                    epoch,
                    start_frame: start + 10,
                    samples: &[0.5; 6],
                }),
                [None, None],
                &mut [0.; 6],
            )
            .unwrap();
        assert_eq!(block.rendered.frames, start..start + 3);
        assert_eq!(block.published.encodes, 1);
        assert_eq!(sink.state(), State::Live);
    }
    // Leave the first block queued across cancellation. At frame 13 the gain
    // is 1/4; two recovery frames bring it through 5/8 to unity at frame 15.
    for endpoint in endpoints {
        for (start, words) in [
            (10, [0x4000_u16, 0x3000, 0x2000]),
            (13, [0x1000, 0x2800, 0x4000]),
        ] {
            let Read::Block(block) = sink.next(owner, endpoint).unwrap() else {
                panic!("missing block at {start}")
            };
            assert_eq!(block.frames, start..start + 3);
            let (frames, remainder) = block.bytes.as_chunks::<4>();
            assert!(remainder.is_empty());
            assert_eq!(frames.len(), words.len());
            for (&stereo, word) in frames.iter().zip(words) {
                let [hi, lo] = word.to_be_bytes();
                assert_eq!(stereo, [hi, lo, hi, lo]);
            }
        }
    }
    assert_eq!(sink.subscribers(), 2);
    assert_eq!(sink.state(), State::Live);
}

#[test]
fn overrun_fences_roster_until_reset_even_if_fast_sink_consumes() {
    let mut sink = output(1, &[&[0, 1], &[0, 1]]);
    let owner = sink.id();
    let fast = sink.endpoint(0).unwrap();
    let slow = sink.endpoint(1).unwrap();
    let epoch = sink.select(owner, 20).unwrap();
    for i in 0..2 {
        let result = sink
            .render(
                owner,
                10 + i,
                Some(Input {
                    epoch,
                    start_frame: 20 + i,
                    samples: &[0.5; 2],
                }),
                [None, None],
                &mut [0.; 2],
            )
            .unwrap();
        assert_eq!(result.published.dropped_subscribers, i as usize);
        assert!(matches!(sink.next(owner, fast), Ok(Read::Block(_))));
    }
    assert_eq!(sink.tracking(), Tracking::Suspended);
    assert_eq!(sink.presented(owner, fast, 10..12), Err(Error::NoCohort));
    assert!(matches!(
        sink.next(owner, slow),
        Ok(Read::Resync {
            expected: 10,
            live: 12
        })
    ));
    assert_eq!(sink.checkpoint(), None);
    sink.reset_receivers(owner).unwrap();
    let next_fast = sink.endpoint(0).unwrap();
    let next_slow = sink.endpoint(1).unwrap();
    assert_ne!(next_fast, fast);
    assert!(matches!(sink.next(owner, slow), Err(Error::StaleEndpoint)));
    assert_eq!(
        sink.presented(owner, fast, 10..11),
        Err(Error::StaleEndpoint)
    );
    sink.render(
        owner,
        12,
        Some(Input {
            epoch,
            start_frame: 22,
            samples: &[0.5; 2],
        }),
        [None, None],
        &mut [0.; 2],
    )
    .unwrap();
    for endpoint in [next_fast, next_slow] {
        assert!(matches!(sink.next(owner, endpoint), Ok(Read::Block(_))));
        sink.presented(owner, endpoint, 12..13).unwrap();
    }
    assert_eq!(sink.checkpoint().unwrap().confirmed_frames, 1);
    assert_eq!(sink.checkpoint().unwrap().next_source_frame, 23);
}

#[test]
fn zero_prefix_seals_without_publishing_and_owner_fences_abandon() {
    let mut sink = output(4, &[&[0, 1]]);
    let owner = sink.id();
    let foreign = output(4, &[&[0, 1]]).id();
    let endpoint = sink.endpoint(0).unwrap();
    let ambience = cassist_engine::sleep_timer::LocalAmbience::from_approved_input(owner).unwrap();
    sink.schedule(owner, 12, u(2), Some(ambience)).unwrap();
    sink.render(
        owner,
        10,
        None,
        [Some(ambience.block(10, &[0.5; 4])), None],
        &mut [0.; 4],
    )
    .unwrap();
    assert_eq!(
        sink.render(owner, 10, None, [None, None], &mut [0.; 4])
            .unwrap_err(),
        Error::UnexpectedFrame
    );
    let zero = sink
        .render(owner, 12, None, [None, None], &mut [0.; 4])
        .unwrap();
    assert_eq!(zero.rendered.frames, 12..12);
    assert_eq!(zero.published.encodes, 0);
    assert_eq!(sink.head(), 12);
    assert_eq!(sink.abandon_drain(foreign), Err(Error::WrongOwner));
    assert!(matches!(sink.next(owner, endpoint), Ok(Read::Block(_))));
    assert!(matches!(sink.next(owner, endpoint), Ok(Read::Drained)));
    sink.delivery_failed(owner, endpoint).unwrap();
    assert_eq!(sink.state(), State::Ended(End::TimerUnconfirmed));
    assert!(matches!(
        sink.next(owner, endpoint),
        Err(Error::Fanout(cassist_engine::fanout::Error::Closed))
    ));
    assert_eq!(sink.checkpoint(), None);
}

#[test]
fn history_loss_still_allows_healthy_fade_queue_to_drain_or_be_revoked() {
    let profile = Profile::l16(&[0]).unwrap();
    let mut sink = SessionOutput::new(
        Limits {
            programme: Config {
                sample_rate: u(48_000),
                channels: n(1),
                max_block_frames: n(8),
                history_blocks: n(1),
                max_receivers: n(1),
            },
            max_fade_frames: u(8),
            recovery_frames: u(2),
            max_announcements: n(1),
            max_clip_frames: n(8),
            attack_frames: u(1),
            release_frames: u(2),
        },
        OutputLimits {
            scope: Scope {
                domain: Domain(1),
                permission: Permission(2),
            },
            history_blocks: n(4),
        },
        0,
        &[profile],
    )
    .unwrap();
    let owner = sink.id();
    let endpoint = sink.endpoint(0).unwrap();
    sink.schedule(owner, 4, u(4), None).unwrap();
    for start in [0, 2] {
        sink.render(owner, start, None, [None, None], &mut [0.; 2])
            .unwrap();
    }
    assert_eq!(sink.state(), State::Ended(End::TimerUnconfirmed));
    assert_eq!(sink.subscribers(), 1);
    let Read::Block(block) = sink.next(owner, endpoint).unwrap() else {
        panic!("healthy queued prefix missing");
    };
    assert_eq!(block.frames, 0..2);
    assert_eq!(sink.presented(owner, endpoint, 0..2), Err(Error::NoCohort));
    sink.abandon_drain(owner).unwrap();
    assert_eq!(sink.subscribers(), 0);
    assert!(matches!(
        sink.next(owner, endpoint),
        Err(Error::Fanout(cassist_engine::fanout::Error::Closed))
    ));
}

#[test]
fn stale_owner_and_old_epochs_cannot_publish_or_revoke() {
    let mut sink = output(4, &[&[0, 1]]);
    let owner = sink.id();
    let foreign = output(4, &[&[0, 1]]).id();
    let endpoint = sink.endpoint(0).unwrap();
    let old = sink.select(owner, 20).unwrap();
    let epoch = sink.select(owner, 30).unwrap();
    let mut pcm = [99.; 2];
    assert_eq!(
        sink.render(
            owner,
            10,
            Some(Input {
                epoch: old,
                start_frame: 20,
                samples: &[0.5; 2]
            }),
            [None, None],
            &mut pcm
        )
        .unwrap_err(),
        Error::Session(cassist_engine::session::Error::Programme(
            cassist_engine::Error::StaleContent
        ))
    );
    assert_eq!(sink.head(), 10);
    assert_eq!(pcm, [99.; 2]);
    assert_eq!(sink.stop(foreign), Err(Error::WrongOwner));
    assert!(matches!(sink.next(owner, endpoint), Ok(Read::Empty)));
    sink.render(
        owner,
        10,
        Some(Input {
            epoch,
            start_frame: 30,
            samples: &[0.5; 2],
        }),
        [None, None],
        &mut pcm,
    )
    .unwrap();
    sink.stop(owner).unwrap();
    assert_eq!(sink.subscribers(), 0);
    assert!(matches!(
        sink.next(owner, endpoint),
        Err(Error::Fanout(cassist_engine::fanout::Error::Closed))
    ));
    assert_eq!(sink.checkpoint(), None);
    assert_eq!(sink.state(), State::Ended(End::Stopped));
}
