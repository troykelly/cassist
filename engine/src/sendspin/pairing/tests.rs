// SPDX-License-Identifier: Apache-2.0
//! The real cryptography comes later and has tests of its own. This one only has the same form:
//! two sides with the same code get the same proof, and all others do not.

use super::*;
use crate::sendspin::wire::{
    client::Message as FromClient,
    pair::{AbortReason, Choice, ClientConfirm, ClientFinalize},
    server::Message as FromServer,
    What,
};

const SECOND: i64 = 1_000_000;

#[derive(Clone)]
struct Toy(u8);

fn hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

impl Crypto for Toy {
    type Run = ([u8; 32], [u8; 32], Vec<u8>);

    fn random(&mut self) -> Zeroizing<[u8; 32]> {
        self.0 += 1;
        Zeroizing::new([self.0; 32])
    }

    fn begin(&mut self, code: &[u8], sid: &[u8]) -> (Self::Run, Raw<32>) {
        let share = *self.random();
        ((hash(&[code, sid]), share, sid.to_vec()), Raw(share))
    }

    fn finish(&self, (secret, ours, sid): Self::Run, side: Side, theirs: Raw<32>) -> Option<Proof> {
        let (server, client) = match side {
            Side::Server => (ours, theirs.0),
            Side::Client => (theirs.0, ours),
        };
        let part = |label: &[u8]| hash(&[label, &secret, &sid, &server, &client]);
        let twice = |label: &[u8]| {
            let mut all = [0; 64];
            all[..32].copy_from_slice(&part(label));
            all
        };
        (theirs.0 != [0; 32]).then(|| Proof {
            server_tag: Raw(twice(b"server")),
            client_tag: Raw(twice(b"client")),
            key: Zeroizing::new(twice(b"key")),
        })
    }

    fn seal(&self, what: Sealed, sid: &[u8], key: &[u8; 64], open: &[u8; 32]) -> Raw<48> {
        let label = [what as u8];
        let pad = hash(&[&label, sid, key]);
        let mut sealed = [0; 48];
        for (index, byte) in open.iter().enumerate() {
            sealed[index] = byte ^ pad[index];
        }
        sealed[32..].copy_from_slice(&hash(&[&label, sid, key, open])[..16]);
        Raw(sealed)
    }

    fn unseal(&self, what: Sealed, sid: &[u8], key: &[u8; 64], sealed: Raw<48>) -> Option<Secret> {
        let pad = hash(&[&[what as u8], sid, key]);
        let open = std::array::from_fn(|index| sealed.0[index] ^ pad[index]);
        (self.seal(what, sid, key, &open) == sealed).then_some(Secret(open))
    }
}

fn opened(now: i64) -> Window {
    let mut window = Window::default();
    window.open(now);
    window
}

const CHANNEL: Channel = Channel {
    hash: [9; 32],
    index: 1,
    key: KeyKind::Sentinel,
};

fn choice(method: Method) -> Choice {
    Choice {
        method,
        format: (method == Method::DynamicCode).then_some(CodeFormat::Digits),
    }
}

fn fixed() -> Code {
    Code::typed(Method::StaticCode, "1234-5678").unwrap()
}

/// The same connection, but with the key that belongs to this way.
fn keyed(channel: Channel, method: Method) -> Channel {
    let key = if method == Method::Psk {
        KeyKind::Pairing
    } else {
        KeyKind::Sentinel
    };
    Channel { key, ..channel }
}

fn psk_for(method: Method) -> Option<Secret> {
    (method == Method::Psk).then_some(Secret([77; 32]))
}

fn server_on(channel: Channel, method: Method) -> Server<Toy> {
    let channel = keyed(channel, method);
    Server::new(Toy(100), channel, choice(method), psk_for(method), 0).unwrap()
}

/// Both sides, and all that happens to people.
struct Pair {
    server: Server<Toy>,
    client: Client<Toy>,
    window: Window,
    shown: Vec<Code>,
    asked: Vec<bool>,
    pending: usize,
    keys: (Option<Secret>, Option<Secret>),
    over: (Option<Option<AbortReason>>, Option<AbortReason>),
    to_server: Vec<FromClient>,
    to_client: Vec<FromServer>,
}

impl Pair {
    fn new(choice: Choice, window: Window, channels: [Channel; 2]) -> Self {
        let mut window = window;
        let code = (choice.method == Method::StaticCode).then(fixed);
        let channels = channels.map(|channel| keyed(channel, choice.method));
        let psk = psk_for(choice.method);
        let server = Server::new(Toy(100), channels[0], choice, psk, 0).unwrap();
        let (client, steps) =
            Client::new(Toy(0), channels[1], choice, 5, code, (&mut window, 0), None);
        let mut pair = Self {
            server,
            client,
            window,
            shown: Vec::new(),
            asked: Vec::new(),
            pending: 0,
            keys: (None, None),
            over: (None, None),
            to_server: Vec::new(),
            to_client: Vec::new(),
        };
        pair.of_client(steps);
        pair
    }

    fn of_client(&mut self, steps: Vec<ClientStep>) {
        for step in steps {
            match step {
                ClientStep::Send(message) => self.to_server.push(message),
                ClientStep::Show(code, _) => self.shown.push(code),
                ClientStep::Paired(key) => self.keys.1 = Some(key),
                ClientStep::Over(reason) => self.over.1 = Some(reason),
            }
        }
    }

    fn of_server(&mut self, steps: Vec<ServerStep>) {
        for step in steps {
            match step {
                ServerStep::Send(message) => self.to_client.push(message),
                ServerStep::Pending(_) => self.pending += 1,
                ServerStep::AskCode { again } => self.asked.push(again),
                ServerStep::Paired(key) => {
                    self.keys.0 = Some(key);
                    let done = super::super::wire::pair::ServerFinalize {};
                    self.to_client.push(FromServer::PairFinalize(done));
                }
                ServerStep::Over(reason) => self.over.0 = Some(reason),
            }
        }
    }

    /// Until nobody has anything more to say.
    fn run(&mut self) -> Result<()> {
        for _ in 0..200 {
            if !self.to_server.is_empty() {
                // Through the real messages, so that these fit too.
                let message = self.to_server.remove(0);
                let steps = self.server.take(message, 0)?;
                self.of_server(steps);
            } else if !self.to_client.is_empty() {
                let message = self.to_client.remove(0);
                let steps = self.client.take(message, &mut self.window, 0)?;
                self.of_client(steps);
            } else {
                return Ok(());
            }
        }
        panic!("it does not end");
    }

    fn holds_output(&self, now: i64) -> bool {
        holds_output(&self.window, Some(&self.client), now)
    }

    fn enter(&mut self, code: Code) -> Result<()> {
        let step = self.server.enter(code, 0).expect("nobody asks for a code");
        self.of_server(vec![step]);
        self.run()
    }

    fn is_paired(&self) -> bool {
        match &self.keys {
            (Some(server), Some(client)) => {
                assert!(server == client);
                true
            }
            (None, None) => false,
            _ => panic!("only one side has a key"),
        }
    }
}

fn wrong() -> Code {
    // The toy never makes this one.
    Code::typed(Method::DynamicCode, "000000").unwrap()
}

/// Found in review: with the pairing PSK the new key goes over as it is. On a connection with the
/// key that everybody knows, anybody would get it.
#[test]
fn no_way_works_with_the_wrong_key() {
    let ways = [Method::Psk, Method::StaticCode, Method::DynamicCode];
    for key in [KeyKind::LongTerm, KeyKind::Pairing, KeyKind::Sentinel] {
        for method in ways {
            let channel = Channel { key, ..CHANNEL };
            let fits = key != KeyKind::LongTerm && keyed(channel, method).key == key;
            let way = choice(method);
            let server = Server::new(Toy(100), channel, way, psk_for(method), 0);
            assert_eq!(server.is_some(), fits, "{key:?} {method:?}");
            let mut window = opened(0);
            let code = (method == Method::StaticCode).then(fixed);
            let (client, steps) =
                Client::new(Toy(0), channel, way, 5, code, (&mut window, 0), None);
            assert_eq!(client.is_over(), !fits, "{key:?} {method:?}");
            if !fits {
                assert!(matches!(
                    &steps[..],
                    [
                        ClientStep::Send(FromClient::PairAbort(_)),
                        ClientStep::Over(AbortReason::MethodNotSupported)
                    ]
                ));
                assert!(window.admits(6, 0), "it took nobody's place");
            }
        }
    }
    // The pairing PSK without the key itself, and the other way round.
    let channel = keyed(CHANNEL, Method::Psk);
    assert!(Server::new(Toy(100), channel, choice(Method::Psk), None, 0).is_none());
    let psk = psk_for(Method::Psk);
    assert!(Server::new(Toy(100), CHANNEL, choice(Method::StaticCode), psk, 0).is_none());
}

#[test]
fn all_three_ways_end_with_the_same_key() {
    let mut pair = Pair::new(choice(Method::Psk), Window::default(), [CHANNEL; 2]);
    assert!(!pair.holds_output(0));
    pair.run().unwrap();
    assert!(pair.is_paired());

    let mut pair = Pair::new(choice(Method::StaticCode), opened(0), [CHANNEL; 2]);
    pair.run().unwrap();
    // Also after the time of the window, as long as the pairing runs.
    assert!(pair.holds_output(400 * SECOND) && !pair.is_paired());
    pair.enter(fixed()).unwrap();
    assert!(pair.is_paired());
    // The window closes with it.
    assert!(!pair.window.is_open(1) && !pair.holds_output(1));
    // While it is open, also before anybody pairs.
    let nobody: Option<&Client<Toy>> = None;
    assert!(holds_output(&opened(0), nobody, 1));
    assert!(!holds_output(&Window::default(), nobody, 1));

    for format in [CodeFormat::Digits, CodeFormat::QrCode] {
        let way = Choice {
            method: Method::DynamicCode,
            format: Some(format),
        };
        let mut pair = Pair::new(way, opened(0), [CHANNEL; 2]);
        pair.run().unwrap();
        let code = pair.shown[0].clone();
        let length = if format == CodeFormat::Digits { 6 } else { 24 };
        assert_eq!(code.bytes().len(), length);
        pair.enter(code).unwrap();
        assert!(pair.is_paired());
    }
}

/// The derivation of §11.6, calculated once more by itself: the digest as one large number.
#[test]
fn a_code_comes_from_the_connection_and_both_numbers() {
    let digest = Sha256::new()
        .chain_update(b"sendspin-pairing-code-derive-v1")
        .chain_update([9; 32])
        .chain_update([1; 32])
        .chain_update([2; 32])
        .finalize();
    // Long division, bit by bit.
    let mut rest = 0_u32;
    for bit in digest
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1))
    {
        rest = (rest * 2 + u32::from(bit)) % 1_000_000;
    }
    let code = CHANNEL.code(CodeFormat::Digits, &[1; 32], &[2; 32]);
    assert_eq!(code.bytes(), format!("{rest:06}").as_bytes());
    let picture = CHANNEL.code(CodeFormat::QrCode, &[1; 32], &[2; 32]);
    assert_eq!(picture.bytes(), &digest[..24]);
    assert_eq!(format!("{code:?}"), "Code(..)");

    let sid = CHANNEL.sid(3);
    assert_eq!(sid.len(), 21 + 32 + 4 + 4);
    assert_eq!(sid[53..], [0, 0, 0, 1, 0, 0, 0, 3]);
    assert_eq!(sentinel().0[..4], [0x1b, 0x5e, 0x24, 0xdb]);
}

#[test]
fn what_people_type_is_read_kindly() {
    let digits = |text| Code::typed(Method::DynamicCode, text).map(|code| code.bytes().to_vec());
    assert_eq!(digits(" 123-456 "), Some(b"123456".to_vec()));
    for bad in ["", "12345", "1234567", "12345a", "１２３４５６"] {
        assert_eq!(digits(bad), None, "{bad}");
    }
    assert!(Code::typed(Method::StaticCode, "1234 5678").is_some());
    assert!(Code::typed(Method::StaticCode, "123-456").is_none());
    assert!(Code::typed(Method::Psk, "123456").is_none());
}

#[test]
fn a_wrong_code_gets_another_round_with_the_same_code() {
    let mut pair = Pair::new(choice(Method::DynamicCode), opened(0), [CHANNEL; 2]);
    pair.run().unwrap();
    for _ in 0..3 {
        pair.enter(wrong()).unwrap();
    }
    assert_eq!(pair.asked, [false, true, true, true]);
    assert!(pair.shown.iter().all(|code| code.is(&pair.shown[0])));
    pair.enter(pair.shown[0].clone()).unwrap();
    assert!(pair.is_paired());

    // At most 20 rounds. After that nobody gets in until somebody opens a new window.
    let mut pair = Pair::new(choice(Method::DynamicCode), opened(0), [CHANNEL; 2]);
    pair.run().unwrap();
    for _ in 0..20 {
        pair.enter(wrong()).unwrap();
    }
    assert_eq!(pair.over.1, Some(AbortReason::CodeMismatch));
    assert_eq!(pair.over.0, Some(Some(AbortReason::CodeMismatch)));
    assert_eq!(pair.asked.len(), 20);
    assert!(!pair.is_paired() && pair.window.is_open(1));
    assert!(!pair.window.admits(5, 1));
}

#[test]
fn a_fixed_code_has_five_tries_in_a_window() {
    let mut window = opened(0);
    for index in 1..=5 {
        let channel = Channel { index, ..CHANNEL };
        let mut pair = Pair::new(choice(Method::StaticCode), window, [channel; 2]);
        pair.run().unwrap();
        let typed = Code::typed(Method::StaticCode, "87654321").unwrap();
        pair.enter(typed).unwrap();
        assert_eq!(pair.over.1, Some(AbortReason::CodeMismatch), "{index}");
        window = pair.window;
    }
    let mut pair = Pair::new(choice(Method::StaticCode), window, [CHANNEL; 2]);
    pair.run().unwrap();
    assert_eq!((pair.pending, pair.asked.len()), (1, 0));
    // Another connection does not get a new count.
    pair.window.free(5);
    assert!(!pair.window.admits(6, 1));
}

/// Somebody in between has two connections, so two different hashes. Even with the code that the
/// device shows, nobody gets a key.
#[test]
fn somebody_in_between_gets_nothing() {
    let other = Channel {
        hash: [8; 32],
        ..CHANNEL
    };
    for method in [Method::DynamicCode, Method::StaticCode] {
        let mut pair = Pair::new(choice(method), opened(0), [CHANNEL, other]);
        pair.run().unwrap();
        let code = pair.shown.first().cloned().unwrap_or_else(fixed);
        pair.enter(code).unwrap();
        assert!(!pair.is_paired(), "{method:?}");
        // The key never left the device, not even sealed.
        assert!(!pair.client.is_running() || method == Method::DynamicCode);
    }
}

/// A device that steers the code, by choosing its number after it knows ours, is found out.
#[test]
fn a_broken_promise_ends_it() {
    let mut server = server_on(CHANNEL, Method::DynamicCode);
    let mut window = opened(0);
    let way = choice(Method::DynamicCode);
    let (mut client, steps) = Client::new(Toy(0), CHANNEL, way, 5, None, (&mut window, 0), None);
    let Some(ClientStep::Send(FromClient::PairInit(mut init))) = steps.into_iter().next() else {
        panic!("no beginning");
    };
    init.commit_b = Some(commitment(&[200; 32]));
    let steps = server.take(FromClient::PairInit(init), 0).unwrap();
    let mut code = None;
    for step in steps {
        if let ServerStep::Send(message) = step {
            for step in client.take(message, &mut window, 0).unwrap() {
                if let ClientStep::Show(shown, _) = step {
                    code = Some(shown);
                }
            }
        }
    }
    let mut to_client = server
        .enter(code.unwrap(), 0)
        .map(|step| vec![step])
        .unwrap();
    for _ in 0..10 {
        let mut to_server = Vec::new();
        for step in to_client.drain(..) {
            if let ServerStep::Send(message) = step {
                to_server.extend(client.take(message, &mut window, 0).unwrap());
            }
        }
        for step in to_server {
            if let ClientStep::Send(message) = step {
                match server.take(message, 0) {
                    Ok(steps) => to_client.extend(steps),
                    Err(fault) => {
                        assert_eq!(fault.what, What::Value);
                        return;
                    }
                }
            }
        }
    }
    panic!("nobody noticed");
}

#[test]
fn without_a_window_a_device_only_says_that_it_waits() {
    let mut pair = Pair::new(choice(Method::DynamicCode), Window::default(), [CHANNEL; 2]);
    pair.run().unwrap();
    assert_eq!((pair.pending, pair.shown.len()), (1, 0));
    assert!(!pair.client.is_running() && pair.client.until().is_none());
    // A code is not even taken before the device has begun.
    assert_eq!(pair.server.enter(wrong(), 0), None);
    pair.window.open(SECOND);
    let steps = pair.client.look(&mut pair.window, SECOND);
    pair.of_client(steps);
    pair.run().unwrap();
    assert_eq!(pair.shown.len(), 1);

    // Only the first connection gets in, until it goes. After five minutes nobody does.
    let mut window = opened(0);
    assert!(window.admits(1, 0) && !window.admits(2, 0) && window.admits(1, 0));
    window.free(2);
    assert!(!window.admits(2, 0));
    window.free(1);
    assert!(window.admits(2, 299 * SECOND));
    assert!(!window.admits(2, 300 * SECOND));
}

#[test]
fn each_side_can_end_it_and_time_does_too() {
    let begin = || {
        let mut pair = Pair::new(choice(Method::DynamicCode), opened(0), [CHANNEL; 2]);
        pair.run().unwrap();
        pair
    };
    let mut pair = begin();
    let steps = pair.server.cancel();
    pair.of_server(steps);
    pair.run().unwrap();
    assert_eq!(pair.over.1, Some(AbortReason::UserCancelled));
    assert!(pair.server.is_over() && pair.client.is_over());

    let mut pair = begin();
    assert!(pair.client.tick(120 * SECOND - 1).is_empty());
    let steps = pair.client.tick(120 * SECOND);
    pair.of_client(steps);
    pair.run().unwrap();
    assert_eq!(pair.over.0, Some(Some(AbortReason::AttemptTimeout)));
    // What was still on its way is left out on both sides.
    let late = FromServer::PairAbort(super::super::wire::pair::ServerAbort { reason: None });
    assert!(pair
        .client
        .take(late, &mut pair.window, 0)
        .unwrap()
        .is_empty());
    assert!(pair.client.cancel(&mut pair.window).is_empty() && pair.server.cancel().is_empty());

    let mut pair = begin();
    let until = pair.server.until().unwrap();
    assert_eq!(pair.server.tick(until - 1), None);
    assert!(pair.server.tick(until).is_some());
    assert_eq!(pair.server.until(), None);

    // Somebody who only says again and again that it waits gets no more time.
    let mut server = server_on(CHANNEL, Method::StaticCode);
    let until = server.until().unwrap();
    for minute in 1..5 {
        let pending = FromClient::PairPending(super::super::wire::pair::Pending {
            pairing_index: 1,
            message: None,
        });
        server.take(pending, minute * 60 * SECOND).unwrap();
    }
    assert_eq!(server.until(), Some(until));
}

fn init(index: u32) -> FromClient {
    FromClient::PairInit(super::super::wire::pair::ClientInit {
        pairing_index: index,
        commit_b: None,
    })
}

#[test]
fn old_answers_are_left_out_and_wrong_ones_close_the_connection() {
    let second = Channel {
        index: 2,
        ..CHANNEL
    };
    let server = || server_on(second, Method::StaticCode);
    let retry = || FromClient::PairRetry(super::super::wire::pair::Retry {});
    let mut one = server();
    assert_eq!(one.take(init(1), 0), Ok(vec![]));
    // Also without a number, as long as this pairing has not begun.
    assert_eq!(one.take(retry(), 0), Ok(vec![]));
    assert_eq!(
        one.take(init(2), 0),
        Ok(vec![ServerStep::AskCode { again: false }])
    );
    assert_eq!(one.take(init(1), 0), Ok(vec![]));
    assert_eq!(one.take(retry(), 0).unwrap_err().what, What::Sequence);
    assert!(one.is_over());
    assert_eq!(server().take(init(3), 0).unwrap_err().what, What::Sequence);
    // In the first pairing nothing can be old.
    let mut first = server_on(CHANNEL, Method::StaticCode);
    assert!(first.take(retry(), 0).is_err());
    // A promise where none belongs, and none where one does.
    let mut dynamic = server_on(CHANNEL, Method::DynamicCode);
    assert!(dynamic.take(init(1), 0).is_err());
}

/// §11.13: a device must not hand out a key that others know.
#[test]
fn a_known_key_is_refused() {
    for (key, is_good) in [
        (sentinel(), false),
        (Secret([77; 32]), false),
        (Secret([78; 32]), true),
    ] {
        let mut server = server_on(CHANNEL, Method::Psk);
        assert_eq!(server.take(init(1), 0), Ok(vec![]));
        let last = FromClient::PairFinalize(ClientFinalize {
            long_term_psk: Some(key),
            wrapped_psk: None,
        });
        assert_eq!(server.take(last, 0).is_ok(), is_good);
    }
}

/// Messages in any order, also those of the wrong moment: never a panic, and never a key on the
/// server without the right code.
#[test]
fn at_random_nobody_gets_in_without_the_code() {
    let mut dice = 0x5eed_u64;
    let mut throw = |sides: u64| {
        dice ^= dice << 13;
        dice ^= dice >> 7;
        dice ^= dice << 17;
        dice % sides
    };
    for round in 0..3_000_u64 {
        let method = [Method::DynamicCode, Method::StaticCode][(round % 2) as usize];
        let mut pair = Pair::new(choice(method), opened(0), [CHANNEL; 2]);
        let mut seen: Vec<FromClient> = Vec::new();
        for _ in 0..30 {
            match throw(5) {
                0 | 1 if !pair.to_server.is_empty() => {
                    let message = pair.to_server.remove(0);
                    seen.push(message.clone());
                    match pair.server.take(message, 0) {
                        Ok(steps) => pair.of_server(steps),
                        Err(_) => break,
                    }
                }
                2 if !pair.to_client.is_empty() => {
                    let message = pair.to_client.remove(0);
                    match pair.client.take(message, &mut pair.window, 0) {
                        Ok(steps) => pair.of_client(steps),
                        Err(_) => break,
                    }
                }
                // Once more what was sent before.
                3 if !seen.is_empty() => {
                    let message = seen[throw(seen.len() as u64) as usize].clone();
                    match pair.server.take(message, 0) {
                        Ok(steps) => pair.of_server(steps),
                        Err(_) => break,
                    }
                }
                _ => {
                    let typed = if method == Method::StaticCode {
                        Code::typed(method, "87654321").unwrap()
                    } else {
                        wrong()
                    };
                    if let Some(step) = pair.server.enter(typed, 0) {
                        pair.of_server(vec![step]);
                    }
                }
            }
            assert!(pair.keys.0.is_none() && pair.keys.1.is_none());
        }
    }
}

/// Found in review: a pairing touches only the window that let it in.
#[test]
fn a_pairing_leaves_the_windows_of_others_alone() {
    let is_new = |window: &Window| window.is_open(301 * SECOND) && window.counted() == (0, 0);
    // A pairing lasts longer than its window, and somebody opens a new one for another device.
    for method in [Method::StaticCode, Method::DynamicCode] {
        let mut pair = Pair::new(choice(method), opened(0), [CHANNEL; 2]);
        pair.window.open(301 * SECOND);
        pair.run().unwrap();
        let typed = if method == Method::StaticCode {
            Code::typed(method, "87654321").unwrap()
        } else {
            wrong()
        };
        pair.enter(typed).unwrap();
        // Nobody counts for it any more, so there is no other round either.
        assert_eq!(pair.over.1, Some(AbortReason::CodeMismatch), "{method:?}");
        assert!(is_new(&pair.window), "{method:?}");

        let mut pair = Pair::new(choice(method), opened(0), [CHANNEL; 2]);
        pair.window.open(301 * SECOND);
        pair.run().unwrap();
        let code = pair.shown.first().cloned().unwrap_or_else(fixed);
        pair.enter(code).unwrap();
        assert!(pair.is_paired() && is_new(&pair.window), "{method:?}");

        let mut pair = Pair::new(choice(method), opened(0), [CHANNEL; 2]);
        pair.window.open(301 * SECOND);
        assert!(!pair.client.cancel(&mut pair.window).is_empty());
        assert!(is_new(&pair.window), "{method:?}");
    }
    // The pairing PSK needs no window.
    let mut pair = Pair::new(choice(Method::Psk), opened(0), [CHANNEL; 2]);
    pair.run().unwrap();
    assert!(pair.is_paired() && pair.window.is_open(1));
}

/// Found in review: somebody at the device who does not want to go on wants no other try either.
#[test]
fn cancelling_at_the_device_closes_the_window() {
    let mut pair = Pair::new(choice(Method::DynamicCode), opened(0), [CHANNEL; 2]);
    let steps = pair.client.cancel(&mut pair.window);
    pair.of_client(steps);
    assert_eq!(pair.over.1, Some(AbortReason::UserCancelled));
    assert!(!pair.window.is_open(1) && !pair.window.admits(5, 1));
    // But not if the server ends it.
    let mut pair = Pair::new(choice(Method::DynamicCode), opened(0), [CHANNEL; 2]);
    let steps = pair.server.cancel();
    pair.of_server(steps);
    pair.run().unwrap();
    assert!(pair.client.is_over() && pair.window.is_open(1));
}

/// Found in review: a message must not prolong what is over by its time.
#[test]
fn what_comes_too_late_ends_it_without_a_tick() {
    let mut pair = Pair::new(choice(Method::DynamicCode), opened(0), [CHANNEL; 2]);
    let message = pair.to_server.remove(0);
    let steps = pair.server.take(message.clone(), 0).unwrap();
    pair.of_server(steps);
    let answer = pair.to_client.remove(0);
    let steps = pair
        .client
        .take(answer, &mut pair.window, 120 * SECOND)
        .unwrap();
    assert!(matches!(
        steps[..],
        [
            ClientStep::Send(FromClient::PairAbort(_)),
            ClientStep::Over(AbortReason::AttemptTimeout)
        ]
    ));
    let over = ServerStep::Over(Some(AbortReason::AttemptTimeout));
    let until = pair.server.until().unwrap();
    assert_eq!(pair.server.enter(wrong(), until), Some(over));
    assert!(pair.server.is_over());

    let mut server = server_on(CHANNEL, Method::DynamicCode);
    let until = server.until().unwrap();
    let over = ServerStep::Over(Some(AbortReason::AttemptTimeout));
    assert_eq!(server.take(message, until), Ok(vec![over]));
}

/// A device that knows the typed code and keeps its promise, but whose number gives another code.
/// Of the three checks of §11.6, only the last one finds that.
#[test]
fn a_code_that_does_not_come_from_the_numbers_is_refused() {
    let mut toy = Toy(0);
    let nonce_b = [3; 32];
    let mut server = server_on(CHANNEL, Method::DynamicCode);
    let begin = FromClient::PairInit(super::super::wire::pair::ClientInit {
        pairing_index: 1,
        commit_b: Some(commitment(&nonce_b)),
    });
    server.take(begin, 0).unwrap();
    let Some(ServerStep::Send(FromServer::PairAuth(auth))) = server.enter(wrong(), 0) else {
        panic!("no share");
    };
    let sid = CHANNEL.sid(1);
    let (run, share) = toy.begin(wrong().bytes(), &sid);
    let proof = toy.finish(run, Side::Client, auth.pake_msg_1).unwrap();
    let auth = super::super::wire::pair::ClientAuth { pake_msg_2: share };
    server.take(FromClient::PairAuth(auth), 0).unwrap();
    let confirm = ClientConfirm {
        client_kc: proof.client_tag,
        wrapped_nonce_b: Some(toy.seal(Sealed::Nonce, &sid, &proof.key, &nonce_b)),
    };
    let fault = server.take(FromClient::PairConfirm(confirm), 0);
    assert_eq!(fault.unwrap_err().what, What::Value);
    assert!(server.is_over());
}

/// The proof of the client is wrong, and nothing else.
#[test]
fn a_wrong_proof_of_the_client_ends_it() {
    let mut server = server_on(CHANNEL, Method::StaticCode);
    server.take(init(1), 0).unwrap();
    server.enter(fixed(), 0).unwrap();
    let auth = super::super::wire::pair::ClientAuth {
        pake_msg_2: Raw([4; 32]),
    };
    server.take(FromClient::PairAuth(auth), 0).unwrap();
    let confirm = ClientConfirm {
        client_kc: Raw([0; 64]),
        wrapped_nonce_b: None,
    };
    let steps = server.take(FromClient::PairConfirm(confirm), 0).unwrap();
    let mismatch = Some(AbortReason::CodeMismatch);
    assert_eq!(steps.last(), Some(&ServerStep::Over(mismatch)));
}
