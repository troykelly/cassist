// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::sendspin::wire::{
    client::{Access, PlayerSupport, VisualizerSupport},
    pair::{CodeFormat, Dynamic, Lasting, OutChannel},
    Id, Raw, Roles,
};

const PLAY: &[Activity] = &[Activity::Playback];
const PAIR: &[Activity] = &[Activity::Pairing];
const BOTH: &[Activity] = &[Activity::Playback, Activity::Pairing];
const NONE: &[Activity] = &[];

fn set(activities: &[Activity]) -> Set<Activity> {
    Set::of(activities)
}

/// The table of §10.7, line by line.
#[test]
fn the_key_decides_what_is_allowed() {
    for (key, is_open, allowed) in [
        (KeyKind::LongTerm, false, &[NONE, PLAY][..]),
        (KeyKind::LongTerm, true, &[NONE, PLAY]),
        (KeyKind::Pairing, false, &[NONE, PAIR]),
        (KeyKind::Pairing, true, &[NONE, PAIR, PLAY, BOTH]),
        (KeyKind::Sentinel, false, &[NONE, PAIR]),
        (KeyKind::Sentinel, true, &[NONE, PAIR, PLAY, BOTH]),
    ] {
        for activities in [NONE, PLAY, PAIR, BOTH] {
            let found = is_allowed(key, is_open, set(activities));
            assert_eq!(
                found,
                allowed.contains(&activities),
                "{key:?} {is_open} {activities:?}"
            );
        }
    }
    assert!(can_play(KeyKind::LongTerm, false, set(NONE)));
    assert!(!can_play(KeyKind::Sentinel, false, set(NONE)));
    assert!(can_play(KeyKind::Sentinel, true, set(PAIR)));
}

fn methods() -> Methods {
    Methods {
        pairing_psk: Lasting::default(),
        static_pairing_code: None,
        dynamic_pairing_code: Some(Dynamic {
            out_channels: Set::of(&[OutChannel::Speaker]),
            formats: Set::of(&[CodeFormat::Digits]),
        }),
    }
}

fn activate(activities: &[Activity], roles: Option<&[Role]>, way: Option<Method>) -> Activate {
    Activate {
        activities: set(activities),
        active_roles: roles.map(Roles::of),
        pairing: way.map(|method| Choice {
            method,
            format: (method == Method::DynamicCode).then_some(CodeFormat::Digits),
        }),
    }
}

#[test]
fn an_activation_is_refused_for_the_right_reason() {
    let methods = methods();
    let judge = |key, is_open, activate: &Activate| {
        let offer = Offer {
            key,
            is_open,
            roles: Set::of(&[Role::Player, Role::Metadata]),
            methods: &methods,
        };
        offer.judge(Active::default(), activate).map(|_| ())
    };
    let player = Some(&[Role::Player][..]);
    let (paired, pairing, open) = (KeyKind::LongTerm, KeyKind::Pairing, KeyKind::Sentinel);
    let digits = Some(Method::DynamicCode);

    // The example of the specification.
    let play = activate(PLAY, player, None);
    assert_eq!(judge(open, false, &play), Err(Refused::PairingRequired));
    assert_eq!(judge(open, true, &play), Ok(()));
    assert_eq!(judge(paired, false, &play), Ok(()));
    // Roles without playback need a connection that could play.
    let ready = activate(NONE, player, None);
    assert_eq!(judge(open, false, &ready), Err(Refused::PairingRequired));
    assert_eq!(judge(paired, false, &ready), Ok(()));
    // A role that nobody offered: letting everybody in would not help.
    let source = activate(PLAY, Some(&[Role::Source]), None);
    assert_eq!(judge(open, false, &source), Err(Refused::Unauthorized));
    assert_eq!(judge(paired, false, &source), Err(Refused::Unauthorized));
    let mut newer = activate(PLAY, player, None);
    newer.active_roles.as_mut().unwrap().others = 1;
    assert_eq!(judge(paired, false, &newer), Err(Refused::Unauthorized));

    let pair = activate(PAIR, Some(&[]), digits);
    assert_eq!(judge(open, false, &pair), Ok(()));
    assert_eq!(judge(paired, false, &pair), Err(Refused::Unauthorized));
    // Each key has its own ways.
    assert_eq!(
        judge(pairing, false, &pair),
        Err(Refused::MethodNotSupported)
    );
    let psk = activate(PAIR, Some(&[]), Some(Method::Psk));
    assert_eq!(judge(pairing, false, &psk), Ok(()));
    assert_eq!(judge(open, false, &psk), Err(Refused::MethodNotSupported));
    // Not offered: the way, and the form of the code.
    let fixed = activate(PAIR, Some(&[]), Some(Method::StaticCode));
    assert_eq!(judge(open, false, &fixed), Err(Refused::MethodNotSupported));
    let mut picture = pair.clone();
    picture.pairing.as_mut().unwrap().format = Some(CodeFormat::QrCode);
    assert_eq!(
        judge(open, false, &picture),
        Err(Refused::MethodNotSupported)
    );
    // Wrong in two ways: opening the client would not make it right, so it is not that.
    let both = activate(BOTH, player, Some(Method::Psk));
    assert_eq!(judge(open, false, &both), Err(Refused::Unauthorized));
}

#[test]
fn roles_stay_as_long_as_the_connection_can_play() {
    let methods = methods();
    let offer = |is_open| Offer {
        key: KeyKind::Sentinel,
        is_open,
        roles: Set::of(&[Role::Player]),
        methods: &methods,
    };
    let before = Active {
        activities: set(PLAY),
        roles: Set::of(&[Role::Player]),
    };
    let quiet = activate(NONE, None, None);
    let after = offer(true).judge(before, &quiet).unwrap();
    assert_eq!((after.activities, after.roles), (set(NONE), before.roles));
    // Not refused, but the roles are gone.
    let after = offer(false).judge(before, &quiet).unwrap();
    assert_eq!(after, Active::default());
    // The first one without roles has none.
    let first = offer(true).judge(Active::default(), &quiet).unwrap();
    assert!(first.roles.is_empty());
    let none = activate(PLAY, Some(&[]), None);
    assert!(offer(true).judge(before, &none).unwrap().roles.is_empty());
}

fn server(number: u8) -> Id {
    Raw([number; 32])
}

fn keep(displaced: &[u64]) -> Verdict {
    Verdict::Keep {
        displaced: displaced.to_vec(),
    }
}

#[test]
fn with_one_place_the_more_important_server_gets_it() {
    // What is there, what comes, and whether that wins.
    for (old, new, wins) in [
        (NONE, PLAY, true),
        (NONE, PAIR, true),
        (NONE, NONE, false),
        (PAIR, NONE, false),
        (PAIR, PAIR, true),
        (PAIR, PLAY, true),
        (PLAY, NONE, false),
        (PLAY, PAIR, false),
        (PLAY, PLAY, true),
        (PLAY, BOTH, true),
        (BOTH, PLAY, true),
    ] {
        let mut admission = Admission::new(1, None);
        assert_eq!(admission.activate(1, server(1), set(old)), keep(&[]));
        let verdict = admission.activate(2, server(2), set(new));
        let expected = if wins { keep(&[1]) } else { Verdict::Reject };
        assert_eq!(verdict, expected, "{old:?} {new:?}");
        let played = new.contains(&Activity::Playback) && wins;
        let before = old.contains(&Activity::Playback).then_some(server(1));
        let last = if played { Some(server(2)) } else { before };
        assert_eq!(admission.last_playback(), last);
    }
}

#[test]
fn of_two_idle_servers_the_last_that_played_stays() {
    let mut admission = Admission::new(1, Some(server(2)));
    assert_eq!(admission.activate(1, server(1), set(NONE)), keep(&[]));
    assert_eq!(admission.activate(2, server(2), set(NONE)), keep(&[1]));
    assert_eq!(admission.activate(3, server(1), set(NONE)), Verdict::Reject);
}

#[test]
fn a_pairing_that_runs_is_not_disturbed() {
    let mut admission = Admission::new(1, None);
    admission.activate(1, server(1), set(PAIR));
    admission.set_busy(1, true);
    assert_eq!(admission.activate(2, server(2), set(PLAY)), Verdict::Reject);
    // Only the same server may, as its old connection is dead then.
    assert_eq!(admission.activate(3, server(1), set(NONE)), keep(&[1]));
    admission.set_busy(3, true);
    admission.set_busy(3, false);
    assert_eq!(admission.activate(4, server(2), set(PLAY)), keep(&[3]));

    // Another activation on the same connection ends the pairing by itself.
    let mut admission = Admission::new(1, None);
    admission.activate(1, server(1), set(PAIR));
    admission.set_busy(1, true);
    assert_eq!(admission.activate(1, server(1), set(PAIR)), keep(&[]));
    assert_eq!(admission.activate(2, server(2), set(PLAY)), keep(&[1]));
}

/// With room for more, and without the same activity.
#[test]
fn the_same_server_has_one_connection() {
    for (old, new) in [(NONE, PLAY), (PLAY, NONE), (PLAY, PAIR)] {
        let mut admission = Admission::new(3, None);
        admission.activate(1, server(1), set(old));
        let verdict = admission.activate(2, server(1), set(new));
        assert_eq!(verdict, keep(&[1]), "{old:?} {new:?}");
    }
}

#[test]
fn a_full_client_makes_room_by_its_idle_connections() {
    let mut admission = Admission::new(2, None);
    admission.activate(1, server(1), set(NONE));
    admission.activate(2, server(2), set(PLAY));
    assert_eq!(admission.activate(3, server(3), set(PAIR)), keep(&[1]));
    // All that are idle, as the specification says.
    let mut admission = Admission::new(2, None);
    admission.activate(1, server(1), set(NONE));
    admission.activate(2, server(2), set(NONE));
    assert_eq!(admission.activate(3, server(3), set(PAIR)), keep(&[1, 2]));
}

#[test]
fn with_more_places_only_the_same_activity_is_a_conflict() {
    let mut admission = Admission::new(3, None);
    assert_eq!(admission.activate(1, server(1), set(PLAY)), keep(&[]));
    assert_eq!(admission.activate(2, server(2), set(PAIR)), keep(&[]));
    assert_eq!(admission.activate(3, server(3), set(NONE)), keep(&[]));
    // Full: a new one takes the place of an idle one, if it is worth more.
    assert_eq!(admission.activate(4, server(4), set(NONE)), Verdict::Reject);
    assert_eq!(admission.activate(5, server(5), set(PLAY)), keep(&[1]));
    // 5 has the place of 1, so it is still full.
    assert_eq!(admission.activate(6, server(6), set(NONE)), Verdict::Reject);
    // One that is let in already can take the activity of another.
    assert_eq!(admission.activate(3, server(3), set(PLAY)), keep(&[5]));
    // Two at once. One of them is busy, so it loses, and has to go.
    admission.set_busy(2, true);
    assert_eq!(admission.activate(3, server(3), set(BOTH)), Verdict::Reject);
    assert_eq!(admission.activate(7, server(7), set(PLAY)), keep(&[]));
    // Full again, and nobody is idle.
    let mut full = Admission::new(2, None);
    full.activate(1, server(1), set(PLAY));
    full.activate(2, server(2), set(PAIR));
    assert_eq!(full.activate(3, server(3), set(NONE)), Verdict::Reject);
}

/// Whatever comes in any order: never two that play or two that pair, never more than there is
/// room for, and nobody goes without being told.
#[test]
fn at_random_the_promises_hold() {
    let mut dice = 0x5eed_u64;
    let mut throw = |sides: u64| {
        dice ^= dice << 13;
        dice ^= dice >> 7;
        dice ^= dice << 17;
        dice % sides
    };
    for round in 0..2_000 {
        let most = 1 + (round % 3) as usize;
        let mut admission = Admission::new(most, None);
        let mut inside = std::collections::BTreeSet::new();
        for step in 0..30 {
            let connection = if throw(2) == 0 { step } else { throw(step + 1) };
            let activities = [NONE, PLAY, PAIR, BOTH][throw(4) as usize];
            // A connection always belongs to the same server.
            let id = server((connection % 4) as u8);
            match admission.activate(connection, id, set(activities)) {
                Verdict::Keep { displaced } => {
                    for gone in displaced {
                        assert!(inside.remove(&gone));
                    }
                    inside.insert(connection);
                }
                Verdict::Reject => {
                    inside.remove(&connection);
                }
            }
            if throw(3) == 0 {
                admission.set_busy(connection, true);
            }
            let kept: std::collections::BTreeSet<_> = admission
                .kept_for_test()
                .map(|(number, _)| number)
                .collect();
            assert_eq!(kept, inside);
            assert!(kept.len() <= most);
            for activity in [Activity::Playback, Activity::Pairing] {
                let with = admission
                    .kept_for_test()
                    .filter(|(_, all)| all.has(activity));
                assert!(with.count() <= 1);
            }
        }
    }
}

fn hello(is_open: bool) -> Hello {
    Hello {
        name: Default::default(),
        device_info: None,
        supported_roles: Roles::of(&[Role::Player, Role::Source, Role::Visualizer, Role::Color]),
        player: Some(PlayerSupport {
            supported_formats: Vec::new(),
            buffer_capacity: 1,
        }),
        visualizer: Some(VisualizerSupport { buffer_capacity: 1 }),
        supported_pair_methods: methods(),
        unpaired_access: Access { enabled: is_open },
    }
}

#[test]
fn a_server_uses_only_what_its_owner_allowed() {
    let all = hello(true).supported_roles.known;
    let none = Set::default();
    let without = all.without(Set::of(&[Role::Source]));
    let plain = Trust::Approved { source: false };
    let explicit = Trust::Approved { source: true };
    for (trust, key, is_open, expected) in [
        (Trust::Unknown, KeyKind::Sentinel, true, none),
        (plain, KeyKind::Sentinel, true, without),
        (explicit, KeyKind::Sentinel, true, all),
        (explicit, KeyKind::Pairing, true, all),
        (explicit, KeyKind::Sentinel, false, none),
        (Trust::Paired, KeyKind::LongTerm, false, all),
        // The client does not know the pairing any more: never on without it.
        (Trust::Paired, KeyKind::Sentinel, true, none),
        (Trust::Paired, KeyKind::Pairing, true, none),
    ] {
        let roles = roles_for(trust, key, &hello(is_open), |_| true);
        assert_eq!(roles, expected, "{trust:?} {key:?} {is_open}");
    }
    let paired =
        |hello: &Hello, plays| roles_for(Trust::Paired, KeyKind::LongTerm, hello, |_| plays);
    assert!(!paired(&hello(false), false).has(Role::Player));
    let bare = Hello {
        player: None,
        visualizer: None,
        ..hello(false)
    };
    assert_eq!(paired(&bare, true), Set::of(&[Role::Source, Role::Color]));
}

#[test]
fn a_server_comes_back_only_where_it_is_wanted() {
    for (reason, expected) in [
        (Farewell::AnotherServer, Return::No),
        (Farewell::Shutdown, Return::Yes),
        (Farewell::Restart, Return::Yes),
        (Farewell::UserRequest, Return::No),
        (Farewell::Unauthorized, Return::No),
        (Farewell::PairingRequired, Return::ToPair),
        (Farewell::ConcurrentAttempt, Return::Later),
        (Farewell::Unpaired, Return::No),
    ] {
        assert_eq!(
            comes_back(End::Goodbye(Some(reason))),
            expected,
            "{reason:?}"
        );
    }
    assert_eq!(comes_back(End::Goodbye(None)), Return::No);
    for (activities, expected) in [
        (NONE, Return::Yes),
        (PLAY, Return::Yes),
        (BOTH, Return::Yes),
        (PAIR, Return::No),
    ] {
        assert_eq!(comes_back(End::Lost(set(activities))), expected);
    }
}
