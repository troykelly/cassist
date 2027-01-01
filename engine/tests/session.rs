use cassist_engine::{
    session::{End, Error, Limits, Session, State},
    sleep_timer::{LocalAmbience, SessionId},
    Config, Input, Tracking,
};
use std::num::{NonZeroU32, NonZeroUsize};

fn n(x: usize) -> NonZeroUsize {
    NonZeroUsize::new(x).unwrap()
}

fn frames(x: u32) -> NonZeroU32 {
    NonZeroU32::new(x).unwrap()
}

fn limits(channels: usize, history: usize) -> Limits {
    Limits {
        programme: Config {
            sample_rate: frames(48_000),
            channels: n(channels),
            max_block_frames: n(8),
            history_blocks: n(history),
            max_receivers: n(2),
        },
        max_fade_frames: frames(8),
        recovery_frames: frames(2),
        max_announcements: n(2),
        max_clip_frames: n(8),
        attack_frames: frames(1),
        release_frames: frames(2),
    }
}

#[test]
fn session_fades_before_duck_and_drains_at_exact_deadline() {
    let mut s = Session::new(limits(2, 8), 100).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(2)).unwrap();
    let epoch = s.select(owner, 50).unwrap();
    let timer = s.schedule(owner, 104, frames(4), None).unwrap();
    let clip = s.announce(owner, 0.5, &[0.125; 12]).unwrap();
    let mut out = [99.; 12];
    let result = s
        .render(
            owner,
            Some(Input {
                epoch,
                start_frame: 50,
                samples: &[1.; 12],
            }),
            [None, None],
            &mut out,
        )
        .unwrap();
    assert_eq!(result.frames, 100..104);
    assert_eq!(result.primary_frames, 4);
    assert_eq!(
        out,
        [0.625, 0.625, 0.5, 0.5, 0.375, 0.375, 0.25, 0.25, 0., 0., 0., 0.]
    );
    assert_eq!(s.head(), 104);
    assert_eq!(s.state(), State::Draining { through: 104 });
    assert_eq!(s.checkpoint(), None);
    assert_eq!(s.cancel_timer(owner, timer), Err(Error::NotLive));
    assert_eq!(s.cancel_announcement(owner, clip), Err(Error::NotLive));
    assert_eq!(s.arm(owner, n(1)), Err(Error::NotLive));
    assert_eq!(
        s.presented(owner, cohort, 0, 100..105),
        Err(Error::Programme(cassist_engine::Error::InvalidPresentation))
    );
    s.presented(owner, cohort, 0, 100..104).unwrap();
    assert_eq!(s.checkpoint(), None);
    s.presented(owner, cohort, 1, 100..103).unwrap();
    assert_eq!(s.checkpoint().unwrap().next_source_frame, 53);
    assert_eq!(s.state(), State::Draining { through: 104 });
    s.presented(owner, cohort, 1, 103..104).unwrap();
    assert_eq!(s.checkpoint().unwrap().confirmed_frames, 4);
    assert_eq!(s.state(), State::Ended(End::TimerPresented));
    assert_eq!(s.tracking(), Tracking::Inactive);
    assert_eq!(s.presented(owner, cohort, 1, 103..104), Err(Error::Ended));
}

#[test]
fn fully_muted_duck_does_not_confirm_primary_inside_a_block() {
    let mut l = limits(1, 8);
    l.attack_frames = frames(2);
    let mut s = Session::new(l, 5).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(1)).unwrap();
    let epoch = s.select(owner, 90).unwrap();
    s.announce(owner, 0., &[0.25; 3]).unwrap();
    let mut out = [0.; 6];
    let result = s
        .render(
            owner,
            Some(Input {
                epoch,
                start_frame: 90,
                samples: &[1.; 6],
            }),
            [None, None],
            &mut out,
        )
        .unwrap();
    assert_eq!(result.primary_frames, 6);
    assert_eq!(out, [0.75, 0.25, 0.25, 0.5, 1., 1.]);
    s.presented(owner, cohort, 0, 5..8).unwrap();
    assert_eq!(s.checkpoint().unwrap().confirmed_frames, 1);
    assert_eq!(s.checkpoint().unwrap().next_source_frame, 91);
    s.presented(owner, cohort, 0, 8..11).unwrap();
    assert_eq!(s.checkpoint().unwrap().confirmed_frames, 4);
    assert_eq!(s.checkpoint().unwrap().next_source_frame, 96);
}

#[test]
fn ambience_replaces_primary_and_cancel_resumes_without_clock_reset() {
    let mut s = Session::new(limits(1, 8), 10).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(1)).unwrap();
    let epoch = s.select(owner, 80).unwrap();
    let ambience = LocalAmbience::from_approved_input(owner).unwrap();
    let timer = s.schedule(owner, 12, frames(2), Some(ambience)).unwrap();
    let mut out = [0.; 4];
    let res = s
        .render(
            owner,
            Some(Input {
                epoch,
                start_frame: 80,
                samples: &[1.; 4],
            }),
            [Some(ambience.block(10, &[-1.; 4])), None],
            &mut out,
        )
        .unwrap();
    assert_eq!(res.primary_frames, 2);
    assert_eq!(out, [1., 0., -1., -1.]);
    s.presented(owner, cohort, 0, 10..14).unwrap();
    assert_eq!(s.checkpoint().unwrap().next_source_frame, 82);
    s.cancel_timer(owner, timer).unwrap();
    let res = s
        .render(
            owner,
            Some(Input {
                epoch,
                start_frame: 82,
                samples: &[1.; 4],
            }),
            [Some(ambience.block(14, &[-1.; 4])), None],
            &mut out,
        )
        .unwrap();
    assert_eq!(res.primary_frames, 4);
    assert_eq!(out, [-1., 0., 1., 1.]);
    s.presented(owner, cohort, 0, 14..18).unwrap();
    let checkpoint = s.checkpoint().unwrap();
    assert_eq!(checkpoint.confirmed_frames, 5);
    assert_eq!(checkpoint.next_source_frame, 86);
}

#[test]
fn recovery_counts_nonzero_primary_gain_even_when_the_mix_cancels() {
    let mut l = limits(1, 8);
    l.recovery_frames = frames(4);
    let mut s = Session::new(l, 0).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(1)).unwrap();
    let epoch = s.select(owner, 80).unwrap();
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    let timer = s.schedule(owner, 2, frames(2), Some(local)).unwrap();
    let mut out = [0.; 4];
    let transition = s
        .render(
            owner,
            Some(Input {
                epoch,
                start_frame: 80,
                samples: &[1.; 4],
            }),
            [Some(local.block(0, &[-1.; 4])), None],
            &mut out,
        )
        .unwrap();
    assert_eq!(transition.primary_frames, 2);
    s.presented(owner, cohort, 0, transition.frames).unwrap();
    let baseline = s.checkpoint().unwrap();
    assert_eq!(
        (baseline.confirmed_frames, baseline.next_source_frame),
        (2, 82)
    );
    s.cancel_timer(owner, timer).unwrap();
    let recovery = s
        .render(
            owner,
            Some(Input {
                epoch,
                start_frame: 82,
                samples: &[1.; 4],
            }),
            [Some(local.block(4, &[-1.; 4])), None],
            &mut out,
        )
        .unwrap();
    assert_eq!(recovery.frames, 4..8);
    assert_eq!(recovery.primary_frames, 4);
    assert_eq!(out, [-1., -0.5, 0., 0.5]);
    assert_eq!(s.checkpoint(), Some(baseline));

    // At frame 4 primary gain is zero: evidence advances the programme only.
    s.presented(owner, cohort, 0, 4..5).unwrap();
    assert_eq!(s.checkpoint(), Some(baseline));
    s.presented(owner, cohort, 0, 5..6).unwrap();
    assert_eq!(s.checkpoint().unwrap().confirmed_frames, 3);
    // At frame 6 the gains are both 0.5. Opposing PCM sums to zero, but
    // primary was not muted, so this is still an eligible primary frame.
    s.presented(owner, cohort, 0, 6..7).unwrap();
    let cancelled_sample = s.checkpoint().unwrap();
    assert_eq!(
        (
            cancelled_sample.confirmed_frames,
            cancelled_sample.next_source_frame
        ),
        (4, 85)
    );
    s.presented(owner, cohort, 0, 7..8).unwrap();
    let confirmed = s.checkpoint().unwrap();
    assert_eq!(confirmed.confirmed_frames - baseline.confirmed_frames, 3);
    assert_eq!(confirmed.next_source_frame, 86);
    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 86,
            samples: &[1.; 4],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [1.; 4]);
}

#[test]
fn missing_ambience_after_transition_stops_at_first_missing_frame() {
    let mut s = Session::new(limits(1, 8), 50).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(1)).unwrap();
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    s.schedule(owner, 52, frames(2), Some(local)).unwrap();
    let mut out = [0.; 2];
    s.render(
        owner,
        None,
        [Some(local.block(50, &[1.; 2])), None],
        &mut out,
    )
    .unwrap();
    s.presented(owner, cohort, 0, 50..52).unwrap();
    s.announce(owner, 1., &[0.5; 2]).unwrap();
    let res = s.render(owner, None, [None, None], &mut out).unwrap();
    assert_eq!(res.frames, 52..52);
    assert_eq!(out, [0.; 2]);
    assert_eq!(s.state(), State::Ended(End::TimerPresented));
    assert_eq!(s.checkpoint(), None);
}

#[test]
fn stale_commands_and_invalid_blocks_never_mutate_new_owner_or_live_stages() {
    let mut s = Session::new(limits(1, 8), 80).unwrap();
    let old = s.id();
    let old_clip = s.announce(old, 0., &[0.5; 2]).unwrap();
    let old_timer = s.schedule(old, 82, frames(2), None).unwrap();
    let old_cohort = s.arm(old, n(1)).unwrap();
    let old_epoch = s.select(old, 0).unwrap();
    s.stop(old).unwrap();
    assert_eq!(s.state(), State::Ended(End::Stopped));
    let mut next = Session::new(limits(1, 8), s.head()).unwrap();
    let owner = next.id();
    assert_ne!(owner, old);
    let clip = next.announce(owner, 0.5, &[0.25; 2]).unwrap();
    let epoch = next.select(owner, 0).unwrap();
    let cohort = next.arm(owner, n(1)).unwrap();
    assert_eq!(next.stop(old), Err(Error::WrongOwner));
    assert_eq!(next.cancel_timer(old, old_timer), Err(Error::WrongOwner));
    assert_eq!(
        next.cancel_announcement(old, old_clip),
        Err(Error::WrongOwner)
    );
    assert_eq!(
        next.presented(old, old_cohort, 0, 80..81),
        Err(Error::WrongOwner)
    );
    assert_eq!(
        next.cancel_announcement(owner, old_clip),
        Err(Error::Announcement(
            cassist_engine::announcement::Error::StaleAnnouncement
        ))
    );
    let mut out = [99.; 2];
    assert_eq!(
        next.render(
            owner,
            Some(Input {
                epoch: old_epoch,
                start_frame: 0,
                samples: &[1.; 2]
            }),
            [None, None],
            &mut out
        ),
        Err(Error::Programme(cassist_engine::Error::StaleContent))
    );
    assert_eq!(out, [99.; 2]);
    assert_eq!(next.head(), 80);
    next.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 0,
            samples: &[1.; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [0.75; 2]);
    assert_eq!(
        next.cancel_announcement(owner, clip),
        Err(Error::Announcement(
            cassist_engine::announcement::Error::StaleAnnouncement
        ))
    );
    assert_eq!(
        next.suspend(owner, old_cohort),
        Err(Error::Programme(cassist_engine::Error::StaleCohort))
    );
    next.presented(owner, cohort, 0, 80..82).unwrap();
    assert_eq!(next.checkpoint().unwrap().confirmed_frames, 2);
}

#[test]
fn pause_seek_receiver_loss_and_announcement_only_share_clock() {
    let mut s = Session::new(limits(1, 8), 99).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(1)).unwrap();
    s.announce(owner, 0.5, &[0.25; 8]).unwrap();
    let mut out = [0.; 2];
    s.render(owner, None, [None, None], &mut out).unwrap();
    assert_eq!(out, [0.25; 2]);
    s.presented(owner, cohort, 0, 99..101).unwrap();
    assert_eq!(s.checkpoint(), None);
    let first = s.select(owner, 20).unwrap();
    s.render(
        owner,
        Some(Input {
            epoch: first,
            start_frame: 20,
            samples: &[1.; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    s.suspend(owner, cohort).unwrap();
    assert_eq!(s.checkpoint(), None);
    let after = s.select(owner, 40).unwrap();
    let other = s.arm(owner, n(1)).unwrap();
    s.render(
        owner,
        Some(Input {
            epoch: after,
            start_frame: 40,
            samples: &[1.; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [0.75, 1.]);
    let foreign = SessionId::new().unwrap();
    assert_eq!(s.interrupt_announcements(foreign), Err(Error::WrongOwner));
    s.presented(owner, other, 0, 103..105).unwrap();
    s.render(owner, None, [None, None], &mut out).unwrap();
    assert_eq!(out, [0.; 2]);
    s.presented(owner, other, 0, 105..107).unwrap();
    assert_eq!(s.checkpoint().unwrap().next_source_frame, 42);
    assert_eq!(s.checkpoint().unwrap().confirmed_frames, 2);
    assert_eq!(s.head(), 107);
}

#[test]
fn drain_timeout_loss_and_history_exhaustion_never_confirm_unplayed_tail() {
    for history in [1, 8] {
        let mut s = Session::new(limits(1, history), 0).unwrap();
        let owner = s.id();
        let cohort = s.arm(owner, n(2)).unwrap();
        let epoch = s.select(owner, 20).unwrap();
        s.schedule(owner, 4, frames(4), None).unwrap();
        assert_eq!(s.abandon_drain(owner), Err(Error::NotLive));
        let mut out = [0.; 2];
        for start in [0, 2] {
            s.render(
                owner,
                Some(Input {
                    epoch,
                    start_frame: 20 + start,
                    samples: &[1.; 2],
                }),
                [None, None],
                &mut out,
            )
            .unwrap();
        }
        if history == 1 {
            assert_eq!(s.state(), State::Ended(End::TimerUnconfirmed));
        } else {
            assert_eq!(s.state(), State::Draining { through: 4 });
            s.presented(owner, cohort, 0, 0..4).unwrap();
            s.presented(owner, cohort, 1, 0..1).unwrap();
            assert_eq!(s.checkpoint().unwrap().confirmed_frames, 1);
            let stale = SessionId::new().unwrap();
            assert_eq!(s.abandon_drain(stale), Err(Error::WrongOwner));
            s.abandon_drain(owner).unwrap();
            assert_eq!(s.state(), State::Ended(End::TimerUnconfirmed));
            assert_eq!(s.checkpoint().unwrap().confirmed_frames, 1);
        }
        assert_eq!(s.presented(owner, cohort, 1, 0..4), Err(Error::Ended));
    }
    let mut s = Session::new(limits(1, 8), 0).unwrap();
    let owner = s.id();
    let cohort = s.arm(owner, n(1)).unwrap();
    s.schedule(owner, 2, frames(2), None).unwrap();
    s.render(owner, None, [None, None], &mut [0.; 2]).unwrap();
    s.suspend(owner, cohort).unwrap();
    assert_eq!(s.state(), State::Ended(End::TimerUnconfirmed));
    assert_eq!(s.checkpoint(), None);
}

#[test]
fn nested_duck_failure_and_timer_replacement_restore_current_base() {
    let mut s = Session::new(limits(1, 8), 0).unwrap();
    let owner = s.id();
    let epoch = s.select(owner, 50).unwrap();
    let original = s.schedule(owner, 8, frames(8), None).unwrap();
    let first = s.announce(owner, 0.5, &[0.25; 8]).unwrap();
    let second = s.announce(owner, 0., &[0.125; 8]).unwrap();
    let mut out = [0.; 2];
    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 50,
            samples: &[1.; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [0.375; 2]);
    let replacement = s.schedule(owner, 8, frames(4), None).unwrap();
    assert_eq!(
        s.cancel_timer(owner, original),
        Err(Error::Timer(cassist_engine::sleep_timer::Error::StaleTimer))
    );
    s.announcement_source_failed(owner, second).unwrap();
    // First clip remains; changing the primary level during duck recovery does
    // not restore the old base level. The timer also recovers independently.
    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 52,
            samples: &[0.5; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [0.34375, 0.46875]);
    s.cancel_announcement(owner, first).unwrap();
    s.cancel_timer(owner, replacement).unwrap();
    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 54,
            samples: &[0.5; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [0.375, 0.5]);
    assert_eq!(s.head(), 6);
}

#[test]
fn nested_duck_interrupt_during_restore_keeps_new_level_and_rejects_old_ownership() {
    let mut s = Session::new(limits(1, 8), 0).unwrap();
    let owner = s.id();
    let epoch = s.select(owner, 100).unwrap();
    let first = s.announce(owner, 0.5, &[0.25; 8]).unwrap();
    let second = s.announce(owner, 0.0, &[0.125; 2]).unwrap();
    let mut out = [0.; 2];

    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 100,
            samples: &[1.; 2],
        }),
        [None, None],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [0.5, 0.25]);

    // The deeper clip ends at frame 102, and the outer clip starts recovering
    // toward its shallower target on the next sample.
    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 102,
            samples: &[0.5; 1],
        }),
        [None, None],
        &mut out[..1],
    )
    .unwrap();
    assert_eq!(out[0], 0.375);

    // Interrupt that outer clip mid-release. The following render changes the
    // programme sample amplitude and must retarget from the current envelope value.
    s.interrupt_announcements(owner).unwrap();

    // The cancelled handles and another owner cannot mutate the recovery.
    let other = Session::new(limits(1, 8), 0).unwrap();
    let foreign = other.id();
    assert_eq!(s.interrupt_announcements(foreign), Err(Error::WrongOwner));
    assert_eq!(
        s.cancel_announcement(owner, first),
        Err(Error::Announcement(
            cassist_engine::announcement::Error::StaleAnnouncement
        ))
    );
    assert_eq!(
        s.announcement_source_failed(owner, second),
        Err(Error::Announcement(
            cassist_engine::announcement::Error::StaleAnnouncement
        ))
    );

    let mut restored = [0.; 4];
    s.render(
        owner,
        Some(Input {
            epoch,
            start_frame: 103,
            samples: &[0.25; 3],
        }),
        [None, None],
        &mut restored[..3],
    )
    .unwrap();
    assert_eq!(restored[..3], [0.15625, 0.25, 0.25]);
    assert_eq!(s.head(), 106);
}
