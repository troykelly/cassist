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

/// A server and a client. The client knows these keys.
fn meet(
    suite: Suite,
    server_key: &Key,
    known: &[Key],
    prologues: [&[u8]; 2],
    is_first: bool,
) -> Result<(Session, Session, Outcome)> {
    let (server, client) = (identity(1), identity(2));
    let (begun, one) = begin(
        suite,
        &server,
        client.id(),
        server_key,
        prologues[0],
        is_first,
    )?;
    let find = |kind, id| {
        let fits = |key: &&Key| key.kind == kind && key_id(&key.psk) == id;
        known.iter().find(fits).map(|key| key.psk.clone())
    };
    let (theirs, two) = answer(
        suite,
        &client,
        server.id(),
        prologues[1],
        is_first,
        &one,
        find,
    )?;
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
                meet(*suite, &key, &known, [b"same"; 2], true).unwrap();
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
            let met = meet(*suite, &lost, &known, [b"same"; 2], true).unwrap();
            let (mut ours, mut theirs, outcome) = met;
            assert_eq!(outcome, Outcome::KeyUnknown);
            assert_eq!(
                (ours.kind(), theirs.kind()),
                (KeyKind::Sentinel, KeyKind::Sentinel)
            );
            assert_eq!(pass(&mut ours, &mut theirs, b"hello").unwrap(), b"hello");
            // Never in a later handshake of the same connection.
            assert!(meet(*suite, &lost, &known, [b"same"; 2], false).is_err());
        }
    }
}

#[test]
fn whatever_was_changed_on_the_way_is_noticed() {
    let open = Key::open();
    assert!(meet(Suite::AesGcm, &open, &[], [b"one", b"other"], true).is_err());

    // Somebody else than the one whose id was named, on either side.
    let (server, client) = (identity(1), identity(2));
    let suite = Suite::ChaChaPoly;
    let (_, one) = begin(suite, &server, client.id(), &open, b"", true).unwrap();
    let none = |_: KeyKind, _: Raw<32>| None;
    for (ours, theirs) in [
        (identity(3), server.id()),
        (client.clone(), identity(3).id()),
    ] {
        assert!(answer(suite, &ours, theirs, b"", true, &one, none).is_err());
    }
    for place in 0..one.len() {
        let mut broken = one.clone();
        broken[place] ^= 1;
        assert!(answer(suite, &client, server.id(), b"", true, &broken, none).is_err());
    }
    for place in [0, 31, 32, 49] {
        let (begun, one) = begin(suite, &server, client.id(), &open, b"", true).unwrap();
        let (_, mut two) = answer(suite, &client, server.id(), b"", true, &one, none).unwrap();
        two[place] ^= 1;
        assert!(begun.finish(&two).is_err(), "{place}");
    }

    let (mut ours, mut theirs, _) = meet(suite, &open, &[], [b""; 2], true).unwrap();
    let (mut sealed, mut plain) = (Vec::new(), Vec::new());
    ours.seal(b"a", b"b", false, &mut sealed).unwrap();
    theirs.open(&sealed, &mut plain).unwrap();
    assert_eq!(
        theirs.open(&sealed, &mut plain),
        Err(Broken),
        "the same once more"
    );
    for length in [0, 15, MAX_MESSAGE + 1] {
        assert_eq!(theirs.open(&vec![0; length], &mut plain), Err(Broken));
    }
}

/// §7.8: from the open key to that of a pairing, on the same connection.
#[test]
fn a_connection_can_change_its_keys() {
    let open = Key::open();
    let (first, _, _) = meet(Suite::AesGcm, &open, &[], [b"init"; 2], true).unwrap();
    let paired = key(KeyKind::LongTerm, 9);
    let hash = first.hash();
    let known = [paired.clone()];
    let met = meet(Suite::AesGcm, &paired, &known, [&hash; 2], false).unwrap();
    let (mut ours, mut theirs, outcome) = met;
    assert_eq!(
        (outcome, ours.kind()),
        (Outcome::Matched, KeyKind::LongTerm)
    );
    assert_ne!(ours.hash(), hash);
    assert_eq!(pass(&mut ours, &mut theirs, b"new").unwrap(), b"new");
}
