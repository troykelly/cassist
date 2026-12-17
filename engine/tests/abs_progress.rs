use std::num::{NonZeroU32, NonZeroUsize};

use cassist_engine::{
    abs_progress::{Decision, Error, Layout, Position, Progress, Remote, Span, Verification},
    Config, ContentEpoch, Input, Programme,
};

const RATE: NonZeroU32 = NonZeroU32::new(10).unwrap();
const TRACKS: [Span; 2] = [Span::new(0, 10), Span::new(10, 30)];
const CHAPTERS: [Span; 2] = [Span::new(2, 12), Span::new(14, 29)];

fn programme() -> Programme {
    Programme::new(
        Config {
            sample_rate: RATE,
            channels: NonZeroUsize::MIN,
            max_block_frames: NonZeroUsize::new(30).unwrap(),
            history_blocks: NonZeroUsize::new(4).unwrap(),
            max_receivers: NonZeroUsize::new(2).unwrap(),
        },
        1000,
    )
    .unwrap()
}

fn layout() -> Layout<'static> {
    Layout::new(RATE, &TRACKS, &CHAPTERS).unwrap()
}

fn remote(seconds: f64, stamp: u64, finished: bool) -> Option<Remote> {
    Some(Remote {
        current_seconds: seconds,
        duration_seconds: 3.0,
        fraction: if finished {
            1.0
        } else {
            (seconds * 10.0).round() / 30.0
        },
        last_update_ms: stamp,
        finished,
    })
}

fn render(
    programme: &mut Programme,
    epoch: ContentEpoch,
    from: u64,
    count: usize,
) -> std::ops::Range<u64> {
    programme
        .render(
            Some(Input {
                epoch,
                start_frame: from,
                samples: &[1.0; 30][..count],
            }),
            &mut [0.0; 30][..count],
        )
        .unwrap()
}

#[test]
fn track_and_chapter_resolve_to_the_same_item_coordinate() {
    let map = layout();
    assert_eq!(
        map.frame(Position::Track {
            index: 1,
            offset: 1
        }),
        Ok(11)
    );
    assert_eq!(
        map.frame(Position::Chapter {
            index: 0,
            offset: 9
        }),
        Ok(11)
    );
    assert_eq!(map.track(10), Some((1, 0)));
    assert_eq!(map.chapter(10), Some((0, 8)));
    assert_eq!(map.chapter(12), None);
    let adjacent = [Span::new(0, 10), Span::new(10, 30)];
    let adjacent_map = Layout::new(RATE, &TRACKS, &adjacent).unwrap();
    assert_eq!(adjacent_map.chapter(10), Some((1, 0)));
    assert_eq!(map.track(30), None);
    assert_eq!(
        map.frame(Position::Track {
            index: 0,
            offset: 10
        }),
        Err(Error::Position)
    );
    assert_eq!(Span::from_seconds(RATE, 0.04, 1.06), Ok(Span::new(0, 11)));
    assert_eq!(
        Span::from_seconds(RATE, f64::NAN, 1.0),
        Err(Error::Position)
    );
    assert_eq!(Span::from_seconds(RATE, -0.01, 1.0), Err(Error::Position));
    assert!(Layout::new(RATE, &[Span::new(0, 10), Span::new(11, 30)], &[]).is_err());
    assert!(Layout::new(RATE, &TRACKS, &[Span::new(1, 12), Span::new(11, 20)]).is_err());
}

#[test]
fn only_common_content_presentation_advances_and_pause_flushes() {
    let mut p = programme();
    let mut r = Progress::new(layout(), None).unwrap();
    let group = p.arm(NonZeroUsize::new(2).unwrap()).unwrap();
    let epoch = r.resume(&mut p).unwrap();
    let content = render(&mut p, epoch, 0, 7);
    let silence = p.render(None, &mut [0.0; 4]).unwrap();
    p.presented(group, 0, content.start..silence.end).unwrap();
    assert_eq!(r.observe(&p), Ok(false));
    assert_eq!(r.prepare(None), Ok(Decision::Idle));
    p.presented(group, 1, content.start..content.start + 3)
        .unwrap();
    r.pause(&p).unwrap();
    p.presented(group, 1, content.start + 3..silence.end)
        .unwrap();
    assert_eq!(r.observe(&p), Ok(false));
    let Decision::Write(write) = r.prepare(None).unwrap() else {
        panic!("expected pause write")
    };
    assert_eq!(write.current_seconds, 0.3);
    assert_eq!(write.duration_seconds, 3.0);
    assert_eq!(write.fraction, 0.1);
    assert!(!write.finished);
    assert_eq!(r.prepare(None), Err(Error::InFlight));
    r.verify(remote(0.3, 20, false)).unwrap();
    assert_eq!(r.prepare(remote(0.3, 20, false)), Ok(Decision::Idle));
}

#[test]
fn seek_waits_for_new_evidence_and_reconnect_reseeks_last_confirmed() {
    let mut p = programme();
    let base = remote(1.6, 5, false);
    let mut r = Progress::new(layout(), base).unwrap();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = r.resume(&mut p).unwrap();
    let previous = render(&mut p, epoch, 16, 4);
    let epoch = r
        .seek(
            &mut p,
            Position::Chapter {
                index: 0,
                offset: 1,
            },
        )
        .unwrap();
    p.presented(group, 0, previous).unwrap();
    assert_eq!(r.observe(&p), Ok(false));
    assert_eq!(r.prepare(base), Ok(Decision::Idle));
    let after_seek = render(&mut p, epoch, 3, 6);
    p.presented(group, 0, after_seek.start..after_seek.start + 2)
        .unwrap();
    p.suspend(group).unwrap();
    let epoch = r.resume(&mut p).unwrap();
    let renewed = p.arm(NonZeroUsize::MIN).unwrap();
    assert_eq!(
        p.presented(group, 0, after_seek),
        Err(cassist_engine::Error::StaleCohort)
    );
    let replay = render(&mut p, epoch, 5, 1);
    p.presented(renewed, 0, replay).unwrap();
    assert_eq!(r.observe(&p), Ok(true));
    let Decision::Write(write) = r.prepare(base).unwrap() else {
        panic!("expected backwards progress")
    };
    assert_eq!(write.current_seconds, 0.6);
}

#[test]
fn finish_requires_evidence_through_the_end() {
    let mut p = programme();
    let mut r = Progress::new(layout(), None).unwrap();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    assert!(r.seek(&mut p, Position::Item(30)).is_err());
    let epoch = r.seek(&mut p, Position::Item(28)).unwrap();
    let ending = render(&mut p, epoch, 28, 2);
    assert_eq!(r.prepare(None), Ok(Decision::Idle));
    p.presented(group, 0, ending.start..ending.start + 1)
        .unwrap();
    r.observe(&p).unwrap();
    let Decision::Write(partial) = r.prepare(None).unwrap() else {
        panic!("expected partial write")
    };
    assert!(!partial.finished);
    let base = remote(2.9, 10, false);
    p.presented(group, 0, ending).unwrap();
    r.observe(&p).unwrap();
    r.verify(base).unwrap();
    let Decision::Write(final_write) = r.prepare(base).unwrap() else {
        panic!("expected finish")
    };
    assert_eq!(final_write.current_seconds, 3.0);
    assert!(final_write.finished);
    r.verify(remote(3.0, 10, true)).unwrap();
    assert_eq!(r.resume(&mut p), Err(Error::Finished));
}

#[test]
fn concurrent_backward_seek_or_deletion_blocks_stale_replay() {
    let mut p = programme();
    for changed in [
        remote(0.2, 1, false),
        remote(0.2, 2, false),
        remote(1.0, 2, false),
        None,
    ] {
        let base = remote(1.0, 1, false);
        let mut r = Progress::new(layout(), base).unwrap();
        let group = p.arm(NonZeroUsize::MIN).unwrap();
        let epoch = r.resume(&mut p).unwrap();
        let content = render(&mut p, epoch, 10, 5);
        p.presented(group, 0, content).unwrap();
        r.observe(&p).unwrap();
        assert_eq!(r.prepare(changed), Ok(Decision::Conflict(changed)));
        assert_eq!(r.prepare(base), Err(Error::Conflict));
        assert_eq!(r.resume(&mut p), Err(Error::Conflict));

        let mut adopted = Progress::new(layout(), changed).unwrap();
        let epoch = adopted.resume(&mut p).unwrap();
        let _ = render(&mut p, epoch, adopted.checkpoint().frame, 1);
    }
}

#[test]
fn rearm_without_reseek_cannot_jump_over_unconfirmed_content() {
    let mut p = programme();
    let mut r = Progress::new(layout(), None).unwrap();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = r.resume(&mut p).unwrap();
    let first = render(&mut p, epoch, 0, 10);
    p.presented(group, 0, first.start..first.start + 5).unwrap();
    assert_eq!(r.observe(&p), Ok(true));
    p.suspend(group).unwrap();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let later = render(&mut p, epoch, 10, 20);
    p.presented(group, 0, later).unwrap();
    assert_eq!(r.observe(&p), Err(Error::EvidenceGap));
    assert_eq!(
        r.checkpoint(),
        cassist_engine::abs_progress::Cursor {
            frame: 5,
            finished: false
        }
    );
    let epoch = r.resume(&mut p).unwrap();
    let retry = render(&mut p, epoch, 5, 2);
    p.presented(group, 0, retry).unwrap();
    assert_eq!(r.observe(&p), Ok(true));
    assert_eq!(r.checkpoint().frame, 7);
}

#[test]
fn uncertain_write_is_read_back_not_replayed() {
    let mut p = programme();
    let base = remote(1.0, 10, false);
    let mut r = Progress::new(layout(), base).unwrap();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = r.resume(&mut p).unwrap();
    let content = render(&mut p, epoch, 10, 5);
    p.presented(group, 0, content).unwrap();
    r.observe(&p).unwrap();
    assert!(matches!(r.prepare(base), Ok(Decision::Write(_))));
    assert_eq!(r.verify(base), Err(Error::Conflict));
    assert_eq!(r.prepare(base), Err(Error::Conflict));
}

#[test]
fn equal_position_does_not_hide_a_remote_metrics_change() {
    let base = remote(1.0, 10, false);
    let mut changed_duration = base.unwrap();
    changed_duration.duration_seconds = 3.1;
    let mut changed_fraction = base.unwrap();
    changed_fraction.fraction = 0.2;
    for changed in [changed_duration, changed_fraction] {
        let mut r = Progress::new(layout(), base).unwrap();
        assert_eq!(
            r.prepare(Some(changed)),
            Ok(Decision::Conflict(Some(changed)))
        );
        assert_eq!(r.prepare(base), Err(Error::Conflict));
    }

    let mut same_position = remote(1.5, 11, false).unwrap();
    same_position.duration_seconds = 3.1;
    let mut other_progress = remote(1.5, 12, false).unwrap();
    other_progress.fraction = 0.49;
    let mut subframe_position = remote(1.5, 13, false).unwrap();
    subframe_position.current_seconds = 1.51; // still rounds to frame 15
    for competing in [same_position, other_progress, subframe_position] {
        let mut p = programme();
        let mut r = Progress::new(layout(), base).unwrap();
        let group = p.arm(NonZeroUsize::MIN).unwrap();
        let epoch = r.resume(&mut p).unwrap();
        let content = render(&mut p, epoch, 10, 5);
        p.presented(group, 0, content).unwrap();
        r.observe(&p).unwrap();
        assert!(matches!(r.prepare(base), Ok(Decision::Write(_))));
        assert_eq!(r.verify(Some(competing)), Err(Error::Conflict));
        assert_eq!(r.prepare(base), Err(Error::Conflict));
    }
}

#[test]
fn identical_remote_write_is_convergence_not_writer_identification() {
    let base = remote(1.0, 10, false);
    let mut p = programme();
    let mut r = Progress::new(layout(), base).unwrap();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = r.resume(&mut p).unwrap();
    let content = render(&mut p, epoch, 10, 5);
    p.presented(group, 0, content).unwrap();
    r.observe(&p).unwrap();
    assert!(matches!(r.prepare(base), Ok(Decision::Write(_))));
    // This state might have been written by another client; no request identity
    // is available. It satisfies the intent, but does not prove we wrote it.
    let equivalent = remote(1.5, 15, false);
    assert_eq!(r.verify(equivalent), Ok(Verification::Converged));
    assert_eq!(r.prepare(equivalent), Ok(Decision::Idle));
    assert_eq!(
        r.prepare(remote(1.5, 16, false)),
        Ok(Decision::Conflict(remote(1.5, 16, false)))
    );
}

#[test]
#[ignore = "synthetic timing probe; run optimized and in isolation"]
fn abs_progress_cost_probe() {
    use std::{hint::black_box, mem::size_of, time::Instant};

    const BLOCKS: u64 = 1_000_000;
    const BLOCK_FRAMES: usize = 480;
    const CHANNELS: usize = 2;
    const RUNS: usize = 5;

    fn run(sinks: usize, observe: bool) -> f64 {
        let rate = NonZeroU32::new(48_000).unwrap();
        let sinks = NonZeroUsize::new(sinks).unwrap();
        let total_frames = BLOCKS * BLOCK_FRAMES as u64;
        let tracks = [Span::new(0, total_frames)];
        let layout = Layout::new(rate, &tracks, &[]).unwrap();
        let mut p = Programme::new(
            Config {
                sample_rate: rate,
                channels: NonZeroUsize::new(CHANNELS).unwrap(),
                max_block_frames: NonZeroUsize::new(BLOCK_FRAMES).unwrap(),
                history_blocks: NonZeroUsize::MIN,
                max_receivers: sinks,
            },
            0,
        )
        .unwrap();
        let mut progress = Progress::new(layout, None).unwrap();
        let epoch = if observe {
            progress.resume(&mut p).unwrap()
        } else {
            p.select(0).unwrap()
        };
        let cohort = p.arm(sinks).unwrap();
        let input = [0.25; BLOCK_FRAMES * CHANNELS];
        let mut output = [0.0; BLOCK_FRAMES * CHANNELS];
        let start = Instant::now();
        for block in 0..BLOCKS {
            let frames = p
                .render(
                    Some(Input {
                        epoch,
                        start_frame: block * BLOCK_FRAMES as u64,
                        samples: black_box(&input),
                    }),
                    black_box(&mut output),
                )
                .unwrap();
            for sink in 0..sinks.get() {
                p.presented(cohort, sink, frames.clone()).unwrap();
            }
            if observe {
                black_box(progress.observe(black_box(&p)).unwrap());
            }
        }
        let elapsed = start.elapsed();
        assert_eq!(p.checkpoint().unwrap().confirmed_frames, total_frames);
        if observe {
            assert_eq!(progress.checkpoint().frame, total_frames);
            assert!(progress.checkpoint().finished);
        }
        elapsed.as_secs_f64() * 1e9 / BLOCKS as f64
    }

    println!(
        "ABS observe: {RUNS} alternating pairs, {BLOCKS} × {BLOCK_FRAMES} frames, \
         {CHANNELS} channels at nominal 48000 Hz; state={} B, span={} B",
        size_of::<Progress<'_>>(),
        size_of::<Span>(),
    );
    for sinks in [1, 2, 16] {
        let (mut before, mut after) = ([0.0; RUNS], [0.0; RUNS]);
        for i in 0..RUNS {
            if i % 2 == 0 {
                before[i] = run(sinks, false);
                after[i] = run(sinks, true);
            } else {
                after[i] = run(sinks, true);
                before[i] = run(sinks, false);
            }
        }
        before.sort_by(f64::total_cmp);
        after.sort_by(f64::total_cmp);
        println!(
            "{sinks:>2} sinks median ns/block: before={:.2} after={:.2} delta={:+.2}; \
             sorted samples before={before:.2?} after={after:.2?}",
            before[RUNS / 2],
            after[RUNS / 2],
            after[RUNS / 2] - before[RUNS / 2],
        );
    }
}
