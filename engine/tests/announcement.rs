use cassist_engine::{
    announcement::{Error, Limits, Mixer},
    Config, Input, Programme,
};
use std::num::{NonZeroU32, NonZeroUsize};

fn nz(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

fn limits(channels: usize) -> Limits {
    Limits {
        channels: nz(channels),
        max_block_frames: nz(480),
        max_announcements: nz(2),
        max_clip_frames: nz(480),
        attack_frames: NonZeroU32::new(2).unwrap(),
        release_frames: NonZeroU32::new(4).unwrap(),
    }
}

#[test]
fn mixes_stereo_on_programme_clock_and_restores_to_current_base() {
    let mut programme = Programme::new(
        Config {
            sample_rate: NonZeroU32::new(48_000).unwrap(),
            channels: nz(2),
            max_block_frames: nz(8),
            history_blocks: nz(2),
            max_receivers: nz(1),
        },
        100,
    )
    .unwrap();
    let epoch = programme.select(40).unwrap();
    let cohort = programme.arm(nz(1)).unwrap();
    let mut mixer = Mixer::new(limits(2)).unwrap();
    let live = mixer.begin_live(programme.head()).unwrap();
    let clip = mixer
        .announce(live, 0.5, &[0.125, -0.125, 0.25, 0.0])
        .unwrap();
    let mut out = [0.0; 8];
    let frames = programme
        .render(
            Some(Input {
                epoch,
                start_frame: 40,
                samples: &[0.5, 0.5, 0.5, 0.5, 0.25, 0.25, 0.25, 0.25],
            }),
            &mut out,
        )
        .unwrap();
    assert_eq!(frames, 100..104);
    mixer.mix(live, frames.clone(), &mut out).unwrap();
    assert_eq!(
        out,
        [0.5, 0.25, 0.5, 0.25, 0.15625, 0.15625, 0.1875, 0.1875]
    );
    programme.presented(cohort, 0, frames).unwrap();
    assert_eq!(programme.checkpoint().unwrap().next_source_frame, 44);
    assert_eq!(mixer.cancel(live, clip), Err(Error::StaleAnnouncement));

    let mut rest = [-0.5; 6];
    mixer.mix(live, 104..107, &mut rest).unwrap();
    assert_eq!(rest, [-0.4375, -0.4375, -0.5, -0.5, -0.5, -0.5]);
}

#[test]
fn overlapping_ducks_use_deepest_target_and_remove_only_the_named_overlay() {
    let mut mixer = Mixer::new(limits(1)).unwrap();
    let live = mixer.begin_live(19).unwrap();
    let first = mixer.announce(live, 0.5, &[0.125; 8]).unwrap();
    let mut a = [0.5; 2];
    mixer.mix(live, 19..21, &mut a).unwrap();
    assert_eq!(a, [0.5, 0.375]);
    let second = mixer.announce(live, 0.0, &[0.25; 4]).unwrap();
    assert_eq!(mixer.announce(live, 0.0, &[0.25]), Err(Error::Capacity));
    let mut b = [0.5; 2];
    mixer.mix(live, 21..23, &mut b).unwrap();
    assert_eq!(b, [0.5, 0.375]);
    mixer.source_failed(live, second).unwrap();
    let mut c = [0.5; 2];
    mixer.mix(live, 23..25, &mut c).unwrap();
    assert_eq!(c, [0.1875, 0.25]);
    mixer.cancel(live, first).unwrap();
    let mut d = [0.25; 5];
    mixer.mix(live, 25..30, &mut d).unwrap();
    assert_eq!(d, [0.109375, 0.15625, 0.203125, 0.25, 0.25]);
    let reused = mixer.announce(live, 1.0, &[0.0625]).unwrap();
    assert_ne!(first, reused);
    assert_eq!(mixer.cancel(live, second), Err(Error::StaleAnnouncement));
    let mut e = [0.25; 2];
    mixer.mix(live, 30..32, &mut e).unwrap();
    assert_eq!(e, [0.3125, 0.25]);
}

#[test]
fn interruption_drops_all_overlays_but_cannot_affect_a_replacement_session() {
    let mut mixer = Mixer::new(limits(1)).unwrap();
    let live = mixer.begin_live(5).unwrap();
    let clip = mixer.announce(live, 0.0, &[0.125; 8]).unwrap();
    let overlapping = mixer.announce(live, 0.5, &[0.0625; 8]).unwrap();
    assert_eq!(mixer.begin_live(5), Err(Error::AlreadyLive));
    let mut other = Mixer::new(limits(1)).unwrap();
    let foreign = other.begin_live(5).unwrap();
    assert_eq!(mixer.end_live(foreign), Err(Error::StaleSession));
    assert_eq!(mixer.interrupt(foreign), Err(Error::StaleSession));
    let mut out = [0.5; 2];
    mixer.mix(live, 5..7, &mut out).unwrap();
    assert_eq!(out, [0.4375, 0.1875]);
    mixer.interrupt(live).unwrap(); // e.g. device loss; programme may continue
    let mut restored = [0.5; 4];
    mixer.mix(live, 7..11, &mut restored).unwrap();
    assert_eq!(restored, [0.125, 0.25, 0.375, 0.5]);
    assert_eq!(mixer.cancel(live, clip), Err(Error::StaleAnnouncement));
    assert_eq!(
        mixer.cancel(live, overlapping),
        Err(Error::StaleAnnouncement)
    );

    mixer.announce(live, 0.0, &[0.25; 2]).unwrap();
    let mut last = [0.5];
    mixer.mix(live, 11..12, &mut last).unwrap();
    assert_eq!(last, [0.5]);
    mixer.end_live(live).unwrap();
    let next = mixer.begin_live(12).unwrap();
    let next_clip = mixer.announce(next, 1.0, &[0.125]).unwrap();
    assert_eq!(mixer.cancel(live, next_clip), Err(Error::StaleSession));
    assert_eq!(mixer.cancel(next, clip), Err(Error::StaleAnnouncement));
    assert_eq!(mixer.source_failed(live, clip), Err(Error::StaleSession));
    assert_eq!(mixer.interrupt(live), Err(Error::StaleSession));
    assert_eq!(mixer.end_live(live), Err(Error::StaleSession));
    let mut next_out = [0.5; 2];
    mixer.mix(next, 12..14, &mut next_out).unwrap();
    assert_eq!(next_out, [0.625, 0.5]);
}

#[test]
fn repeated_interruption_preserves_recovery_and_clears_only_current_live_clips() {
    let mut mixer = Mixer::new(limits(1)).unwrap();
    let live = mixer.begin_live(0).unwrap();
    let mut other = Mixer::new(limits(1)).unwrap();
    let foreign = other.begin_live(0).unwrap();
    other.announce(foreign, 0.5, &[0.125; 2]).unwrap();

    mixer.announce(live, 0.0, &[0.25; 8]).unwrap();
    let mut block = [0.5; 2];
    mixer.mix(live, 0..2, &mut block).unwrap();
    assert_eq!(block, [0.5, 0.25]);
    mixer.interrupt(live).unwrap();
    let mut first = [0.5];
    mixer.mix(live, 2..3, &mut first).unwrap();
    assert_eq!(first, [0.125]);
    mixer.interrupt(live).unwrap();
    let mut rest = [0.5; 3];
    mixer.mix(live, 3..6, &mut rest).unwrap();
    assert_eq!(rest, [0.25, 0.375, 0.5]);
    mixer.interrupt(live).unwrap();

    let fresh = mixer.announce(live, 0.0, &[0.125; 4]).unwrap();
    assert_eq!(mixer.interrupt(foreign), Err(Error::StaleSession));
    let mut active = [0.5; 2];
    mixer.mix(live, 6..8, &mut active).unwrap();
    assert_eq!(active, [0.375, 0.125]);
    mixer.interrupt(live).unwrap();
    assert_eq!(mixer.cancel(live, fresh), Err(Error::StaleAnnouncement));
    let mut restored = [0.5; 4];
    mixer.mix(live, 8..12, &mut restored).unwrap();
    assert_eq!(restored, [0.125, 0.25, 0.375, 0.5]);

    let mut untouched = [0.5; 2];
    other.mix(foreign, 0..2, &mut untouched).unwrap();
    assert_eq!(untouched, [0.5, 0.375]);
}

#[test]
fn rejects_malformed_inputs_without_consuming_pcm_or_mutating_output() {
    let mut mixer = Mixer::new(limits(2)).unwrap();
    let live = mixer.begin_live(u64::MAX - 3).unwrap();
    assert_eq!(
        mixer.announce(live, -0.125, &[0.0; 2]),
        Err(Error::InvalidGain)
    );
    assert_eq!(
        mixer.announce(live, f32::NAN, &[0.0; 2]),
        Err(Error::InvalidGain)
    );
    for samples in [vec![], vec![0.0], vec![0.0, f32::INFINITY], vec![0.0; 962]] {
        assert_eq!(mixer.announce(live, 0.0, &samples), Err(Error::InvalidClip));
    }
    mixer.announce(live, 0.0, &[0.25, 0.125]).unwrap();
    let mut out = [0.5; 2];
    assert_eq!(
        mixer.mix(live, u64::MAX - 3..u64::MAX, &mut out),
        Err(Error::InvalidBlock)
    );
    assert_eq!(
        mixer.mix(live, u64::MAX - 2..u64::MAX - 1, &mut out),
        Err(Error::UnexpectedFrame)
    );
    assert_eq!(out, [0.5; 2]);
    mixer
        .mix(live, u64::MAX - 3..u64::MAX - 2, &mut out)
        .unwrap();
    assert_eq!(out, [0.5, 0.375]);
}

#[test]
fn cancel_before_render_leaves_primary_bit_exact_and_mixing_keeps_headroom() {
    let mut mixer = Mixer::new(limits(1)).unwrap();
    let live = mixer.begin_live(0).unwrap();
    let clip = mixer.announce(live, 0.0, &[1.0; 2]).unwrap();
    mixer.cancel(live, clip).unwrap();
    let mut output = [-0.0_f32, 0.75];
    mixer.mix(live, 0..2, &mut output).unwrap();
    assert_eq!(output.map(f32::to_bits), [-0.0_f32, 0.75].map(f32::to_bits));

    mixer.announce(live, 1.0, &[0.75, -0.75]).unwrap();
    mixer.announce(live, 1.0, &[0.75, -0.75]).unwrap();
    let mut output = [0.75, -0.75];
    mixer.mix(live, 2..4, &mut output).unwrap();
    assert_eq!(output, [2.25, -2.25]);
}

#[test]
fn partitioning_render_blocks_does_not_change_sample_envelope() {
    fn render(blocks: &[usize]) -> [f32; 10] {
        let mut mixer = Mixer::new(limits(1)).unwrap();
        let live = mixer.begin_live(0).unwrap();
        mixer.announce(live, 0.0, &[0.25; 3]).unwrap();
        mixer.announce(live, 0.5, &[0.125; 5]).unwrap();
        let mut output = [0.5; 10];
        let mut at = 0;
        for size in blocks {
            let end = at + size;
            mixer
                .mix(live, at as u64..end as u64, &mut output[at..end])
                .unwrap();
            at = end;
        }
        assert_eq!(at, output.len());
        output
    }
    // Two-frame attack to zero, two frames releasing toward half gain after
    // the deeper clip ends, then four frames from quarter gain back to unity.
    let expected = [
        0.625, 0.375, 0.375, 0.1875, 0.25, 0.21875, 0.3125, 0.40625, 0.5, 0.5,
    ];
    assert_eq!(render(&[10]), expected);
    assert_eq!(render(&[1, 2, 4, 3]), expected);
}
