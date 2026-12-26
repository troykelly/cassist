// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::sendspin::wire::Word;

fn identity(number: u8) -> Identity {
    Identity::new(Secret([number; 32]))
}

fn key(kind: KeyKind, number: u8) -> Key {
    Key {
        kind,
        psk: Secret([number; 32]),
    }
}

/// The first handshake, with this in the clear.
fn clear(text: &[u8]) -> Before<'_> {
    Before::Clear {
        client_init: text,
        server_init: b"server",
    }
}

const NOTHING: Known = Known {
    pairing: None,
    servers: &[],
};

/// A server and a client. The client knows these keys, those of servers from this very one.
fn meet(
    suite: Suite,
    server_key: &Key,
    known: &[Key],
    before: [Before; 2],
) -> Result<(Session, Session, Outcome)> {
    let (server, client) = (identity(1), identity(2));
    let (begun, one) = begin(suite, &server, client.id(), server_key, before[0])?;
    let of = |kind| known.iter().filter(move |key| key.kind == kind);
    let servers: Vec<_> = of(KeyKind::LongTerm)
        .map(|key| (server.id(), &key.psk))
        .collect();
    let known = Known {
        pairing: of(KeyKind::Pairing).next().map(|key| &key.psk),
        servers: &servers,
    };
    let (theirs, two) = answer(suite, &client, server.id(), before[1], &one, &known)?;
    let (ours, outcome) = begun.finish(&two)?;
    Ok((ours, theirs, outcome))
}

fn pass(from: &mut Session, to: &mut Session, text: &[u8]) -> Result<Vec<u8>> {
    let (mut sealed, mut plain) = (Vec::new(), Vec::new());
    from.seal(&text[..1], &text[1..], false, &mut sealed)?;
    assert!(!sealed.windows(text.len()).any(|part| part == text));
    to.open(&sealed, &mut plain)?;
    Ok(plain)
}

/// The numbers that the specification publishes (§7.4).
#[test]
fn the_open_key_has_the_published_name() {
    let id = "185b15f6d2da4909bd1dc156a4ab206103abef0153bcd52d926170b95cf7ce8a";
    let hex: String = key_id(&sentinel())
        .0
        .map(|byte| format!("{byte:02x}"))
        .concat();
    assert_eq!(hex, id);
    let text = "GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo";
    assert_eq!(key_id(&sentinel()).text(), text);
}

/// RFC 7748, 6.1.
#[test]
fn an_identity_is_an_ordinary_key() {
    let hex = |text: &str| -> [u8; 32] {
        std::array::from_fn(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).unwrap())
    };
    let private = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let public = hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
    assert_eq!(Identity::new(Secret(private)).id(), Raw(public));
}

/// All else is the same each time, so only the random numbers of the system can make a difference.
/// Each message begins with the public side of the key that was made for it, in the clear.
#[test]
fn each_handshake_has_new_keys_of_its_own() {
    let (server, client) = (identity(1), identity(2));
    for suite in Suite::ALL {
        let mut seen: Vec<[u8; 32]> = Vec::new();
        for _ in 0..4 {
            let key = Key::open();
            let (_, one) = begin(*suite, &server, client.id(), &key, clear(b"same")).unwrap();
            let answered = answer(*suite, &client, server.id(), clear(b"same"), &one, &NOTHING);
            let (_, two) = answered.unwrap();
            for message in [&one, &two] {
                let public: [u8; 32] = message[..32].try_into().unwrap();
                assert!(public != [0; 32] && !seen.contains(&public));
                seen.push(public);
            }
        }
    }
}

#[test]
fn both_ciphers_carry_messages_in_both_directions() {
    for suite in Suite::ALL {
        for key in [
            Key::open(),
            key(KeyKind::Pairing, 7),
            key(KeyKind::LongTerm, 8),
        ] {
            let known = [key.clone()];
            let (mut ours, mut theirs, outcome) =
                meet(*suite, &key, &known, [clear(b"same"); 2]).unwrap();
            assert_eq!(outcome, Outcome::Matched);
            assert_eq!((ours.kind(), theirs.kind()), (key.kind, key.kind));
            assert_eq!(ours.hash(), theirs.hash());
            for _ in 0..3 {
                assert_eq!(pass(&mut ours, &mut theirs, b"to you").unwrap(), b"to you");
                assert_eq!(pass(&mut theirs, &mut ours, b"to me").unwrap(), b"to me");
            }
            // The longest one, and one byte more.
            let long = vec![5; MAX_MESSAGE - TAG];
            assert_eq!(pass(&mut ours, &mut theirs, &long).unwrap(), long);
            let mut sealed = Vec::new();
            assert_eq!(ours.seal(&[1], &long, true, &mut sealed), Err(Broken));
        }
    }
}

#[test]
fn a_key_that_the_client_does_not_know_is_noticed() {
    for suite in Suite::ALL {
        let lost = key(KeyKind::LongTerm, 7);
        // Not there, and there as another kind.
        for known in [
            vec![],
            vec![key(KeyKind::Pairing, 7)],
            vec![key(KeyKind::LongTerm, 8)],
        ] {
            let met = meet(*suite, &lost, &known, [clear(b"same"); 2]).unwrap();
            let (mut ours, mut theirs, outcome) = met;
            assert_eq!(outcome, Outcome::KeyUnknown);
            assert_eq!(
                (ours.kind(), theirs.kind()),
                (KeyKind::Sentinel, KeyKind::Sentinel)
            );
            assert_eq!(pass(&mut ours, &mut theirs, b"hello").unwrap(), b"hello");
            // Never in a later handshake of the same connection.
            assert!(meet(
                *suite,
                &lost,
                &known,
                [Before::Handshake { hash: [1; 32] }; 2]
            )
            .is_err());
        }
    }
}

#[test]
fn whatever_was_changed_on_the_way_is_noticed() {
    let open = Key::open();
    assert!(meet(Suite::AesGcm, &open, &[], [clear(b"one"), clear(b"other")]).is_err());
    let other = Before::Clear {
        client_init: b"one",
        server_init: b"other",
    };
    assert!(meet(Suite::AesGcm, &open, &[], [clear(b"one"), other]).is_err());

    // Somebody else than the one whose id was named, on either side.
    let (server, client) = (identity(1), identity(2));
    let suite = Suite::ChaChaPoly;
    let (_, one) = begin(suite, &server, client.id(), &open, clear(b"")).unwrap();
    for (ours, theirs) in [
        (identity(3), server.id()),
        (client.clone(), identity(3).id()),
    ] {
        assert!(answer(suite, &ours, theirs, clear(b""), &one, &NOTHING).is_err());
    }
    for place in 0..one.len() {
        let mut broken = one.clone();
        broken[place] ^= 1;
        assert!(answer(suite, &client, server.id(), clear(b""), &broken, &NOTHING).is_err());
    }
    for place in [0, 31, 32, 49] {
        let (begun, one) = begin(suite, &server, client.id(), &open, clear(b"")).unwrap();
        let (_, mut two) = answer(suite, &client, server.id(), clear(b""), &one, &NOTHING).unwrap();
        two[place] ^= 1;
        assert!(begun.finish(&two).is_err(), "{place}");
    }
}

/// Found in review: `snow` itself would go on after a failure, as if nothing had happened.
#[test]
fn one_failure_ends_a_connection_for_good() {
    for suite in Suite::ALL {
        let met = || meet(*suite, &Key::open(), &[], [clear(b""); 2]).unwrap();
        // The same once more, one bit changed, too short, too long.
        for bad in 0..5 {
            let (mut ours, mut theirs, _) = met();
            let (mut first, mut next, mut plain) = (Vec::new(), Vec::new(), Vec::new());
            ours.seal(b"a", b"b", false, &mut first).unwrap();
            ours.seal(b"c", b"d", false, &mut next).unwrap();
            theirs.open(&first, &mut plain).unwrap();
            assert_eq!(plain, b"ab");
            let mut changed = next.clone();
            changed[0] ^= 1;
            let bad = match bad {
                0 => first,
                1 => changed,
                2 => Vec::new(),
                3 => vec![0; TAG - 1],
                _ => vec![0; MAX_MESSAGE + 1],
            };
            assert_eq!(theirs.open(&bad, &mut plain), Err(Broken));
            assert!(plain.is_empty(), "nothing of the message before");
            // The one that would have been right, and the other direction.
            assert_eq!(theirs.open(&next, &mut plain), Err(Broken));
            assert!(plain.is_empty());
            let mut sealed = vec![1];
            assert_eq!(theirs.seal(b"a", b"b", false, &mut sealed), Err(Broken));
            assert!(sealed.is_empty() && !theirs.wants_new_keys());
        }
        // And after a failure to write.
        let (mut ours, mut theirs, _) = met();
        let mut sealed = Vec::new();
        theirs.seal(b"a", b"b", false, &mut sealed).unwrap();
        let long = vec![0; MAX_MESSAGE];
        assert_eq!(ours.seal(b"", &long, false, &mut Vec::new()), Err(Broken));
        assert_eq!(ours.open(&sealed, &mut Vec::new()), Err(Broken));
    }
}

/// Found in review: with AES, 2 to the power of 32 messages under one key are the most.
#[test]
fn a_key_is_not_used_for_ever() {
    for (suite, most) in [(Suite::AesGcm, 1 << 32), (Suite::ChaChaPoly, u64::MAX)] {
        let (mut ours, mut theirs, _) = meet(suite, &Key::open(), &[], [clear(b""); 2]).unwrap();
        assert!(!ours.wants_new_keys());
        // `snow` lets only the number for receiving be set, so whoever sends has to stop at the
        // same place by its own count.
        ours.most = 2;
        assert!(pass(&mut ours, &mut theirs, b"one").is_ok());
        assert!(ours.wants_new_keys() && !theirs.wants_new_keys());
        assert!(pass(&mut ours, &mut theirs, b"two").is_ok());
        assert_eq!(ours.seal(b"a", b"b", false, &mut Vec::new()), Err(Broken));

        let receiving = |session: &mut Session, number| {
            let transport = session.transport.as_mut().unwrap();
            transport.set_receiving_nonce(number);
        };
        receiving(&mut theirs, most / 2 - 1);
        assert!(!theirs.wants_new_keys());
        receiving(&mut theirs, most / 2);
        assert!(theirs.wants_new_keys());
        receiving(&mut theirs, most);
        assert_eq!(theirs.open(&[0; 20], &mut Vec::new()), Err(Broken));

        assert_eq!((MOST_AES, MOST_CHACHA), (1 << 32, u64::MAX));
    }
}

/// §7.8: from the open key to that of a pairing, on the same connection.
#[test]
fn a_connection_can_change_its_keys() {
    let open = Key::open();
    let (first, _, _) = meet(Suite::AesGcm, &open, &[], [clear(b"init"); 2]).unwrap();
    let paired = key(KeyKind::LongTerm, 9);
    let hash = first.hash();
    let known = [paired.clone()];
    let met = meet(
        Suite::AesGcm,
        &paired,
        &known,
        [Before::Handshake { hash }; 2],
    )
    .unwrap();
    let (mut ours, mut theirs, outcome) = met;
    assert_eq!(
        (outcome, ours.kind()),
        (Outcome::Matched, KeyKind::LongTerm)
    );
    assert_ne!(ours.hash(), hash);
    assert_eq!(pass(&mut ours, &mut theirs, b"new").unwrap(), b"new");
}

/// Which key a client answers with, in the first handshake and in a later one (§7.4, §7.5). Found
/// in review: a key that was made with another server is no lost pairing. Somebody has mixed
/// something up, or pretends to, so not even the open key may be used then.
#[test]
fn a_client_answers_only_with_the_key_that_is_meant() {
    use KeyKind::{LongTerm, Pairing, Sentinel};
    let (server, client) = (identity(1), identity(2));
    let (named, other) = (Secret([7; 32]), Secret([8; 32]));
    let ours = (server.id(), &named);
    let theirs = (identity(3).id(), &named);
    for suite in Suite::ALL {
        for before in [clear(b""), Before::Handshake { hash: [5; 32] }] {
            let kind = |kind, pairing, servers: &[(Id, &Secret)]| {
                let psk = named.clone();
                let (_, one) =
                    begin(*suite, &server, client.id(), &Key { kind, psk }, before).unwrap();
                let known = Known { pairing, servers };
                let answered = answer(*suite, &client, server.id(), before, &one, &known);
                answered.map(|(session, _)| session.kind())
            };
            // A key that is not known: only the first handshake goes on.
            let missing = match before {
                Before::Clear { .. } => Ok(Sentinel),
                Before::Handshake { .. } => Err(Broken),
            };
            assert_eq!(kind(LongTerm, None, &[ours]), Ok(LongTerm));
            assert_eq!(kind(LongTerm, None, &[theirs, ours]), Ok(LongTerm));
            assert_eq!(kind(LongTerm, None, &[]), missing);
            assert_eq!(kind(LongTerm, None, &[(server.id(), &other)]), missing);
            assert_eq!(kind(LongTerm, None, &[theirs]), Err(Broken));
            let mixed = [(server.id(), &other), theirs];
            assert_eq!(kind(LongTerm, None, &mixed), Err(Broken));
            assert_eq!(kind(Pairing, Some(&named), &[]), Ok(Pairing));
            assert_eq!(kind(Pairing, Some(&other), &[]), missing);
            // Here, but as another kind. That is as good as not here.
            assert_eq!(kind(LongTerm, Some(&named), &[]), missing);
            assert_eq!(kind(Pairing, None, &[ours]), missing);
            // Said to be the open one, and it is not.
            assert_eq!(kind(Sentinel, Some(&named), &[ours]), missing);
        }
    }
}
