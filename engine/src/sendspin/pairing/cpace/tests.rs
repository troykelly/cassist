// SPDX-License-Identifier: Apache-2.0
//! Most numbers come from draft-irtf-cfrg-cpace-21, appendix B.1.

use super::*;
use crate::sendspin::{
    pairing::{Channel, Client, ClientStep, Code, Server, ServerStep, Window},
    wire::{
        pair::{Choice, CodeFormat, Method, ServerFinalize},
        server::{KeyKind, Message},
        Word,
    },
};

fn hex<const N: usize>(text: &str) -> [u8; N] {
    assert_eq!(text.len(), 2 * N);
    std::array::from_fn(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).unwrap())
}

/// B.1.1 to B.1.5, step by step.
#[test]
fn the_numbers_of_the_draft_come_out() {
    let sid: [u8; 16] = hex("7e4b4791d6a8ef019b936c79fb7f2c57");
    let context = b"\x0bA_initiator\x0bB_responder";
    let point = generator(b"Password", context, &sid);
    let expected = hex("d04bf6d41f6a289632a2e929fa29bebd51092512a7829fdde7d314b62f05a73f");
    assert_eq!(*point, expected);
    let of = |scalar: &str| Run::new(Zeroizing::new(hex(scalar)), &point, b"");
    let a = of("21b4f4bd9e64ed355c3eb676a28ebedaf6d8f17bdc365995b319097153044080");
    let b = of("848b0779ff415f0af4ea14df9dd1d3c29ac41d836c7808896c4eba19c51ac40a");
    let share = hex("1d13c89278cdadd826f6d8d7f887701430f8380ddc17611cdd6dc989ce0c9f32");
    assert_eq!(a.share, share);
    let share = hex("248cccf6d5cdc3646f0ad593f9e6cef4e69d4945f8372e623512ecea32185623");
    assert_eq!(b.share, share);
    let shared = multiply(&a.scalar, &b.share).unwrap();
    let expected = hex("5b067effbdc0b2a0e1d907b21ebb25cfedb96a852179a847c37e43ee71322c6b");
    assert_eq!(*shared, expected);
    assert_eq!(multiply(&b.scalar, &a.share).unwrap(), shared);
    let server = with_lengths(&[&a.share, b"ADa"]);
    let client = with_lengths(&[&b.share, b"ADb"]);
    let key = intermediate_key(&sid, &shared, &server, &client);
    let expected: [u8; 64] = hex(concat!(
        "6e19b875f7a561d6b3ca3dbb9ef42ac55de3e717881018204b8922b4d5e53bb2",
        "aa82c300bea7b65d2b671da71922ddf6472301b79bc270adfa8bf413285f2263",
    ));
    assert_eq!(*key, expected);
}

/// One pairing with all its numbers.
struct Vector {
    code: Vec<u8>,
    scalars: [u8; 2],
    point: &'static str,
    /// Of the server, and of the client. So are the tags.
    shares: [&'static str; 2],
    key: &'static str,
    tags: [&'static str; 2],
    /// A key and a number, both 32 times 9, sealed with each cipher.
    aes: [&'static str; 2],
    chacha: [&'static str; 2],
}

/// With the `sid` and the names of Sendspin. The numbers come from another program, written in Python
/// for a review after the same two texts. They notice what both sides here would do wrong alike.
#[test]
fn the_numbers_of_another_program_come_out() {
    let channel = Channel {
        hash: std::array::from_fn(|at| at as u8),
        index: 1,
        key: KeyKind::Sentinel,
    };
    let sid = channel.sid(1);
    let vectors = [
        Vector {
            code: b"806729".to_vec(),
            scalars: [17, 34],
            point: "844df3761443be5a5989fae6d41e12dd5198ed6af38a148c079e56343ffea436",
            shares: [
                "54c2810af8fcfcfd5b927739f1ef4f22890c90e58b85dea3a2ae1262a840bc5a",
                "2b09264659283150c2246835fb1858d4d6ded1832446cd3e7d692b6605efb558",
            ],
            key: concat!(
                "58e110476583c7b84bcf0aebdf699b03b96ccdc1172d54d02b3a8d12400436c8",
                "e01572ab2c3f7ad79be60e1f8b817b49027e371da1d2d4f937bb558a02fd52d5",
            ),
            tags: [
                concat!(
                    "923c41fdd84424c4382fb57e5c7c5094a521b72f9565febc96c38fa8c8335558",
                    "c42756d96124528b1be3fe9e7448c1ccd16571cb3e72593b531cbd8d06270ec7",
                ),
                concat!(
                    "059367d119ab30777d4e5ec7bda92553f4e7f5d7e787e0725ffabaceeec9167e",
                    "0e2b5a2e15ce81036d9a7020bbd04b061a512595788d16ac883aa367698f883f",
                ),
            ],
            aes: [
                concat!(
                    "d3b538fca6cd6e0cedad48c9bfd4662f71fd3b463becdef453af6b8547a62f97",
                    "ebcff17cb3285c4574c302fbca2efd30",
                ),
                concat!(
                    "6bc0c6d677c080acc35d16468910b4366f773fd8a1cdf57a2bae77f6ecb10613",
                    "f59695c03c279aa6ac53ade0377355b6",
                ),
            ],
            chacha: [
                concat!(
                    "6430742b90adf1139be6678bada474e345ae5903278926a184a5015985da7865",
                    "49f7ab8428574323fc92992fde577d61",
                ),
                concat!(
                    "6f701e6b4be25a2c234261b2017dc87794b429b7588edef1179d4cb9ca002e3a",
                    "d8baa31208f2deab91b33d17e4c8a160",
                ),
            ],
        },
        Vector {
            code: (0..24).collect(),
            scalars: [51, 68],
            point: "3ec08b6e238656aef3968801e1dc1d7135dbcf80df402bbc244061c1bcc1d018",
            shares: [
                "8c88d446198950980f5b329c748c065eaf1201741cbe2a53f0e36e4584bd2350",
                "9edc3777660db116b535c327f418ba6973ac6037559238da15af3f1d305e1f53",
            ],
            key: concat!(
                "b50622d1c10614d3b2bec417eb716fc0b6f4d89bec9ea25202a335008947bb5e",
                "8b4607fe74e37a31080b90cbfeb3d84b3c84c583833f0d644088057eabe1ca78",
            ),
            tags: [
                concat!(
                    "c6d7161e6b08523992476a636176d93795407716dad3536af8dbaf6d1d937d29",
                    "61135cf9bdcd362df156a379a190e2571ad733e0d1ace693dee8af5b30c78df4",
                ),
                concat!(
                    "97e297ab9ed878c7405e3e4a44c4011b9ad90ab4ae83008da71e4128777eea03",
                    "e50c944edf4464a2b5ed39f4d14ba9191fe2d42a0aa436e1e58ef6321eb41b43",
                ),
            ],
            aes: [
                concat!(
                    "9bc1e10f5b5c41ec23f63ee74fa5bfea15428bdfcead2f421becd302b02e501b",
                    "a4bd7de5ba4e7e6728d9b58f76bb5c98",
                ),
                concat!(
                    "1635464fb8f8259ab7c881c214f3f0f77e88e5abdffa53dd117c0d839f49746b",
                    "44aaf75e444f28171574ae7bf9044be2",
                ),
            ],
            chacha: [
                concat!(
                    "cd132856b6f532e8d66ffb60c76bc5ce9f1172af95974e2549f3e42150eb5a5e",
                    "1f6b36bcec0d1ca0983ba1c7058ba20d",
                ),
                concat!(
                    "9231ae29fffaa645732dbbb91df896ef82309576693d570bfc98e0a4512b1deb",
                    "cb416d0c1f5dd98c673da35931b5dd72",
                ),
            ],
        },
    ];
    for vector in vectors {
        let point = generator(&vector.code, b"", &sid);
        assert_eq!(*point, hex(vector.point));
        let run = |scalar| Run::new(Zeroizing::new([scalar; 32]), &point, &sid);
        let [server, client] = vector.scalars.map(run);
        assert_eq!([server.share, client.share], vector.shares.map(hex));
        let shares = [Raw(client.share), Raw(server.share)];
        for (run, side, theirs) in [
            (server, Side::Server, shares[0]),
            (client, Side::Client, shares[1]),
        ] {
            let proof = Cpace(Suite::AesGcm).finish(run, side, theirs).unwrap();
            assert_eq!(*proof.key, hex(vector.key));
            assert_eq!(
                [proof.server_tag.0, proof.client_tag.0],
                vector.tags.map(hex)
            );
            for (suite, sealed) in [
                (Suite::AesGcm, vector.aes),
                (Suite::ChaChaPoly, vector.chacha),
            ] {
                let seal = |what| Cpace(suite).seal(what, &sid, &proof.key, &[9; 32]).0;
                assert_eq!([seal(Sealed::Psk), seal(Sealed::Nonce)], sealed.map(hex));
            }
        }
    }
}

/// B.1.10: points of small groups, and some that only look like them.
#[test]
fn points_that_give_nothing_secret_are_refused() {
    let scalar = hex("af46e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449aff");
    let mut refused = 0;
    for (point, expected) in [
        (
            "0000000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "0100000000000000000000000000000000000000000000000000000000000000",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "daffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "d8e2c776bbacd510d09fd9278b7edcd25fc5ae9adfba3b6e040e8d3b71b21806",
        ),
        (
            "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
        (
            "dbffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "c85c655ebe8be44ba9c0ffde69f2fe10194458d137f09bbff725ce58803cdb38",
        ),
        (
            "d9ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "db64dafa9b8fdd136914e61461935fe92aa372cb056314e1231bc4ec12417456",
        ),
        (
            "cdeb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b880",
            "e062dcd5376d58297be2618c7498f55baa07d7e03184e8aada20bca28888bf7a",
        ),
        (
            "4c9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f11d7",
            "993c6ad11c4c29da9a56f7691fd0ff8d732e49de6250b6c2e80003ff4629a175",
        ),
    ] {
        let expected: [u8; 32] = hex(expected);
        let found = multiply(&scalar, &hex(point));
        assert_eq!(found.map_or([0; 32], |found| *found), expected, "{point}");
        if expected == [0; 32] {
            refused += 1;
            let mut crypto = Cpace(Suite::AesGcm);
            for side in [Side::Server, Side::Client] {
                let (run, _) = crypto.begin(b"123456", b"sid");
                assert!(crypto.finish(run, side, Raw(hex(point))).is_none());
            }
        }
    }
    assert_eq!(refused, 7);
}

/// The map, against a simple one that takes the draft's words and ordinary branches.
#[test]
fn the_map_agrees_with_a_simple_one() {
    let half = |power: &U256, number: &Field| number.pow_vartime(power);
    let a = Field::new(&U256::from_u32(486_662));
    let mut number = [0; 32];
    for round in 0..200_u32 {
        let hash: [u8; 32] = Sha256::digest(round.to_be_bytes()).into();
        // The first few are the ends of the range, among them numbers above the prime.
        number = match round {
            0 => [0; 32],
            1 => {
                let mut one = [0; 32];
                one[0] = 1;
                one
            }
            2 => {
                let mut largest = [0xff; 32];
                largest[31] = 0x7f;
                largest
            }
            _ => hash,
        };
        number[31] &= 0x7f;
        let r = Field::new(&U256::from_le_slice(&number));
        let two = Field::ONE.add(&Field::ONE);
        let below = Field::ONE.add(&two.mul(&r).mul(&r));
        assert!(below != Field::ZERO);
        let v = a.neg().mul(&half(&TO_INVERSE, &below));
        assert!(v.mul(&below) == a.neg());
        let right = v.mul(&v).mul(&v).add(&a.mul(&v).mul(&v)).add(&v);
        let sign = half(&TO_SIGN, &right);
        let x = if sign == Field::ONE {
            v
        } else {
            assert!(sign == Field::ONE.neg());
            v.neg().sub(&a)
        };
        assert_eq!(
            to_curve(&number)[..],
            x.retrieve().to_le_bytes().as_ref()[..],
            "{round}"
        );
    }
    let _ = number;
}

#[test]
fn only_the_same_code_gives_the_same_proof() {
    for suite in Suite::ALL {
        let mut crypto = Cpace(*suite);
        let mut run = |codes: [&[u8]; 2], sids: [&[u8]; 2]| {
            let (server, one) = crypto.begin(codes[0], sids[0]);
            let (client, two) = crypto.begin(codes[1], sids[1]);
            let server = crypto.finish(server, Side::Server, two).unwrap();
            let client = crypto.finish(client, Side::Client, one).unwrap();
            (server, client)
        };
        let (server, client) = run([b"123456"; 2], [b"one"; 2]);
        assert_eq!(server.server_tag, client.server_tag);
        assert_eq!(server.client_tag, client.client_tag);
        assert_ne!(server.server_tag, server.client_tag);
        assert_eq!(server.key, client.key);
        for (codes, sids) in [
            ([&b"123456"[..], b"123457"], [&b"one"[..]; 2]),
            ([b"123456"; 2], [b"one", b"two"]),
        ] {
            let (server, client) = run(codes, sids);
            assert_ne!(server.server_tag, client.server_tag);
            assert_ne!(server.client_tag, client.client_tag);
            assert_ne!(server.key, client.key);
        }
    }
}

#[test]
fn what_is_sealed_opens_only_with_all_that_belongs_to_it() {
    let (key, secret) = ([7; 64], [9; 32]);
    for suite in Suite::ALL {
        let crypto = Cpace(*suite);
        let sealed = crypto.seal(Sealed::Psk, b"sid", &key, &secret);
        let open = |what, sid: &[u8], key: &[u8; 64], sealed| crypto.unseal(what, sid, key, sealed);
        assert!(open(Sealed::Psk, b"sid", &key, sealed) == Some(Secret(secret)));
        assert!(open(Sealed::Nonce, b"sid", &key, sealed).is_none());
        assert!(open(Sealed::Psk, b"sie", &key, sealed).is_none());
        assert!(open(Sealed::Psk, b"sid", &[8; 64], sealed).is_none());
        for place in 0..48 {
            let mut broken = sealed;
            broken.0[place] ^= 1;
            assert!(open(Sealed::Psk, b"sid", &key, broken).is_none());
        }
        let other = Suite::ALL.iter().find(|other| *other != suite).unwrap();
        assert!(Cpace(*other)
            .unseal(Sealed::Psk, b"sid", &key, sealed)
            .is_none());
    }
}

/// Both sides of a whole pairing, with a code of the device, as people see it: `typed` makes what
/// they type from what is shown. Gives the keys that each side stored.
fn pair(suite: Suite, hashes: [[u8; 32]; 2], typed: impl Fn(&Code) -> Code) -> [Option<Secret>; 2] {
    let choice = Choice {
        method: Method::DynamicCode,
        format: Some(CodeFormat::Digits),
    };
    let [ours, theirs] = hashes.map(|hash| Channel {
        hash,
        index: 1,
        key: KeyKind::Sentinel,
    });
    let mut window = Window::default();
    window.open(0);
    let mut server = Server::new(Cpace(suite), ours, choice, None, 0).unwrap();
    let (mut client, mut up) = Client::new(
        Cpace(suite),
        theirs,
        choice,
        1,
        None,
        (&mut window, 0),
        None,
    );
    let (mut keys, mut shown, mut rounds) = ([None, None], None, 0);
    for _ in 0..50 {
        let mut down = Vec::new();
        for step in std::mem::take(&mut up) {
            match step {
                ClientStep::Send(message) => down.extend(server.take(message, 0).unwrap()),
                ClientStep::Show(code, _) => shown = Some(code),
                ClientStep::Paired(key) => keys[1] = Some(key),
                ClientStep::Over(_) => {}
            }
        }
        for step in down {
            match step {
                ServerStep::Send(message) => {
                    up.extend(client.take(message, &mut window, 0).unwrap())
                }
                ServerStep::AskCode { .. } => rounds += 1,
                ServerStep::Paired(key) => {
                    keys[0] = Some(key);
                    let done = Message::PairFinalize(ServerFinalize {});
                    up.extend(client.take(done, &mut window, 0).unwrap());
                }
                ServerStep::Pending(_) | ServerStep::Over(_) => {}
            }
        }
        if let Some(code) = shown.take() {
            if rounds > 3 {
                return keys;
            }
            if let Some(ServerStep::Send(message)) = server.enter(typed(&code), 0) {
                up.extend(client.take(message, &mut window, 0).unwrap());
            }
        }
        if up.is_empty() {
            return keys;
        }
    }
    panic!("it does not end");
}

/// The course of a pairing together with the real cryptography.
#[test]
fn a_whole_pairing_works_only_with_the_right_code() {
    for suite in Suite::ALL {
        let right = |code: &Code| code.clone();
        let [server, client] = pair(*suite, [[9; 32]; 2], right);
        assert!(server.is_some() && server == client);
        let wrong = |code: &Code| {
            let mut digits = code.bytes().to_vec();
            digits[5] = b'0' + (digits[5] - b'0' + 1) % 10;
            Code::typed(Method::DynamicCode, std::str::from_utf8(&digits).unwrap()).unwrap()
        };
        assert!(pair(*suite, [[9; 32]; 2], wrong) == [None, None]);
        // Somebody in between passes on the right code, but has two connections.
        assert!(pair(*suite, [[9; 32], [8; 32]], right) == [None, None]);
    }
}
