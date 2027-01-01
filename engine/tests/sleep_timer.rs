use cassist_engine::{
    sleep_timer::{AmbienceBlock, Error, LocalAmbience, SessionId, SleepTimer},
    Config, Programme,
};
use std::num::{NonZeroU32, NonZeroUsize};

fn frames(n: u32) -> NonZeroU32 {
    n.try_into().unwrap()
}

fn timer(start: u64, channels: usize) -> (SessionId, SleepTimer) {
    let owner = SessionId::new().unwrap();
    let timer = SleepTimer::new(
        owner,
        start,
        frames(8),
        NonZeroUsize::new(channels).unwrap(),
        NonZeroUsize::new(64).unwrap(),
        frames(4),
    )
    .unwrap();
    (owner, timer)
}

#[test]
fn deadline_is_sample_exact_across_stereo_blocks_and_stays_silent() {
    let (owner, mut timer) = timer(100, 2);
    let ticket = timer.schedule(owner, 108, frames(4), None).unwrap();
    let mut prefix = [1., -1., 1., -1., 1., -1., 1., -1., 1., -1.];
    assert_eq!(timer.render(100..105, &mut prefix, None), Ok(None));
    assert_eq!(prefix, [1., -1., 1., -1., 1., -1., 1., -1., 1., -1.]);
    let mut suffix = [1., -1., 1., -1., 1., -1., 1., -1., 1., -1.];
    let end = timer.render(105..110, &mut suffix, None).unwrap().unwrap();
    assert_eq!(
        suffix,
        [0.75, -0.75, 0.5, -0.5, 0.25, -0.25, 0., 0., 0., 0.]
    );
    assert_eq!(
        (end.owner(), end.timer(), end.frame()),
        (owner, ticket, 108)
    );
    assert!(timer.completion_is_current(end));
    assert!(!timer.completion_is_current(end));
    let mut after = [f32::NAN; 2];
    assert_eq!(timer.render(110..111, &mut after, None), Ok(None));
    assert_eq!(after, [0.; 2]);
}

#[test]
fn cancelled_transition_reverses_both_legs_without_touching_other_session() {
    let (owner, mut timer) = timer(0, 1);
    let (other, mut other_timer) = self::timer(0, 1);
    let ambience = LocalAmbience::from_approved_input(owner).unwrap();
    let ticket = timer.schedule(owner, 8, frames(8), Some(ambience)).unwrap();
    let mut block = [1.; 4];
    let local = [-1.; 4];
    assert_eq!(
        timer.render(0..4, &mut block, Some(ambience.block(0, &local))),
        Ok(None)
    );
    assert_eq!(block, [1., 0.75, 0.5, 0.25]);
    assert_eq!(timer.cancel(other, ticket), Err(Error::WrongOwner));
    timer.cancel(owner, ticket).unwrap();
    let mut block = [1.; 5];
    let local = [-1.; 5];
    assert_eq!(
        timer.render(4..9, &mut block, Some(ambience.block(4, &local))),
        Ok(None)
    );
    assert_eq!(block, [0., 0.25, 0.5, 0.75, 1.]);
    let mut unaffected = [0.5; 9];
    assert_eq!(other_timer.render(0..9, &mut unaffected, None), Ok(None));
    assert_eq!(unaffected, [0.5; 9]);
    assert_eq!(timer.cancel(owner, ticket), Err(Error::StaleTimer));
}

#[test]
fn replacement_waits_for_bounded_recovery_and_rejects_old_ticket() {
    let (owner, mut timer) = timer(0, 1);
    let old = timer.schedule(owner, 8, frames(8), None).unwrap();
    timer.render(0..4, &mut [1.; 4], None).unwrap();
    assert_eq!(
        timer.schedule(owner, 10, frames(4), None),
        Err(Error::InvalidDeadline)
    );
    let new = timer.schedule(owner, 12, frames(4), None).unwrap();
    assert_eq!(timer.cancel(owner, old), Err(Error::StaleTimer));
    let mut block = [1.; 9];
    let end = timer.render(4..13, &mut block, None).unwrap().unwrap();
    assert_eq!(block, [0.5, 0.625, 0.75, 0.875, 1., 0.75, 0.5, 0.25, 0.]);
    assert_eq!((end.timer(), end.frame()), (new, 12));
}

#[test]
fn replacement_cancel_keeps_original_recovery_deadline() {
    let (owner, mut timer) = timer(0, 2);
    let old = LocalAmbience::from_approved_input(owner).unwrap();
    let new = LocalAmbience::from_approved_input(owner).unwrap();
    // Separate channels expose each gain independently; the new source must never play.
    let mut prefix = [1., 0.].repeat(4);
    let ambience = [0., 1.].repeat(8);
    timer.schedule(owner, 8, frames(8), Some(old)).unwrap();
    timer
        .render(0..4, &mut prefix, Some(old.block(0, &ambience[..8])))
        .unwrap();
    assert_eq!(
        timer.schedule(owner, 10, frames(4), Some(new)),
        Err(Error::InvalidDeadline)
    );
    let replacement = timer.schedule(owner, 12, frames(4), Some(new)).unwrap();
    let mut first = [1., 0.];
    timer
        .render(4..5, &mut first, Some(old.block(4, &[0., 1.])))
        .unwrap();
    assert_eq!(first, [0.5, 0.5]);
    timer.cancel(owner, replacement).unwrap();
    let mut block = [1., 0.].repeat(8);
    assert_eq!(
        timer.render_with_ambience(
            5..13,
            &mut block,
            [
                Some(new.block(5, &[-1.; 16])),
                Some(old.block(5, &ambience))
            ],
        ),
        Ok(None)
    );
    assert_eq!(&block[..6], &[0.625, 0.375, 0.75, 0.25, 0.875, 0.125]);
    // Unity at frame 8 and no replacement fade through its former deadline.
    assert_eq!(&block[6..], &[1., 0., 1., 0., 1., 0., 1., 0., 1., 0.]);
    assert_eq!(timer.cancel(owner, replacement), Err(Error::StaleTimer));
}

#[test]
fn unavailable_or_mismatched_source_latches_silence_and_cannot_revive() {
    let (owner, mut timer) = timer(0, 1);
    let other_owner = SessionId::new().unwrap();
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    let foreign = LocalAmbience::from_approved_input(other_owner).unwrap();
    assert_eq!(
        timer.schedule(owner, 4, frames(4), Some(foreign)),
        Err(Error::WrongOwner)
    );
    let ticket = timer.schedule(owner, 4, frames(4), Some(local)).unwrap();
    let mut block = [1.; 2];
    timer
        .render(0..2, &mut block, Some(foreign.block(0, &[-1.; 2])))
        .unwrap();
    assert_eq!(block, [1., 0.75]);
    let mut block = [1.; 2];
    let end = timer
        .render(2..4, &mut block, Some(local.block(2, &[-1.; 2])))
        .unwrap()
        .unwrap();
    assert_eq!(block, [0.5, 0.25]);
    assert_eq!(end.timer(), ticket);
    assert_eq!(
        timer.render(4..6, &mut block, Some(local.block(4, &[-1.; 2]))),
        Ok(None)
    );
    assert_eq!(block, [0.; 2]);
}

#[test]
fn crossfade_keeps_session_alive_until_source_disconnects() {
    let (owner, mut timer) = timer(0, 1);
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    let ticket = timer.schedule(owner, 4, frames(4), Some(local)).unwrap();
    let mut out = [1.; 6];
    let input = [-1.; 6];
    assert_eq!(
        timer.render(0..6, &mut out, Some(local.block(0, &input))),
        Ok(None)
    );
    assert_eq!(out, [1., 0.5, 0., -0.5, -1., -1.]);
    let mut out = [1.; 2];
    let end = timer
        .render(6..8, &mut out, Some(local.block(5, &[-1.; 2])))
        .unwrap()
        .unwrap();
    assert_eq!(out, [0.; 2]);
    assert_eq!((end.owner(), end.timer(), end.frame()), (owner, ticket, 6));
    let new_owner = SessionId::new().unwrap();
    timer.bind(new_owner);
    assert!(!timer.completion_is_current(end));
    assert_eq!(timer.cancel(owner, ticket), Err(Error::WrongOwner));
    out.fill(0.5);
    assert_eq!(timer.render(8..10, &mut out, None), Ok(None));
    assert_eq!(out, [0.5; 2]);
}

#[test]
fn loss_after_deadline_completes_at_first_silent_frame_not_old_deadline() {
    let (owner, mut timer) = timer(0, 1);
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    let ticket = timer.schedule(owner, 4, frames(4), Some(local)).unwrap();
    let mut initial = [1.; 4];
    assert_eq!(
        timer.render(0..4, &mut initial, Some(local.block(0, &[-1.; 4]))),
        Ok(None)
    );
    let mut ambience_only = [1.; 6];
    assert_eq!(
        timer.render(4..10, &mut ambience_only, Some(local.block(4, &[-1.; 6]))),
        Ok(None)
    );
    assert_eq!(ambience_only, [-1.; 6]);
    let mut lost = [1.; 3];
    let completion = timer.render(10..13, &mut lost, None).unwrap().unwrap();
    assert_eq!(lost, [0.; 3]);
    assert_eq!(
        (completion.owner(), completion.timer(), completion.frame()),
        (owner, ticket, 10)
    );
    assert!(timer.completion_is_current(completion));
    assert!(!timer.completion_is_current(completion));
    let mut resumed = [1.; 2];
    assert_eq!(
        timer.render(13..15, &mut resumed, Some(local.block(13, &[-1.; 2]))),
        Ok(None)
    );
    assert_eq!(resumed, [0.; 2]);
}

#[test]
fn malformed_blocks_and_deadlines_do_not_consume_state() {
    let (owner, mut timer) = timer(u64::MAX - 4, 2);
    assert_eq!(
        timer.schedule(owner, u64::MAX, frames(5), None),
        Err(Error::InvalidDeadline)
    );
    let ticket = timer.schedule(owner, u64::MAX, frames(4), None).unwrap();
    let mut malformed = [42.];
    assert_eq!(
        timer.render(u64::MAX - 4..u64::MAX - 3, &mut malformed, None),
        Err(Error::InvalidBlock)
    );
    assert_eq!(malformed, [42.]);
    let mut exact = [1.; 8];
    let end = timer
        .render(u64::MAX - 4..u64::MAX, &mut exact, None)
        .unwrap()
        .unwrap();
    assert_eq!(end.timer(), ticket);
    assert_eq!(exact, [1., 1., 0.75, 0.75, 0.5, 0.5, 0.25, 0.25]);
}

#[test]
fn replacement_accepts_distinct_ambience_legs_in_one_block() {
    let (owner, mut timer) = timer(0, 1);
    let old = LocalAmbience::from_approved_input(owner).unwrap();
    let new = LocalAmbience::from_approved_input(owner).unwrap();
    timer.schedule(owner, 4, frames(4), Some(old)).unwrap();
    timer
        .render(0..4, &mut [1.; 4], Some(old.block(0, &[0.; 4])))
        .unwrap();
    timer.schedule(owner, 12, frames(4), Some(new)).unwrap();
    let mut out = [1.; 9];
    assert_eq!(
        timer.render_with_ambience(
            4..13,
            &mut out,
            [Some(old.block(4, &[0.; 9])), Some(new.block(4, &[-1.; 9])),]
        ),
        Ok(None)
    );
    assert_eq!(out, [0., 0.25, 0.5, 0.75, 1., 0.5, 0., -0.5, -1.]);
}

#[test]
fn receiver_disconnect_does_not_restart_or_pause_sample_clock() {
    let one = NonZeroUsize::MIN;
    let mut programme = Programme::new(
        Config {
            sample_rate: frames(48_000),
            channels: one,
            max_block_frames: 64.try_into().unwrap(),
            history_blocks: 2.try_into().unwrap(),
            max_receivers: one,
        },
        40,
    )
    .unwrap();
    let (owner, mut timer) = timer(programme.head(), 1);
    let id = timer.schedule(owner, 44, frames(4), None).unwrap();
    let cohort = programme.arm(one).unwrap();
    let mut out = [1.; 2];
    let range = programme.render(None, &mut out).unwrap();
    assert_eq!(timer.render(range, &mut out, None), Ok(None));
    programme.suspend(cohort).unwrap();
    let range = programme.render(None, &mut out).unwrap();
    let end = timer.render(range, &mut out, None).unwrap().unwrap();
    assert_eq!((end.timer(), end.frame()), (id, 44));
    assert_eq!(programme.presented_through(), None);
}

#[test]
fn resume_from_full_ambience_with_bounded_recovery() {
    let (owner, mut timer) = timer(0, 1);
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    let id = timer.schedule(owner, 3, frames(3), Some(local)).unwrap();
    let mut out = [1.; 3];
    assert_eq!(
        timer.render(0..3, &mut out, Some(local.block(0, &[-1.; 3]))),
        Ok(None)
    );
    timer.cancel(owner, id).unwrap();
    let mut out = [1.; 5];
    assert_eq!(
        timer.render(3..8, &mut out, Some(local.block(3, &[-1.; 5]))),
        Ok(None)
    );
    assert_eq!(out, [-1., -0.5, 0., 0.5, 1.]);
}

#[test]
fn ambience_block_type_is_borrowed() {
    fn require_borrowed(_: AmbienceBlock<'_>) {}
    let (owner, _) = timer(0, 1);
    let local = LocalAmbience::from_approved_input(owner).unwrap();
    require_borrowed(local.block(0, &[0.]));
}
