// SPDX-License-Identifier: Apache-2.0

use super::{
    super::{
        rules::Active,
        wire::{
            client::{self, Message as FromClient, SourceCommand},
            pair, server,
            server::Message as FromServer,
            Activity, Bytes, Codec, Format, Handshake, Roles, StreamFormat, What,
        },
    },
    *,
};
use std::collections::VecDeque;

const ALL: &[Role] = &[
    Role::Player,
    Role::Source,
    Role::Artwork,
    Role::Visualizer,
    Role::Metadata,
];

fn active(activities: &[Activity], roles: &[Role]) -> Active {
    Active {
        activities: Set::of(activities),
        roles: Set::of(roles),
    }
}

fn playing() -> Active {
    active(&[Activity::Playback], ALL)
}

fn state(is_available: bool, has_all: bool) -> FromClient {
    let format = client::State {
        available: is_available,
        ..Default::default()
    };
    if !has_all {
        return FromClient::State(format);
    }
    FromClient::State(client::State {
        player: Some(client::Player {
            volume: None,
            muted: None,
            output_delay_ms: 0,
            required_lead_time_ms: 0,
            min_buffer_ms: 0,
            supported_commands: Set::default(),
            format: None,
            multichannel_group: None,
        }),
        source: Some(client::Source {
            signal: client::Signal::Present,
            supported_commands: None,
            name: None,
        }),
        artwork: Some(super::super::wire::Artwork {
            channels: vec![super::super::wire::ArtworkChannel {
                source: super::super::wire::Picture::None,
                format: None,
                width: None,
                height: None,
            }],
        }),
        visualizer: Some(client::Visualizer {
            types: Set::default(),
            rate_max: 1,
            spectrum: None,
        }),
        ..format
    })
}

fn pcm() -> StreamFormat {
    StreamFormat {
        format: Format {
            codec: Codec::Pcm,
            channels: 2,
            sample_rate: 48_000,
            bit_depth: 16,
        },
        header: None,
    }
}

fn open() -> FromClient {
    FromClient::StreamStart(client::StreamStart {
        source: Some(pcm()),
    })
}

fn close() -> FromClient {
    FromClient::StreamEnd(client::StreamEnd { roles: None })
}

fn hello_of_client() -> FromClient {
    FromClient::Hello(client::Hello {
        name: Default::default(),
        device_info: None,
        supported_roles: Roles::of(ALL),
        player: None,
        visualizer: None,
        supported_pair_methods: pair::Methods::default(),
        unpaired_access: client::Access { enabled: false },
    })
}

fn handshake() -> Handshake {
    Handshake {
        data: Bytes(Vec::new()),
    }
}

/// A server whose client is there and has told everything.
fn ready() -> Server {
    let mut server = Server::new();
    server.take(Some(&hello_of_client())).unwrap();
    assert!(server.activate(playing()));
    server.take(Some(&state(true, true))).unwrap();
    server
}

#[test]
fn a_client_has_to_keep_the_order_at_the_beginning() {
    let time = FromClient::Time(client::Time {
        client_transmitted: 1,
    });
    let mut server = Server::new();
    // Not even unknown messages may come before the first activation.
    assert_eq!(server.clone().take(None).unwrap_err().what, What::Sequence);
    assert!(server.clone().take(Some(&time)).is_err());
    assert!(!server.activate(playing()), "there is no hello yet");
    // Only a goodbye.
    let bye = FromClient::Goodbye(client::Goodbye { reason: None });
    assert!(server.clone().take(Some(&bye)).is_ok());

    server.take(Some(&hello_of_client())).unwrap();
    assert!(server.clone().take(Some(&hello_of_client())).is_err());
    assert!(server.clone().take(Some(&time)).is_err());
    assert!(!server.may_tell(Role::Metadata) && !server.start(Stream::Player));
    assert!(server.activate(playing()));
    assert!(server.take(Some(&time)).is_ok() && server.take(None).is_ok());
    assert!(server.take(Some(&hello_of_client())).is_err());
}

#[test]
fn a_stream_waits_for_the_client() {
    let mut server = Server::new();
    server.take(Some(&hello_of_client())).unwrap();
    server.activate(playing());
    assert!(!server.start(Stream::Player), "nothing was told");
    assert!(!server.may_tell(Role::Metadata) && !server.may_command(Role::Player));
    server.take(Some(&state(true, false))).unwrap();
    assert!(server.may_tell(Role::Metadata));
    assert!(!server.start(Stream::Player), "its own state is missing");
    server.take(Some(&state(false, true))).unwrap();
    assert!(!server.start(Stream::Player), "it is not there");
    server.take(Some(&state(true, false))).unwrap();
    assert!(server.start(Stream::Player) && server.is_streaming(Stream::Player));
    assert!(!server.end(Set::of(&[Stream::Artwork])), "it never began");
    assert!(!server.end(Set::default()));

    // Without playback only pictures go on, and the others have to end first.
    assert!(server.start(Stream::Artwork));
    let quiet = active(&[], ALL);
    assert_eq!(server.to_end(quiet), Set::of(&[Stream::Player]));
    assert!(!server.activate(quiet));
    assert!(server.end(Set::of(&[Stream::Player])));
    assert!(server.activate(quiet) && server.is_streaming(Stream::Artwork));
    assert!(!server.start(Stream::Player) && !server.start_source());

    // A role that comes back tells its state again.
    let mut server = ready();
    assert!(server.activate(active(&[Activity::Playback], &[Role::Source])));
    assert!(server.activate(playing()));
    assert!(!server.start(Stream::Player));
    assert!(server.start_source(), "this one was there all the time");
    server.take(Some(&state(true, true))).unwrap();
    assert!(server.start(Stream::Player));
}

#[test]
fn a_source_comes_only_if_it_was_asked() {
    let mut server = ready();
    assert_eq!(server.take(Some(&open())).unwrap_err().what, What::Sequence);
    let mut server = ready();
    assert!(server.take_audio().is_err());
    assert!(server.start_source());
    server.take(Some(&open())).unwrap();
    assert!(server.source_is_open());
    assert_eq!(server.take_audio(), Ok(Sound::Use));
    // Another format, without a new start.
    server.take(Some(&open())).unwrap();
    server.take(Some(&close())).unwrap();
    assert!(server.take_audio().is_err());
    assert!(server.take(Some(&open())).is_err(), "each start opens one");

    // One start for one stream, not one for each time that somebody wants it.
    let mut server = ready();
    assert!(server.start_source() && !server.start_source());
    server.take(Some(&open())).unwrap();
    assert!(!server.start_source(), "it runs");
    server.take(Some(&close())).unwrap();
    assert!(server.take(Some(&open())).is_err());
    assert!(server.start_source(), "it has ended by itself");

    // It declines, and may not come after that.
    let mut server = ready();
    server.start_source();
    server.take(Some(&close())).unwrap();
    assert!(server.take(Some(&open())).is_err());

    // Its answer to an old start arrives after the role is gone: to be borne.
    let mut server = ready();
    server.start_source();
    assert!(server.activate(active(&[], &[])));
    assert!(server.take(Some(&open())).is_ok());
    assert_eq!(server.take_audio(), Ok(Sound::Discard));
    // Not while it says that it is not there.
    server.take(Some(&state(false, false))).unwrap();
    assert!(server.take_audio().is_err());
}

/// Found in review: sound that nobody wants any more is no fault, but it is not used either.
#[test]
fn after_a_stop_the_sound_is_thrown_away() {
    let streaming = || {
        let mut server = ready();
        server.start_source();
        server.take(Some(&open())).unwrap();
        assert_eq!(server.take_audio(), Ok(Sound::Use));
        server
    };
    // The client does not care about our stop.
    let mut server = streaming();
    assert!(server.stop_source());
    assert_eq!(server.take_audio(), Ok(Sound::Discard));
    server.take(Some(&open())).unwrap();
    assert_eq!(server.take_audio(), Ok(Sound::Discard));
    // Asked once more, while the old stream is still open here.
    assert!(server.start_source());
    assert_eq!(server.take_audio(), Ok(Sound::Use));
    server.take(Some(&close())).unwrap();
    server.take(Some(&open())).unwrap();
    assert_eq!(server.take_audio(), Ok(Sound::Use), "that was the new one");

    // Start and stop before it opened: an honest client says nothing, and another one opens
    // much later.
    let mut server = ready();
    server.start_source();
    server.stop_source();
    server.take(Some(&open())).unwrap();
    assert_eq!(server.take_audio(), Ok(Sound::Discard));

    // Away and back again, without a word about its stream.
    let mut server = streaming();
    server.take(Some(&state(false, true))).unwrap();
    server.take(Some(&state(true, true))).unwrap();
    assert_eq!(server.take_audio(), Ok(Sound::Discard));

    // Without playback, but with the role.
    let mut server = streaming();
    assert!(server.activate(active(&[], ALL)));
    assert_eq!(server.take_audio(), Ok(Sound::Discard));
    assert!(server.activate(playing()));
    assert_eq!(server.take_audio(), Ok(Sound::Discard), "not asked again");

    // A stop that cannot be sent now still counts.
    let mut server = streaming();
    server.begin_handshake();
    assert!(!server.stop_source());
    assert_eq!(server.take_audio(), Ok(Sound::Discard));
    let answer = FromClient::Handshake(handshake());
    server.take(Some(&answer)).unwrap();
    assert!(server.take_audio().is_err(), "too early with the new keys");
}

/// Found in review: a client that refuses a pairing stays as it was, and so must we.
#[test]
fn a_pairing_that_was_refused_changes_nothing() {
    let pair = active(&[Activity::Pairing, Activity::Playback], ALL);
    let abort = |index, reason| {
        FromClient::PairAbort(pair::ClientAbort {
            pairing_index: index,
            reason: Some(reason),
        })
    };
    let refuse = |index| abort(index, pair::AbortReason::MethodNotSupported);
    let pending = |index| {
        FromClient::PairPending(pair::Pending {
            pairing_index: index,
            message: None,
        })
    };
    let mut server = ready();
    assert!(server.activate(pair));
    assert_eq!(server.active(), pair);
    server.take(Some(&refuse(1))).unwrap();
    assert_eq!(server.active(), playing());
    assert!(server.start(Stream::Player), "its state is known already");

    // Two on their way, both refused.
    let mut server = ready();
    server.activate(pair);
    server.activate(pair);
    server.take(Some(&refuse(1))).unwrap();
    assert_eq!(server.active(), pair, "the second one can still count");
    server.take(Some(&refuse(2))).unwrap();
    assert_eq!(server.active(), playing());

    // The first one counts, the second one does not.
    let mut server = ready();
    server.activate(pair);
    server.activate(pair);
    server.take(Some(&pending(1))).unwrap();
    server.take(Some(&refuse(2))).unwrap();
    assert_eq!(server.active(), pair);
    assert!(server.start(Stream::Player));

    // The same with a handshake between them: the client goes on pairing by the first one.
    let mut server = ready();
    server.activate(pair);
    server.take(Some(&pending(1))).unwrap();
    assert!(server.begin_handshake());
    let answer = FromClient::Handshake(handshake());
    server.take(Some(&answer)).unwrap();
    assert!(server.activate(pair));
    server.take(Some(&refuse(1))).unwrap();
    assert_eq!(server.active(), pair);

    // Any other end is one of a pairing that was taken. And what follows is not touched.
    let mut server = ready();
    server.activate(pair);
    let cancel = abort(1, pair::AbortReason::UserCancelled);
    server.take(Some(&cancel)).unwrap();
    assert_eq!(server.active(), pair);
    let mut server = ready();
    server.activate(pair);
    server.activate(active(&[], ALL));
    server.take(Some(&refuse(1))).unwrap();
    assert_eq!(server.active(), active(&[], ALL));
}

/// Found in review: a refusal can come too late to be heard, after an activation or a handshake of
/// ours. The client has lost no role then and tells nothing again, so we must still know its state.
#[test]
fn a_refusal_that_nobody_hears_costs_no_state() {
    let pair = active(&[Activity::Pairing, Activity::Playback], ALL);
    let refuse = FromClient::PairAbort(pair::ClientAbort {
        pairing_index: 1,
        reason: Some(pair::AbortReason::MethodNotSupported),
    });
    // It must change nothing else.
    let mut server = ready();
    let playback = Activity::Playback;
    for next in [
        active(&[Activity::Pairing], ALL),
        active(&[Activity::Pairing, playback], &[Role::Player]),
    ] {
        assert!(!server.activate(next));
        assert_eq!((server.active(), server.pairing_index()), (playing(), 0));
    }
    // Neither may it begin to play, or bring a role.
    assert!(server.activate(active(&[], ALL)) && !server.activate(pair));
    assert!(server.activate(active(&[playback], &[Role::Player])) && !server.activate(pair));

    let mut server = ready();
    assert!(server.activate(pair) && server.activate(playing()));
    server.take(Some(&refuse)).unwrap();
    assert!(server.start(Stream::Player) && server.start_source());

    let mut server = ready();
    assert!(server.activate(pair) && server.begin_handshake());
    let answer = FromClient::Handshake(handshake());
    server.take(Some(&answer)).unwrap();
    assert!(server.activate(playing()));
    assert!(server.start(Stream::Player) && server.start_source());

    // New keys that allow no role: it takes two activations.
    let mut server = ready();
    let bare = active(&[Activity::Pairing], &[]);
    assert!(server.begin_handshake());
    server.take(Some(&answer)).unwrap();
    assert!(!server.activate(bare));
    assert!(server.activate(active(&[], &[])) && server.activate(bare));
    assert_eq!(server.pairing_index(), 1);

    // Two that are refused, with a handshake between them: we must not go back to the first one.
    let mut server = ready();
    assert!(server.activate(pair) && server.begin_handshake());
    server.take(Some(&answer)).unwrap();
    assert!(!server.activate(pair), "nobody knows what the client has");
    assert!(server.activate(playing()) && server.activate(pair));
    server.take(Some(&refuse)).unwrap();
    assert_eq!(server.active(), playing());
}

#[test]
fn commands_go_with_the_role_that_offers_them() {
    let with = active(&[Activity::Playback], &[Role::Controller]);
    let mut server = ready();
    server.activate(with);
    server.told_orders(Set::of(&[client::Order::Play]));
    assert!(server.expect().orders.has(client::Order::Play));
    server.activate(playing());
    server.activate(with);
    assert!(server.expect().orders.is_empty(), "not offered again yet");
}

#[test]
fn a_new_handshake_has_its_own_order() {
    let mut server = ready();
    assert!(server.start(Stream::Player));
    assert!(server.begin_handshake() && !server.begin_handshake());
    // What the client sent before is still good, but nothing goes out.
    assert!(server.take(Some(&state(true, true))).is_ok());
    assert!(!server.may_tell(Role::Metadata) && !server.is_streaming(Stream::Player));
    assert!(!server.activate(playing()));
    let answer = FromClient::Handshake(handshake());
    server.take(Some(&answer)).unwrap();
    assert!(server.clone().take(Some(&state(true, true))).is_err());
    assert!(server.activate(playing()));
    // Streams and states went on all the time.
    assert!(server.is_streaming(Stream::Player) && server.may_tell(Role::Metadata));
    assert!(server.take(Some(&answer)).is_err(), "nobody asked for one");
}

#[test]
fn pairings_are_counted_since_the_last_handshake() {
    let pair = active(&[Activity::Pairing], &[]);
    let init = FromClient::PairInit(pair::ClientInit {
        pairing_index: 1,
        commit_b: None,
    });
    let mut server = Server::new();
    server.take(Some(&hello_of_client())).unwrap();
    server.activate(active(&[], &[]));
    // Before the first one it is a fault, not an old one.
    assert!(server.expect().is_pairing);
    assert!(server.clone().take(Some(&init)).is_err());
    server.activate(pair);
    server.activate(pair);
    assert_eq!(server.pairing_index(), 2);
    assert!(server.expect().is_pairing && server.take(Some(&init)).is_ok());
    // During a new handshake they are left out, also while the pairing goes on (§7.8).
    let mut busy = server.clone();
    assert!(busy.begin_handshake() && !busy.expect().is_pairing);
    server.activate(active(&[], &[]));
    assert!(!server.expect().is_pairing, "late ones are left out");
    server.begin_handshake();
    let answer = FromClient::Handshake(handshake());
    server.take(Some(&answer)).unwrap();
    assert_eq!(server.pairing_index(), 0);
}

fn activation(next: Active) -> FromServer {
    FromServer::Activate(server::Activate {
        activities: next.activities,
        active_roles: Some(Roles {
            known: next.roles,
            ..Default::default()
        }),
        pairing: next
            .activities
            .has(Activity::Pairing)
            .then_some(pair::Choice {
                method: pair::Method::StaticCode,
                format: None,
            }),
    })
}

fn hello_of_server() -> FromServer {
    FromServer::Hello(server::Hello {
        name: Default::default(),
        languages: None,
        source: None,
    })
}

fn asks_source(command: SourceCommand) -> FromServer {
    FromServer::Command(server::Command {
        source: Some(command),
        ..Default::default()
    })
}

fn joined() -> Client {
    let mut client = Client::new(true);
    client.take(Some(&hello_of_server())).unwrap();
    client.take(Some(&activation(playing()))).unwrap();
    assert_eq!(client.apply(playing()).tell, Set::of(ALL));
    assert!(client.tell(true, 1));
    client
}

#[test]
fn a_client_waits_for_the_server_and_for_its_clock() {
    let mut client = Client::new(true);
    assert!(client.clone().take(None).is_err() && !client.may_send());
    assert!(client.clone().take(Some(&activation(playing()))).is_err());
    client.take(Some(&hello_of_server())).unwrap();
    assert!(client.clone().take(Some(&hello_of_server())).is_err());
    assert!(!client.tell(true, 1));
    client.take(Some(&activation(playing()))).unwrap();
    client.apply(playing());
    assert!(client.may_send() && !client.tell(true, 0) && client.tell(true, 1));
    // Later states do not wait: the filter lasts as long as the connection.
    assert!(client.tell(true, 0));

    client
        .take(Some(&FromServer::Handshake(handshake())))
        .unwrap();
    assert!(!client.may_send() && client.clone().take(None).is_err());
    client.take(Some(&activation(playing()))).unwrap();
    assert!(client.may_send());
}

#[test]
fn a_client_streams_its_source_only_while_it_is_wanted() {
    let start = asks_source(SourceCommand::Start);
    let stop = asks_source(SourceCommand::Stop(None));
    let mut client = joined();
    assert!(!client.open_source() && !client.end_source());
    client.take(Some(&start)).unwrap();
    client.take(Some(&stop)).unwrap();
    assert!(!client.open_source(), "taken back");
    client.take(Some(&start)).unwrap();
    client.take(Some(&start)).unwrap();
    assert!(client.open_source() && client.source_is_open());
    // Another start while it runs is no promise for later.
    client.take(Some(&start)).unwrap();
    assert!(!client.tell(false, 1), "first the stream has to end");
    assert!(client.end_source() && !client.open_source());
    assert!(client.tell(false, 1));
    client.take(Some(&start)).unwrap();
    assert!(!client.source_is_wanted(), "it is not there");
    assert!(client.tell(true, 1) && !client.open_source());

    // Without playback, or without the role, it ends.
    for next in [
        active(&[], ALL),
        active(&[Activity::Playback], &[Role::Player]),
    ] {
        let mut client = joined();
        client.take(Some(&start)).unwrap();
        assert!(client.open_source());
        assert!(client.apply(next).end_source && !client.source_is_open());
        assert!(!client.open_source());
    }
}

#[test]
fn what_an_activation_takes_away_is_cleared() {
    let mut client = joined();
    let start = FromServer::StreamStart(server::StreamStart {
        player: Some(pcm()),
        artwork: Some(super::super::wire::Artwork {
            channels: Vec::new(),
        }),
        ..Default::default()
    });
    client.take(Some(&start)).unwrap();
    assert!(client.is_streaming(Stream::Player));
    assert_eq!(client.take_data(Stream::Player), Ok(true));
    assert_eq!(client.take_data(Stream::Visualizer), Ok(false));
    let mut early = client.clone();
    early
        .take(Some(&FromServer::Handshake(handshake())))
        .unwrap();
    assert!(early.is_streaming(Stream::Player) && early.take_data(Stream::Player).is_err());
    let applied = client.apply(active(&[], &[Role::Player, Role::Artwork]));
    let gone = [Role::Player, Role::Source, Role::Visualizer, Role::Metadata];
    assert_eq!(applied.clear, Set::of(&gone));
    assert!(client.is_streaming(Stream::Artwork) && !client.is_streaming(Stream::Player));
    let end = FromServer::StreamEnd(server::StreamEnd { roles: None });
    client.take(Some(&end)).unwrap();
    assert!(!client.is_streaming(Stream::Artwork));
}

/// Both sides do anything that they may, while messages are on their way in both directions.
/// Neither ever finds a fault in the other, and sound of a source is used exactly while it is
/// wanted. All messages are written and read again, with what each side expects at that moment.
#[test]
fn at_random_two_honest_sides_never_quarrel() {
    let mut dice = 0x5eed_u64;
    let mut throw = |sides: u64| {
        dice ^= dice << 13;
        dice ^= dice >> 7;
        dice ^= dice << 17;
        dice % sides
    };
    /// A message, or sound of the source.
    #[allow(clippy::large_enum_variant, reason = "only a test")]
    enum Sent {
        Message(FromClient),
        Sound,
    }
    let (mut opened, mut sounds, mut unwanted, mut handshakes) = (0, 0, 0, 0);
    let (mut refusals, mut unheard, mut streams) = (0, 0, 0);
    for _ in 0..2_000 {
        let mut server = Server::new();
        let mut client = Client::new(true);
        let mut down: VecDeque<FromServer> = [hello_of_server()].into();
        let mut up: VecDeque<Sent> = VecDeque::new();
        // Kept apart from what is tested.
        let mut is_wanted = false;
        // Since a handshake began, as a refusal can get lost in it.
        let mut is_unsure = false;
        for _ in 0..300 {
            // Once all has arrived, both sides think the same, also after refusals that crossed.
            if down.is_empty() && up.is_empty() {
                let (mut ours, mut theirs) = (server.active(), client.active());
                if is_unsure {
                    ours.activities.remove(Activity::Pairing);
                    theirs.activities.remove(Activity::Pairing);
                }
                assert_eq!(ours, theirs);
                for stream in [Stream::Player, Stream::Artwork] {
                    assert_eq!(server.streams().has(stream), client.is_streaming(stream));
                }
            }
            match throw(12) {
                0..=2 => {
                    let Some(message) = down.pop_front() else {
                        continue;
                    };
                    let read = FromServer::read(&message.json(), &client.expect());
                    let read = read.expect("the server writes well");
                    client.take(read.as_ref()).expect("the server is honest");
                    match message {
                        FromServer::Hello(_) => up.push_back(Sent::Message(hello_of_client())),
                        FromServer::Handshake(noise) => {
                            up.push_back(Sent::Message(FromClient::Handshake(noise)));
                        }
                        FromServer::Activate(activate) => {
                            let next = Active {
                                activities: activate.activities,
                                roles: activate.active_roles.unwrap().known,
                            };
                            let pairs = next.activities.has(Activity::Pairing);
                            let pairing_index = client.pairing_index();
                            if pairs && throw(2) == 0 {
                                let abort = pair::ClientAbort {
                                    pairing_index,
                                    reason: Some(pair::AbortReason::MethodNotSupported),
                                };
                                up.push_back(Sent::Message(FromClient::PairAbort(abort)));
                                continue;
                            }
                            if client.apply(next).end_source {
                                up.push_back(Sent::Message(close()));
                            }
                            if pairs {
                                let pending = pair::Pending {
                                    pairing_index,
                                    message: None,
                                };
                                up.push_back(Sent::Message(FromClient::PairPending(pending)));
                            }
                        }
                        _ => {}
                    }
                }
                3..=5 => match up.pop_front() {
                    Some(Sent::Message(message)) => {
                        let read = FromClient::read(&message.json(), &server.expect());
                        let read = read.expect("the client writes well");
                        server.take(read.as_ref()).expect("the client is honest");
                        if matches!(message, FromClient::State(ref state) if !state.available) {
                            is_wanted = false;
                        }
                        if matches!(message, FromClient::PairAbort(_)) {
                            refusals += 1;
                            unheard += u32::from(read.is_none());
                        }
                    }
                    Some(Sent::Sound) => {
                        let sound = server.take_audio().expect("the sound was asked for");
                        assert_eq!(sound == Sound::Use, is_wanted);
                        sounds += u32::from(is_wanted);
                        unwanted += u32::from(!is_wanted);
                    }
                    None => {}
                },
                6 => {
                    let next = match throw(5) {
                        0 => playing(),
                        1 => active(&[], ALL),
                        2 | 3 => {
                            let mut next = server.active();
                            next.activities.add(Activity::Pairing);
                            next
                        }
                        _ => active(&[Activity::Playback], &[Role::Player]),
                    };
                    let ends = server.to_end(next);
                    if !ends.is_empty() && server.end(ends) {
                        let roles = Some(ends);
                        down.push_back(FromServer::StreamEnd(server::StreamEnd { roles }));
                    }
                    if server.activate(next) {
                        is_unsure &= next.activities.has(Activity::Pairing);
                        is_wanted &=
                            next.activities.has(Activity::Playback) && next.roles.has(Role::Source);
                        down.push_back(activation(next));
                    }
                }
                7 if server.start_source() => {
                    is_wanted = true;
                    down.push_back(asks_source(SourceCommand::Start));
                }
                8 if throw(2) == 0 => {
                    let start = if throw(2) == 0 && server.start(Stream::Player) {
                        server::StreamStart {
                            player: Some(pcm()),
                            ..Default::default()
                        }
                    } else if server.start(Stream::Artwork) {
                        server::StreamStart {
                            artwork: Some(super::super::wire::Artwork {
                                channels: Vec::new(),
                            }),
                            ..Default::default()
                        }
                    } else {
                        continue;
                    };
                    streams += 1;
                    down.push_back(FromServer::StreamStart(start));
                }
                8 if throw(2) == 0 => {
                    is_wanted = false;
                    if server.stop_source() {
                        down.push_back(asks_source(SourceCommand::Stop(None)));
                    }
                }
                9 if throw(4) == 0 && server.begin_handshake() => {
                    handshakes += 1;
                    // Until the next activation that nobody can refuse.
                    is_unsure = true;
                    down.push_back(FromServer::Handshake(handshake()));
                }
                10 if client.source_is_open() => {
                    if throw(3) > 0 {
                        up.push_back(Sent::Sound);
                    } else if client.end_source() {
                        up.push_back(Sent::Message(close()));
                    }
                }
                10 if client.source_is_wanted() => {
                    if throw(4) == 0 && client.end_source() {
                        up.push_back(Sent::Message(close()));
                    } else if client.open_source() {
                        opened += 1;
                        up.push_back(Sent::Message(open()));
                    }
                }
                11 => {
                    let is_available = throw(4) > 0;
                    if client.tell(is_available, 1) {
                        up.push_back(Sent::Message(state(is_available, true)));
                    }
                }
                _ => {}
            }
        }
    }
    // So that this does not pass because nothing happens.
    assert!(
        opened > 100 && sounds > 100 && unwanted > 100 && handshakes > 100,
        "{opened} {sounds} {unwanted} {handshakes}"
    );
    assert!(
        refusals > 100 && unheard > 10 && streams > 100,
        "{refusals} {unheard} {streams}"
    );
}
