use cassist_engine::{Checkpoint, Config, Error, Input, Programme, Tracking};

#[test]
fn staggered_observations_advance_only_when_the_last_tied_receiver_moves() {
    let mut programme = Programme::new(config(4, 3), 100).unwrap();
    let cohort = programme.arm(3.try_into().unwrap()).unwrap();
    let mut output = [1.0; 8];
    programme.render(None, &mut output).unwrap();
    programme.render(None, &mut output).unwrap();
    for (receiver, start, end, common) in [
        (2, 100, 108, None),
        (1, 100, 102, None),
        (0, 100, 102, Some(102)),
        (1, 102, 106, Some(102)),
        (1, 100, 106, Some(102)), // duplicate must not decrement the tie count
        (0, 102, 108, Some(106)),
        (1, 106, 108, Some(108)),
    ] {
        programme.presented(cohort, receiver, start..end).unwrap();
        assert_eq!(programme.presented_through(), common);
        assert_eq!(
            programme.checkpoint(),
            None,
            "automatic silence is not content"
        );
    }
}

fn config(history: usize, receivers: usize) -> Config {
    Config {
        sample_rate: 48_000.try_into().unwrap(),
        channels: 2.try_into().unwrap(),
        max_block_frames: 4.try_into().unwrap(),
        history_blocks: history.try_into().unwrap(),
        max_receivers: receivers.try_into().unwrap(),
    }
}

#[test]
fn actual_presentation_is_intersection_not_render_or_fastest_sink() {
    let mut programme = Programme::new(config(8, 2), 0).unwrap();
    let epoch = programme.select(100).unwrap();
    let cohort = programme.arm(2.try_into().unwrap()).unwrap();
    let samples = [0.25; 8];
    let mut output = [0.0; 8];
    assert_eq!(
        programme.render(
            Some(Input {
                epoch,
                start_frame: 100,
                samples: &samples
            }),
            &mut output
        ),
        Ok(0..4)
    );
    assert_eq!(output, samples);
    assert_eq!(programme.checkpoint(), None);
    programme.presented(cohort, 0, 0..4).unwrap();
    assert_eq!(programme.checkpoint(), None);
    assert_eq!(
        programme.presented(cohort, 1, 1..2),
        Err(Error::PresentationGap)
    );
    programme.presented(cohort, 1, 0..2).unwrap();
    assert_eq!(
        programme.checkpoint(),
        Some(Checkpoint {
            epoch,
            next_source_frame: 102,
            confirmed_frames: 2
        })
    );
    programme.presented(cohort, 1, 0..4).unwrap();
    programme.presented(cohort, 1, 2..4).unwrap();
    assert_eq!(
        programme.checkpoint(),
        Some(Checkpoint {
            epoch,
            next_source_frame: 104,
            confirmed_frames: 4
        })
    );
}

#[test]
fn stall_and_seek_preserve_presentation_and_do_not_credit_silence_or_old_sources() {
    let mut programme = Programme::new(config(8, 2), 20).unwrap();
    let cohort = programme.arm(2.try_into().unwrap()).unwrap();
    let old = programme.select(300).unwrap();
    let mut output = [0.; 4];
    let samples = [0.25; 4];
    assert_eq!(
        programme.render(
            Some(Input {
                epoch: old,
                start_frame: 300,
                samples: &samples
            }),
            &mut output
        ),
        Ok(20..22)
    );
    assert_eq!(programme.render(None, &mut output), Ok(22..24));
    assert_eq!(output, [0.; 4]);
    programme.presented(cohort, 1, 20..23).unwrap();
    programme.presented(cohort, 0, 20..23).unwrap();
    assert_eq!(
        programme.checkpoint(),
        Some(Checkpoint {
            epoch: old,
            next_source_frame: 302,
            confirmed_frames: 2
        })
    );
    assert_eq!(
        programme.render(
            Some(Input {
                epoch: old,
                start_frame: 302,
                samples: &samples
            }),
            &mut output
        ),
        Ok(24..26)
    );
    let epoch = programme.select(12).unwrap();
    assert_eq!(programme.checkpoint(), None);
    assert_eq!(
        programme.render(
            Some(Input {
                epoch: old,
                start_frame: 304,
                samples: &samples
            }),
            &mut output
        ),
        Err(Error::StaleContent)
    );
    assert_eq!(
        programme.render(
            Some(Input {
                epoch,
                start_frame: 13,
                samples: &samples
            }),
            &mut output
        ),
        Err(Error::UnexpectedContentFrame)
    );
    assert_eq!(programme.head(), 26);
    assert_eq!(
        programme.render(
            Some(Input {
                epoch,
                start_frame: 12,
                samples: &samples
            }),
            &mut output
        ),
        Ok(26..28)
    );
    programme.presented(cohort, 0, 23..28).unwrap();
    programme.presented(cohort, 1, 23..26).unwrap();
    assert_eq!(programme.checkpoint(), None);
    programme.presented(cohort, 1, 26..27).unwrap();
    assert_eq!(
        programme.checkpoint(),
        Some(Checkpoint {
            epoch,
            next_source_frame: 13,
            confirmed_frames: 1
        })
    );
}

#[test]
fn bounded_history_never_lets_a_lost_sink_hold_render_or_inflate_progress() {
    let mut programme = Programme::new(config(2, 2), 0).unwrap();
    let epoch = programme.select(0).unwrap();
    let cohort = programme.arm(2.try_into().unwrap()).unwrap();
    let mut output = [0.; 2];
    let samples = [0.25; 2];
    for frame in 0..3 {
        assert_eq!(
            programme.render(
                Some(Input {
                    epoch,
                    start_frame: frame,
                    samples: &samples
                }),
                &mut output
            ),
            Ok(frame..frame + 1)
        );
        programme
            .presented(cohort, 0, frame..frame + 1)
            .unwrap_or_else(|err| assert_eq!(err, Error::StaleCohort));
    }
    assert_eq!(programme.tracking(), Tracking::HistoryLost);
    assert_eq!(
        programme.presented(cohort, 1, 0..3),
        Err(Error::StaleCohort)
    );
    assert_eq!(programme.checkpoint(), None);
    let rejoined = programme.arm(2.try_into().unwrap()).unwrap();
    assert_ne!(cohort, rejoined);
    programme
        .render(
            Some(Input {
                epoch,
                start_frame: 3,
                samples: &samples,
            }),
            &mut output,
        )
        .unwrap();
    assert_eq!(
        programme.presented(rejoined, 1, 0..4),
        Err(Error::InvalidPresentation)
    );
    assert_eq!(
        programme.presented(rejoined, 2, 3..4),
        Err(Error::InvalidReceiver)
    );
    assert_eq!(
        programme.presented(rejoined, 0, 3..5),
        Err(Error::InvalidPresentation)
    );
    programme.presented(rejoined, 0, 3..4).unwrap();
    assert_eq!(programme.checkpoint(), None);
    programme.presented(rejoined, 1, 3..4).unwrap();
    assert_eq!(
        programme.checkpoint(),
        Some(Checkpoint {
            epoch,
            next_source_frame: 4,
            confirmed_frames: 1
        })
    );
    programme.suspend(rejoined).unwrap();
    assert_eq!(programme.tracking(), Tracking::Suspended);
    assert_eq!(
        programme.presented(rejoined, 0, 3..4),
        Err(Error::StaleCohort)
    );
    assert_eq!(programme.checkpoint().unwrap().confirmed_frames, 1);
}

#[test]
fn replacing_an_active_roster_does_not_credit_abandoned_frames() {
    let mut programme = Programme::new(config(8, 2), 0).unwrap();
    let epoch = programme.select(0).unwrap();
    let old = programme.arm(2.try_into().unwrap()).unwrap();
    let first = programme
        .render(
            Some(Input {
                epoch,
                start_frame: 0,
                samples: &[0.25; 4],
            }),
            &mut [0.; 4],
        )
        .unwrap();
    assert_eq!(first, 0..2);
    programme.presented(old, 0, first).unwrap();
    programme.presented(old, 1, 0..1).unwrap();
    assert_eq!(programme.presented_through(), Some(1));
    let confirmed = Some(Checkpoint {
        epoch,
        next_source_frame: 1,
        confirmed_frames: 1,
    });
    assert_eq!(programme.checkpoint(), confirmed);

    let new = programme.arm(1.try_into().unwrap()).unwrap();
    assert_eq!(programme.head(), 2);
    assert_eq!(programme.presented_through(), None);
    assert_eq!(programme.suspend(old), Err(Error::StaleCohort));
    assert_eq!(programme.presented(old, 1, 1..2), Err(Error::StaleCohort));
    let next = programme
        .render(
            Some(Input {
                epoch,
                start_frame: 2,
                samples: &[0.25; 2],
            }),
            &mut [0.; 2],
        )
        .unwrap();
    assert_eq!(next, 2..3);
    assert_eq!(
        programme.presented(new, 0, 1..3),
        Err(Error::InvalidPresentation)
    );
    assert_eq!(programme.checkpoint(), confirmed);
    programme.presented(new, 0, next).unwrap();
    assert_eq!(programme.presented_through(), Some(3));
    assert_eq!(
        programme.checkpoint(),
        Some(Checkpoint {
            epoch,
            next_source_frame: 3,
            confirmed_frames: 2,
        })
    );
}

#[test]
fn crosses_wire_wrap_without_wrap_of_programme_and_fails_closed_at_u64_limit() {
    let mut programme = Programme::new(config(2, 1), u64::from(u32::MAX) - 1).unwrap();
    let mut output = [1.; 8];
    assert_eq!(
        programme.render(None, &mut output),
        Ok(4_294_967_294..4_294_967_298)
    );
    assert_eq!(output, [0.; 8]);
    let mut programme = Programme::new(config(2, 1), u64::MAX - 2).unwrap();
    let epoch = programme.select(u64::MAX - 1).unwrap();
    output.fill(1.);
    assert_eq!(
        programme.render(None, &mut output),
        Err(Error::FrameOverflow)
    );
    assert_eq!(
        programme.render(
            Some(Input {
                epoch,
                start_frame: u64::MAX - 1,
                samples: &[0.; 4]
            }),
            &mut output[..4]
        ),
        Err(Error::FrameOverflow)
    );
    assert_eq!(programme.head(), u64::MAX - 2);
    assert_eq!(output, [1.; 8]);
    assert_eq!(
        programme.render(None, &mut output[..4]),
        Ok(u64::MAX - 2..u64::MAX)
    );
    assert_eq!(
        programme.render(None, &mut output[..2]),
        Err(Error::FrameOverflow)
    );
}

#[test]
fn invalid_lengths_and_foreign_tokens_never_mutate_playout() {
    let mut programme = Programme::new(config(2, 1), 0).unwrap();
    let mut other = Programme::new(config(2, 1), 0).unwrap();
    let stale = other.select(0).unwrap();
    let foreign = other.arm(1.try_into().unwrap()).unwrap();
    let epoch = programme.select(0).unwrap();
    let cohort = programme.arm(1.try_into().unwrap()).unwrap();
    let mut output = [1.; 10];
    assert_eq!(
        programme.arm(2.try_into().unwrap()),
        Err(Error::InvalidReceiverCount)
    );
    assert_eq!(programme.render(None, &mut []), Err(Error::InvalidBlock));
    assert_eq!(
        programme.render(None, &mut output),
        Err(Error::InvalidBlock)
    );
    assert_eq!(
        programme.render(None, &mut output[..3]),
        Err(Error::InvalidBlock)
    );
    assert_eq!(
        programme.render(
            Some(Input {
                epoch,
                start_frame: 0,
                samples: &[0.; 4]
            }),
            &mut output[..2]
        ),
        Err(Error::InvalidBlock)
    );
    assert_eq!(
        programme.render(
            Some(Input {
                epoch: stale,
                start_frame: 0,
                samples: &[0.; 2]
            }),
            &mut output[..2]
        ),
        Err(Error::StaleContent)
    );
    assert_eq!(output, [1.; 10]);
    assert_eq!(programme.head(), 0);
    programme
        .render(
            Some(Input {
                epoch,
                start_frame: 0,
                samples: &[0.; 2],
            }),
            &mut output[..2],
        )
        .unwrap();
    assert_eq!(
        programme.presented(foreign, 0, 0..1),
        Err(Error::StaleCohort)
    );
    assert_eq!(
        programme.presented(cohort, 0, 0..0),
        Err(Error::InvalidPresentation)
    );
    programme.presented(cohort, 0, 0..1).unwrap();
    assert_eq!(programme.checkpoint().unwrap().confirmed_frames, 1);
}
