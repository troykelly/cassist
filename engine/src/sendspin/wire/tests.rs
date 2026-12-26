// SPDX-License-Identifier: Apache-2.0

use super::{
    binary::{
        pieces, Ahead, ArtworkStep, Audio, FromClient, FromServer, Seen, Sighting, SourceAudio,
        Whole, ARTWORK, AUDIO, AUDIO_HEAD, JSON, MAX_BODY, MAX_PART, SOURCE_AUDIO,
    },
    client::{self, Message as Client},
    json, pair,
    server::{self, Message as Server},
    *,
};
use serde_json::{json, Value};

const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

fn key() -> Id {
    Raw(std::array::from_fn(|index| index as u8))
}

fn message(kind: &str, payload: Value) -> Vec<u8> {
    json!({"type": kind, "payload": payload})
        .to_string()
        .into_bytes()
}

fn all_of_client() -> client::Expect {
    client::Expect {
        roles: Set::of(Role::ALL),
        orders: Set::of(client::Order::ALL),
        is_pairing: true,
    }
}

fn all_of_server() -> server::Expect {
    server::Expect {
        roles: Set::of(Role::ALL),
        is_playing: true,
        client_orders: Set::of(client::ClientOrder::ALL),
        player_orders: Set::of(client::PlayerOrder::ALL),
        source_orders: Set::of(client::SourceOrder::ALL),
        is_pairing: true,
    }
}

fn from_client(kind: &str, payload: Value) -> Result<Option<Client>> {
    Client::read(&message(kind, payload), &all_of_client())
}

fn from_server(kind: &str, payload: Value) -> Result<Option<Server>> {
    Server::read(&message(kind, payload), &all_of_server())
}

fn flac_header(rate: u32, channels: u32, depth: u32) -> [u8; FLAC_HEADER] {
    let mut header = [0; FLAC_HEADER];
    header[..8].copy_from_slice(b"fLaC\x80\0\0\x22");
    let packed = rate << 12 | (channels - 1) << 9 | (depth - 1) << 4;
    header[18..22].copy_from_slice(&packed.to_be_bytes());
    header
}

fn flac() -> Value {
    json!({
        "codec": "flac", "sample_rate": 48000, "channels": 2, "bit_depth": 24,
        "codec_header": STANDARD.encode(flac_header(48_000, 2, 24)),
    })
}

fn hello() -> Value {
    json!({
        "name": "Kitchen",
        "device_info": {"product_name": "One", "manufacturer": "Made up", "software_version": "1", "mac_address": "02:00:00:00:00:01"},
        "supported_roles": ["player@v1", "visualizer@v1"],
        "player@v1_support": {
            "supported_formats": [
                {"codec": "flac", "channels": 2, "sample_rate": 48000, "bit_depth": 24},
                {"codec": "opus", "channels": 2, "sample_rate": 48000, "bit_depth": 0},
            ],
            "buffer_capacity": 1000000,
        },
        "visualizer@v1_support": {"buffer_capacity": 9000},
        "supported_pair_methods": {
            "pairing_psk": {"locations": ["leaflet"]},
            "static_pairing_code": {},
            "dynamic_pairing_code": {"out_channels": ["speaker"], "formats": ["digits"]},
        },
        "unpaired_access": {"enabled": false},
    })
}

fn state() -> Value {
    json!({
        "available": true,
        "client": {"supported_commands": ["set_name"], "name": "Kitchen"},
        "player": {
            "volume": 35, "muted": false, "output_delay_ms": 20, "required_lead_time_ms": 300,
            "min_buffer_ms": 150, "supported_commands": ["volume", "mute"],
            "format": {"codec": "pcm", "channels": 2, "sample_rate": 44100, "bit_depth": 16},
            "multichannel_group": {
                "id": KEY, "name": "Pair", "speakers": [{"channel": "front_left"}],
            },
        },
        "source": {"signal": "present", "supported_commands": ["set_name"], "name": "Records"},
        "artwork": {"channels": [
            {"source": "none"},
            {"source": "artist", "format": "png", "width": 64, "height": 32},
        ]},
        "visualizer": {
            "types": ["peak", "spectrum"], "rate_max": 30,
            "spectrum": {"n_disp_bins": 16, "scale": "mel", "f_min": 20, "f_max": 16000},
        },
    })
}

/// Everything that a client can send, as the specification writes it.
fn of_client() -> Vec<(&'static str, Value)> {
    let tag = URL_SAFE_NO_PAD.encode([7; 64]);
    let sealed = URL_SAFE_NO_PAD.encode([8; 48]);
    vec![
        ("noise/handshake", json!({"data": "AQID"})),
        ("client/hello", hello()),
        ("client/time", json!({"client_transmitted": -5})),
        ("client/state", state()),
        ("client/command", json!({"controller": {"command": "play"}})),
        (
            "client/command",
            json!({"controller": {"command": "volume", "volume": 100}}),
        ),
        (
            "client/command",
            json!({"controller": {"command": "mute", "mute": true}}),
        ),
        (
            "client/command",
            json!({"controller": {"command": "seek", "position_ms": 5}}),
        ),
        (
            "client/command",
            json!({"controller": {"command": "seek_relative", "offset_ms": -5}}),
        ),
        ("client/leave", json!({})),
        ("client-stream/start", json!({"source": flac()})),
        ("client-stream/end", json!({})),
        ("client-stream/end", json!({"roles": ["source"]})),
        ("client/goodbye", json!({"reason": "restart"})),
        (
            "client/pair-pending",
            json!({"pairing_index": 1, "message": "Press"}),
        ),
        (
            "client/pair-init",
            json!({"pairing_index": 1, "commit_B": KEY}),
        ),
        ("client/pair-auth", json!({"pake_msg_2": KEY})),
        ("client/pair-retry", json!({})),
        (
            "client/pair-confirm",
            json!({"client_kc": tag, "wrapped_nonce_B": sealed}),
        ),
        ("client/pair-finalize", json!({"wrapped_psk": sealed})),
        (
            "pair/abort",
            json!({"pairing_index": 2, "reason": "user_cancelled"}),
        ),
    ]
}

/// Everything that a server can send.
fn of_server() -> Vec<(&'static str, Value)> {
    let tag = URL_SAFE_NO_PAD.encode([7; 64]);
    vec![
        ("noise/handshake", json!({"data": "AQID"})),
        (
            "server/hello",
            json!({
                "name": "Cassist", "languages": ["de", "en-AU"],
                "source@v1_support": {"supported_codecs": ["flac", "pcm"]},
            }),
        ),
        ("server/activate", json!({"activities": []})),
        (
            "server/activate",
            json!({
                "activities": ["playback", "pairing"], "active_roles": ["player@v1"],
                "pairing": {"method": "dynamic_pairing_code", "format": "digits"},
            }),
        ),
        (
            "server/time",
            json!({
                "client_transmitted": 1, "server_received": 2, "server_transmitted": 3,
            }),
        ),
        (
            "server/state",
            json!({
                "metadata": {
                    "timestamp": 1, "title": "Ä", "artist": "b", "album_artist": "c", "album": "d",
                    "year": 1999, "track": 1,
                    "progress": {
                        "track_progress": 0, "track_duration": 0, "playback_speed": 1000,
                    },
                },
                "controller": {
                    "supported_commands": ["play", "seek"], "volume": 35, "muted": false,
                    "repeat": "all", "shuffle": true, "seek_max_ms": 100,
                },
                "color": {
                    "timestamp": 1, "background_dark": [0, 0, 0], "background_light": [255, 255, 255],
                    "primary": [1, 2, 3], "accent": [4, 5, 6], "on_dark": [250, 250, 250],
                    "on_light": [5, 5, 5],
                },
            }),
        ),
        (
            "server/command",
            json!({"client": {"command": "set_name", "name": "Bath"}}),
        ),
        (
            "server/command",
            json!({"player": {"command": "volume", "volume": 0}}),
        ),
        (
            "server/command",
            json!({"player": {"command": "mute", "mute": false}}),
        ),
        (
            "server/command",
            json!({
                "player": {"command": "set_output_delay", "output_delay_ms": 5000},
            }),
        ),
        (
            "server/command",
            json!({"player": {
                "command": "set_multichannel_group",
                "multichannel_group": {"id": KEY, "speakers": [{"channel": "lfe"}]},
            }}),
        ),
        (
            "server/command",
            json!({"player": {"command": "set_multichannel_group"}}),
        ),
        ("server/command", json!({"source": {"command": "start"}})),
        (
            "server/command",
            json!({"source": {"command": "stop", "unsupported_format": true}}),
        ),
        (
            "server/command",
            json!({"source": {"command": "set_name", "name": ""}}),
        ),
        (
            "stream/start",
            json!({
                "server_transmitted": 9,
                "player": flac(),
                "artwork": {"channels": [
                    {"source": "album", "format": "jpeg", "width": 8, "height": 8},
                ]},
                "visualizer": {
                    "types": ["beat", "spectrum"], "rate_max": 30, "tracks_downbeats": false,
                    "spectrum": {"n_disp_bins": 1, "scale": "log", "f_min": 0, "f_max": 1},
                },
            }),
        ),
        (
            "stream/clear",
            json!({
                "server_transmitted": 9, "from_timestamp": 10, "roles": ["player", "visualizer"],
            }),
        ),
        ("stream/end", json!({})),
        ("stream/end", json!({"roles": ["artwork"]})),
        (
            "group/update",
            json!({
                "playback_state": "stopped", "group_id": KEY, "group_name": "Cassist",
            }),
        ),
        ("server/unpair", json!({})),
        ("server/pair-init", json!({"nonce_A": KEY})),
        ("server/pair-init", json!({})),
        ("server/pair-auth", json!({"pake_msg_1": KEY})),
        ("server/pair-confirm", json!({"server_kc": tag})),
        ("server/pair-finalize", json!({})),
        ("pair/abort", json!({"reason": "pairing_code_mismatch"})),
    ]
}

/// Sorts lists of words, whose order says nothing.
fn sorted(mut value: Value) -> Value {
    match &mut value {
        Value::Array(list) => {
            for one in list.iter_mut() {
                *one = sorted(one.take());
            }
            if list.iter().all(Value::is_string) {
                list.sort_by_key(|one| one.to_string());
            }
        }
        Value::Object(fields) => {
            for one in fields.values_mut() {
                *one = sorted(one.take());
            }
        }
        _ => {}
    }
    value
}

/// Reading and writing again gives the same message: no field is lost, renamed or made up.
#[test]
fn every_message_comes_out_as_it_went_in() {
    let same = |kind: &str, payload: Value, again: Vec<u8>| {
        let again: Value = serde_json::from_slice(&again).unwrap();
        let before = json!({"type": kind, "payload": payload});
        assert_eq!(sorted(again), sorted(before));
    };
    for (kind, payload) in of_client() {
        let read = from_client(kind, payload.clone()).expect(kind).expect(kind);
        same(kind, payload, read.json());
    }
    for (kind, payload) in of_server() {
        let read = from_server(kind, payload.clone()).expect(kind).expect(kind);
        same(kind, payload, read.json());
    }
    // So that none is forgotten above.
    for kind in Client::KINDS {
        assert!(of_client().iter().any(|(one, _)| one == kind), "{kind}");
    }
    for kind in Server::KINDS {
        assert!(of_server().iter().any(|(one, _)| one == kind), "{kind}");
    }
}

/// Calls `each` with every payload that has one field less, or `null` in its place.
fn damaged(value: &Value, path: &str, each: &mut dyn FnMut(&str, bool, Value)) {
    if let Value::Object(fields) = value {
        for (name, inner) in fields {
            let path = format!("{path}/{name}");
            let mut without = fields.clone();
            without.remove(name);
            each(&path, true, without.into());
            let mut empty = fields.clone();
            empty.insert(name.clone(), Value::Null);
            each(&path, false, empty.into());
            let mut inners = Vec::new();
            damaged(inner, &path, &mut |path, is_gone, inner| {
                inners.push((path.to_owned(), is_gone, inner));
            });
            for (path, is_gone, inner) in inners {
                let mut fields = fields.clone();
                fields.insert(name.clone(), inner);
                each(&path, is_gone, fields.into());
            }
        }
    }
}

/// §8: `null` is never a value, also where a field can be left out. Only what has a rule of its
/// own is read all the same.
#[test]
fn null_is_never_a_value() {
    let mut tried = 0;
    for (kind, payload) in of_client() {
        damaged(&payload, kind, &mut |path, is_gone, payload| {
            if is_gone {
            } else if path.starts_with("client/state/player/format/") {
                // A wish that no list can hold counts as absent, and is not checked.
                assert!(from_client(kind, payload).is_ok(), "{path}");
            } else {
                tried += 1;
                let fault = from_client(kind, payload).expect_err(path);
                assert_eq!(fault.what, What::Type, "{path}");
            }
        });
    }
    for (kind, payload) in of_server() {
        damaged(&payload, kind, &mut |path, is_gone, payload| {
            if !is_gone {
                tried += 1;
                let fault = from_server(kind, payload).expect_err(path);
                assert_eq!(fault.what, What::Type, "{path}");
            }
        });
    }
    assert!(tried > 150, "{tried}");
}

/// The fields that may be missing, and no others.
#[test]
fn only_what_is_optional_can_be_missing() {
    let mut fine = std::collections::BTreeSet::new();
    let mut note = |kind: &str, before: &Value, after: &Value, is_read: bool| {
        if is_read {
            fine.insert(format!("{kind} {}", gone(before, after)));
        }
    };
    for (kind, payload) in of_client() {
        damaged(&payload, kind, &mut |_, is_gone, after| {
            if is_gone {
                note(
                    kind,
                    &payload,
                    &after,
                    from_client(kind, after.clone()).is_ok(),
                );
            }
        });
    }
    for (kind, payload) in of_server() {
        damaged(&payload, kind, &mut |_, is_gone, after| {
            if is_gone {
                note(
                    kind,
                    &payload,
                    &after,
                    from_server(kind, after.clone()).is_ok(),
                );
            }
        });
    }
    let expected = [
        "client-stream/end roles",
        "client-stream/start source",
        "client/command controller",
        "client/hello device_info",
        "client/hello mac_address",
        "client/hello manufacturer",
        "client/hello product_name",
        "client/hello software_version",
        "client/hello dynamic_pairing_code",
        "client/hello locations",
        // Read, but such a role must not be activated (§10.6).
        "client/hello player@v1_support",
        "client/hello static_pairing_code",
        "client/hello visualizer@v1_support",
        "client/pair-confirm wrapped_nonce_B",
        "client/pair-init commit_B",
        "client/pair-pending message",
        "client/state artwork",
        "client/state bit_depth",
        "client/state channels",
        "client/state client",
        "client/state codec",
        "client/state format",
        "client/state multichannel_group",
        "client/state name",
        "client/state player",
        "client/state sample_rate",
        "client/state source",
        "client/state supported_commands",
        "client/state visualizer",
        "server/activate active_roles",
        "server/command client",
        "server/command multichannel_group",
        "server/command player",
        "server/command source",
        "server/command unsupported_format",
        "server/hello languages",
        "server/hello source@v1_support",
        "server/pair-init nonce_A",
        "server/state accent",
        "server/state album",
        "server/state album_artist",
        "server/state artist",
        "server/state background_dark",
        "server/state background_light",
        "server/state color",
        "server/state controller",
        "server/state metadata",
        "server/state on_dark",
        "server/state on_light",
        "server/state primary",
        "server/state progress",
        "server/state title",
        "server/state track",
        "server/state year",
        "stream/clear from_timestamp",
        "stream/clear roles",
        "stream/end roles",
        "stream/start artwork",
        "stream/start player",
        "stream/start visualizer",
    ];
    assert_eq!(fine, expected.map(str::to_owned).into());
}

/// The name of the one field that `after` does not have.
fn gone(before: &Value, after: &Value) -> String {
    let (Value::Object(before), Value::Object(after)) = (before, after) else {
        panic!("only objects lose a field");
    };
    for (name, value) in before {
        match after.get(name) {
            None => return name.clone(),
            Some(other) if other != value => return gone(value, other),
            Some(_) => {}
        }
    }
    panic!("nothing is missing");
}

#[test]
fn json_is_as_strict_as_it_has_to_be() {
    let read = |text: &str| Client::read(text.as_bytes(), &all_of_client());
    let time = |number: &str| {
        let text =
            format!(r#"{{"type":"client/time","payload":{{"client_transmitted":{number}}}}}"#);
        match read(&text) {
            Ok(Some(Client::Time(time))) => Ok(time.client_transmitted),
            Ok(other) => panic!("{other:?}"),
            Err(fault) => Err(fault.what),
        }
    };
    assert_eq!(time("48000"), Ok(48_000));
    assert_eq!(time("48000.0"), Ok(48_000));
    assert_eq!(time("4.8e4"), Ok(48_000));
    assert_eq!(time("-0"), Ok(0));
    assert_eq!(time("9223372036854775807"), Ok(i64::MAX));
    assert_eq!(time("-9223372036854775808.0"), Ok(i64::MIN));
    // What does not fit is refused, never moved to the end of the range.
    for huge in [
        "9223372036854775808",
        "9223372036854775808.0",
        "18446744073709551615",
        "1e20",
        "-1e300",
    ] {
        assert_eq!(time(huge), Err(What::Value), "{huge}");
    }
    for none in ["NaN", "Infinity", "1e999", "01"] {
        assert_eq!(time(none), Err(What::Json), "{none}");
    }
    assert_eq!(time("0.5"), Err(What::Type));
    assert_eq!(time("\"1\""), Err(What::Type));
    assert_eq!(time("true"), Err(What::Type));

    let twice = r#"{"type":"client/leave","payload":{"a":1,"a":1}}"#;
    assert_eq!(read(twice).unwrap_err().what, What::Json);
    let after = r#"{"type":"client/leave","payload":{}} x"#;
    assert_eq!(read(after).unwrap_err().what, What::Json);
    for broken in [
        "[]",
        "1",
        "{}",
        r#"{"type":1,"payload":{}}"#,
        r#"{"type":"a","payload":[]}"#,
    ] {
        assert_eq!(read(broken).unwrap_err().what, What::Envelope, "{broken}");
    }
    assert_eq!(read("").unwrap_err().what, What::Json);
    for bytes in [&b"\"\xff\""[..], b"\"\xe2\x82\"", b"\"\\ud800\""] {
        let text = [b"{\"type\":\"a\",\"payload\":{\"b\":", bytes, b"}}"].concat();
        let fault = Client::read(&text, &all_of_client()).unwrap_err();
        assert_eq!(fault.what, What::Json, "{bytes:?}");
    }

    // Refused by its length alone, before anything of it is kept.
    let long = |length: usize| {
        let head = r#"{"type":"client/leave","payload":{"a":""#;
        format!("{head}{}\"}}}}", "x".repeat(length - head.len() - 3))
    };
    assert_eq!(long(MAX_JSON).len(), MAX_JSON);
    assert!(read(&long(MAX_JSON)).is_ok());
    assert_eq!(read(&long(MAX_JSON + 1)).unwrap_err(), Fault::TOO_LARGE);

    // The message is level 1 and its payload level 2, so 8 more fit.
    for (more, is_good) in [(8, true), (9, false), (10_000, false)] {
        let inner = "[".repeat(more) + &"]".repeat(more);
        let text = format!(r#"{{"type":"client/leave","payload":{{"a":{inner}}}}}"#);
        assert_eq!(read(&text).is_ok(), is_good, "{more}");
    }
}

#[test]
fn what_is_not_known_is_left_out_and_what_is_on_the_wrong_side_is_not() {
    let empty = json!({});
    assert_eq!(from_client("client/new", empty.clone()), Ok(None));
    assert_eq!(from_server("server/new", empty.clone()), Ok(None));
    // Two belong to both sides.
    let both = ["noise/handshake", "pair/abort"];
    for kind in Server::KINDS.iter().filter(|kind| !both.contains(kind)) {
        assert_eq!(
            from_client(kind, empty.clone()),
            Err(Fault::SEQUENCE),
            "{kind}"
        );
    }
    for kind in Client::KINDS.iter().filter(|kind| !both.contains(kind)) {
        assert_eq!(
            from_server(kind, empty.clone()),
            Err(Fault::SEQUENCE),
            "{kind}"
        );
    }
    // Late messages of a pairing that is over are not even looked at.
    let mut late = 0;
    for kind in Client::KINDS.iter().filter(|kind| kind.contains("pair")) {
        assert!(
            from_client(kind, json!({"pairing_index": null})).is_err()
                || *kind == "client/pair-retry"
        );
        let read = Client::read(
            &message(kind, json!({"pairing_index": null})),
            &Default::default(),
        );
        assert_eq!(read, Ok(None), "{kind}");
        late += 1;
    }
    for kind in Server::KINDS
        .iter()
        .filter(|kind| kind.contains("/pair") || kind.contains("pair/"))
    {
        let read = Server::read(&message(kind, json!({"reason": null})), &Default::default());
        assert_eq!(read, Ok(None), "{kind}");
        late += 1;
    }
    assert_eq!(late, 12);
    // An unknown field changes nothing.
    let mut more = state();
    more["_other"] = json!({"a": null});
    more["player"]["new"] = json!(null);
    assert_eq!(
        from_client("client/state", more),
        from_client("client/state", state())
    );
}

#[test]
fn a_role_that_is_not_active_is_not_looked_at() {
    let nobody = client::Expect::default();
    let broken = json!({
        "available": false, "player": 1, "source": null, "artwork": [], "visualizer": "",
    });
    let read = Client::read(&message("client/state", broken.clone()), &nobody);
    assert_eq!(read, Ok(Some(Client::State(Default::default()))));
    assert!(from_client("client/state", broken).is_err());
    let read = Client::read(
        &message("client/command", json!({"controller": 1})),
        &nobody,
    );
    assert_eq!(read, Ok(Some(Client::Command(Default::default()))));

    let nobody = server::Expect::default();
    let start = json!({"server_transmitted": 1, "player": 1, "artwork": 1, "visualizer": 1});
    let read = Server::read(&message("stream/start", start.clone()), &nobody);
    let empty = server::StreamStart {
        server_transmitted: 1,
        ..Default::default()
    };
    assert_eq!(read, Ok(Some(Server::StreamStart(empty.clone()))));
    let read = Server::read(
        &message(
            "server/state",
            json!({"metadata": 1, "controller": 1, "color": 1}),
        ),
        &nobody,
    );
    assert_eq!(read, Ok(Some(Server::State(Default::default()))));
    let read = Server::read(
        &message("server/command", json!({"player": 1, "source": 1})),
        &nobody,
    );
    assert_eq!(read, Ok(Some(Server::Command(Default::default()))));

    // Without `playback`, sound is not looked at, but pictures are (§10.16).
    let quiet = server::Expect {
        is_playing: false,
        ..all_of_server()
    };
    let read = |start| Server::read(&message("stream/start", start), &quiet);
    assert_eq!(read(start).unwrap_err().field, "artwork");
    let start = json!({"server_transmitted": 1, "player": 1, "visualizer": 1});
    assert_eq!(read(start), Ok(Some(Server::StreamStart(empty.clone()))));
}

#[test]
fn a_command_that_is_not_offered_is_left_out() {
    let few = client::Expect {
        orders: Set::of(&[client::Order::Play]),
        ..all_of_client()
    };
    let read = |command: Value| {
        let text = message("client/command", json!({"controller": command}));
        match Client::read(&text, &few) {
            Ok(Some(Client::Command(command))) => Ok(command.controller),
            Ok(other) => panic!("{other:?}"),
            Err(fault) => Err(fault),
        }
    };
    assert_eq!(
        read(json!({"command": "play"})),
        Ok(Some(client::Control::Play))
    );
    // Not offered: also without the value that belongs to it.
    assert_eq!(read(json!({"command": "volume"})), Ok(None));
    assert_eq!(read(json!({"command": "dance"})), Ok(None));
    assert_eq!(read(json!({"command": 1})).unwrap_err().what, What::Type);
    let offered = from_client(
        "client/command",
        json!({"controller": {"command": "volume"}}),
    );
    assert_eq!(offered.unwrap_err().what, What::Missing);
    let loud = json!({"controller": {"command": "volume", "volume": 101}});
    assert_eq!(
        from_client("client/command", loud).unwrap_err().what,
        What::Value
    );

    let none = server::Expect {
        roles: Set::of(Role::ALL),
        ..Default::default()
    };
    let text = message(
        "server/command",
        json!({
            "client": {"command": "set_name"}, "player": {"command": "volume", "volume": "loud"},
            "source": {"command": "set_name"},
        }),
    );
    let read = Server::read(&text, &none);
    assert_eq!(read, Ok(Some(Server::Command(Default::default()))));

    // Start and stop need no offer, and any other word is a fault (§15.3).
    let source = |command: &str| {
        let text = message("server/command", json!({"source": {"command": command}}));
        match Server::read(&text, &none) {
            Ok(Some(Server::Command(command))) => Ok(command.source),
            Ok(other) => panic!("{other:?}"),
            Err(fault) => Err(fault.what),
        }
    };
    assert_eq!(source("start"), Ok(Some(client::SourceCommand::Start)));
    assert_eq!(source("stop"), Ok(Some(client::SourceCommand::Stop(None))));
    assert_eq!(source("set_name"), Ok(None));
    assert_eq!(source("dance"), Err(What::Value));

    // The value of another command means nothing, but has to be a good one.
    let play = |volume: Value| {
        let play = json!({"controller": {"command": "play", "volume": volume}});
        from_client("client/command", play)
            .map(|_| ())
            .map_err(|fault| fault.what)
    };
    assert_eq!(play(json!(50)), Ok(()));
    assert_eq!(play(json!(101)), Err(What::Value));
    assert_eq!(play(json!("loud")), Err(What::Type));
    assert_eq!(play(json!(null)), Err(What::Type));
}

#[test]
fn what_belongs_to_nothing_now_is_not_looked_at() {
    // `pairing` without the activity.
    let activate = json!({"activities": ["playback"], "pairing": {"method": null}});
    let read = from_server("server/activate", activate).unwrap();
    let Some(Server::Activate(activate)) = read else {
        panic!("not read");
    };
    assert_eq!(activate.pairing, None);
    // A stream can begin after its role went: it was on its way (§15.6).
    let text = message("client-stream/start", json!({"source": flac()}));
    let read = Client::read(&text, &client::Expect::default()).unwrap();
    let Some(Client::StreamStart(start)) = read else {
        panic!("not read");
    };
    assert!(start.source.is_some());
    // A header without FLAC means nothing, but it is a text.
    let pcm = |header: Value| {
        let source = json!({
            "codec": "pcm", "sample_rate": 48000, "channels": 2, "bit_depth": 16,
            "codec_header": header,
        });
        from_client("client-stream/start", json!({"source": source})).is_ok()
    };
    assert!(pcm(json!("anything")) && !pcm(json!(5)) && !pcm(json!(null)));
}

/// Changes one field of a good message, and looks what comes of it.
fn changed(good: Value, path: &str, value: Value) -> Value {
    let mut changed = good;
    *changed.pointer_mut(path).expect(path) = value;
    changed
}

#[test]
fn values_out_of_range_close_the_connection() {
    let state = |path: &str, value| {
        from_client("client/state", changed(state(), path, value)).map_err(|fault| fault.what)
    };
    let long = "x".repeat(65);
    for (path, value) in [
        ("/client/name", json!(long)),
        ("/player/volume", json!(101)),
        ("/player/volume", json!(-1)),
        ("/player/output_delay_ms", json!(5001)),
        ("/player/min_buffer_ms", json!(5001)),
        ("/player/required_lead_time_ms", json!(-1)),
        ("/player/multichannel_group/id", json!("short")),
        ("/player/multichannel_group/id", json!("!".repeat(43))),
        ("/player/multichannel_group/speakers", json!([])),
        (
            "/player/multichannel_group/speakers/0/channel",
            json!("x".repeat(33)),
        ),
        ("/source/signal", json!("maybe")),
        ("/artwork/channels", json!([])),
        ("/artwork/channels/1/source", json!("cover")),
        ("/artwork/channels/1/format", json!("bmp")),
        ("/artwork/channels/1/width", json!(0)),
        ("/visualizer/rate_max", json!(0)),
        ("/visualizer/spectrum/n_disp_bins", json!(0)),
        ("/visualizer/spectrum/scale", json!("bark")),
        ("/visualizer/spectrum/f_min", json!(-1)),
        ("/visualizer/spectrum/f_max", json!(20)),
    ] {
        assert_eq!(
            state(path, value.clone()),
            Err(What::Value),
            "{path} {value}"
        );
    }
    // What has a rule of its own.
    for (path, value) in [
        (
            "/player/supported_commands",
            json!(["volume", "mute", "dance"]),
        ),
        ("/visualizer/types", json!(["spectrum", "smell"])),
        ("/player/format/codec", json!("mp3")),
        ("/player/format/channels", json!(9)),
        (
            "/player/multichannel_group/speakers/0/channel",
            json!("ceiling"),
        ),
    ] {
        assert!(state(path, value.clone()).is_ok(), "{path} {value}");
    }

    let hello = |path: &str, value| {
        from_client("client/hello", changed(hello(), path, value)).map_err(|fault| fault.what)
    };
    let formats = "/player@v1_support/supported_formats";
    for (path, value) in [
        ("/name", json!(long)),
        ("/device_info/manufacturer", json!(long)),
        ("/supported_roles", json!(["player v1"])),
        (formats, json!([])),
        (
            formats,
            json!([{"codec": "pcm", "channels": 9, "sample_rate": 1, "bit_depth": 1}]),
        ),
        (
            formats,
            json!([{"codec": "opus", "channels": 3, "sample_rate": 1, "bit_depth": 1}]),
        ),
    ] {
        assert_eq!(
            hello(path, value.clone()),
            Err(What::Value),
            "{path} {value}"
        );
    }
    let Ok(Some(Client::Hello(read))) = hello(formats, json!([{"codec": "mp3"}])) else {
        panic!("a codec that is not known is left out");
    };
    assert_eq!(read.player.unwrap().supported_formats, []);

    // Fields without a range of their own take any integer, however large.
    let capacity = "/player@v1_support/buffer_capacity";
    for (value, expected) in [(json!(1e20), u32::MAX), (json!(-1e20), 0), (json!(-1), 0)] {
        let Ok(Some(Client::Hello(read))) = hello(capacity, value) else {
            panic!("not read");
        };
        assert_eq!(read.player.unwrap().buffer_capacity, expected);
    }
    assert!(state("/visualizer/rate_max", json!(1e20)).is_ok());
    assert_eq!(
        state("/visualizer/rate_max", json!(-1e20)),
        Err(What::Value)
    );

    // A place in the music is no time on a clock: out of range it is to be ignored, not a fault.
    for (sent, expected) in [(json!(1e20), i64::MAX), (json!(-1e20), i64::MIN)] {
        let seek = json!({"controller": {"command": "seek", "position_ms": sent}});
        let read = Client::read(&message("client/command", seek), &all_of_client());
        let Ok(Some(Client::Command(command))) = read else {
            panic!("not read");
        };
        assert_eq!(command.controller, Some(client::Control::Seek(expected)));
    }

    let clear = json!({"server_transmitted": 1, "roles": ["artwork"]});
    assert_eq!(
        from_server("stream/clear", clear).unwrap_err().what,
        What::Value
    );
    let roles = |roles| from_server("stream/end", json!({"roles": roles}));
    assert!(roles(json!([])).is_err());
    assert!(roles(json!(["color"])).is_err());
    let none = server::StreamEnd {
        roles: Some(Set::default()),
    };
    assert_eq!(roles(json!(["_ours"])), Ok(Some(Server::StreamEnd(none))));
    let activate = |payload| from_server("server/activate", payload).map_err(|fault| fault.what);
    assert_eq!(
        activate(json!({"activities": ["playback", "playback"]})),
        Err(What::Value)
    );
    assert_eq!(
        activate(json!({"activities": ["pairing"]})),
        Err(What::Missing)
    );
    let digits = json!({"activities": ["pairing"], "pairing": {"method": "dynamic_pairing_code"}});
    assert_eq!(activate(digits), Err(What::Missing));
    let both = json!({"long_term_psk": KEY, "wrapped_psk": URL_SAFE_NO_PAD.encode([0; 48])});
    assert!(from_client("client/pair-finalize", both).is_err());
    assert!(from_client("client/pair-finalize", json!({})).is_err());
}

#[test]
fn the_limits_of_a_server_hold_too() {
    let samples = of_server();
    let change = |kind: &str, path: &str, value: Value| {
        let good = samples
            .iter()
            .find(|(one, payload)| *one == kind && payload.pointer(path).is_some())
            .expect(path);
        from_server(kind, changed(good.1.clone(), path, value)).map_err(|fault| fault.what)
    };
    let text = |length: usize| json!("x".repeat(length));
    for (kind, path, value) in [
        ("server/hello", "/name", text(65)),
        ("server/hello", "/languages", json!([])),
        ("server/hello", "/languages", json!(vec!["en"; 9])),
        ("server/hello", "/languages/0", text(36)),
        ("server/state", "/metadata/title", text(256)),
        ("server/state", "/metadata/artist", text(256)),
        ("server/state", "/metadata/album_artist", text(256)),
        ("server/state", "/metadata/album", text(256)),
        ("server/state", "/metadata/track", json!(0)),
        ("server/state", "/controller/volume", json!(101)),
        ("server/state", "/controller/repeat", json!("twice")),
        ("server/state", "/color/primary", json!([0, 0])),
        ("server/state", "/color/primary", json!([0, 0, 256])),
        ("server/state", "/color/primary", json!([0, 0, -1])),
        ("group/update", "/group_name", text(65)),
        ("group/update", "/group_id", text(42)),
        ("group/update", "/playback_state", json!("paused")),
        ("server/command", "/player/output_delay_ms", json!(5001)),
        ("server/command", "/client/name", text(65)),
        ("stream/start", "/visualizer/types", json!(["smell"])),
    ] {
        let found = change(kind, path, value.clone());
        assert_eq!(found, Err(What::Value), "{kind} {path} {value}");
    }
    assert!(change("server/state", "/metadata/title", text(255)).is_ok());
    // The specification wants no word twice in `activities`, but says nothing of the kind here.
    let twice = json!(["beat", "spectrum", "beat"]);
    assert!(change("stream/start", "/visualizer/types", twice).is_ok());
    let pending = json!({"pairing_index": 1, "message": "x".repeat(201)});
    let fault = from_client("client/pair-pending", pending).unwrap_err();
    assert_eq!(fault.what, What::Value);
}

#[test]
fn a_wish_counts_only_if_the_player_can_play_it() {
    let Ok(Some(Client::Hello(hello))) = from_client("client/hello", hello()) else {
        panic!("not read");
    };
    let support = hello.player.unwrap();
    let wish = |format: Value| {
        let state = changed(state(), "/player/format", format);
        let Ok(Some(Client::State(state))) = from_client("client/state", state) else {
            panic!("not read");
        };
        support.wished(&state.player.unwrap())
    };
    let flac =
        |rate: u32| json!({"codec": "flac", "channels": 2, "sample_rate": rate, "bit_depth": 24});
    assert_eq!(wish(flac(48_000)), Some(support.supported_formats[0]));
    assert_eq!(wish(flac(44_100)), None);
    // The depth means nothing with Opus.
    let opus = json!({"codec": "opus", "channels": 2, "sample_rate": 48000, "bit_depth": 9});
    assert_eq!(wish(opus).map(|format| format.codec), Some(Codec::Opus));
}

#[test]
fn roles_and_ways_that_are_newer_are_counted_or_left_out() {
    let mut hello = hello();
    hello["supported_roles"] = json!([
        "player@v2",
        "player@v1",
        "_mine@v1",
        "smell@v1",
        "player@_experimental"
    ]);
    hello["supported_pair_methods"] = json!({
        "pairing_psk": {}, "by_smell": null,
        "dynamic_pairing_code": {"out_channels": ["display"], "formats": ["morse"]},
    });
    let Ok(Some(Client::Hello(read))) = from_client("client/hello", hello) else {
        panic!("not read");
    };
    assert_eq!(read.supported_roles.known, Set::of(&[Role::Player]));
    assert_eq!(
        (read.supported_roles.others, read.supported_roles.newer),
        (4, 2)
    );
    assert!(read.supported_pair_methods.has(pair::Method::Psk));
    assert!(!read.supported_pair_methods.has(pair::Method::DynamicCode));
}

#[test]
fn text_of_others_has_no_control_characters() {
    let name = "A\u{1b}[31m\nB\u{0}\u{7f}\u{85}C";
    let bye = changed(state(), "/client/name", json!(name));
    let Ok(Some(Client::State(state))) = from_client("client/state", bye) else {
        panic!("not read");
    };
    assert_eq!(state.client.unwrap().name.0, "A[31mBC");
    // The limit counts before that, and in bytes.
    let long = changed(self::state(), "/client/name", json!("ä".repeat(33)));
    assert!(from_client("client/state", long).is_err());
    assert_eq!(fit(&"ä".repeat(40), MAX_NAME).len(), 64);
    assert_eq!(fit(&"a€".repeat(40), 7), "a€a");
}

#[test]
fn a_flac_header_must_name_its_format() {
    let start = |header: &[u8]| {
        let mut source = flac();
        source["codec_header"] = json!(STANDARD.encode(header));
        from_client("client-stream/start", json!({"source": source})).is_ok()
    };
    let good = flac_header(48_000, 2, 24);
    assert!(start(&good));
    // The mark for the last block does not count.
    let mut open = good;
    open[4] = 0;
    assert!(start(&open));
    assert!(!start(&good[..41]));
    assert!(!start(&[&good[..], &[0]].concat()));
    assert!(!start(&flac_header(44_100, 2, 24)));
    assert!(!start(&flac_header(48_000, 1, 24)));
    assert!(!start(&flac_header(48_000, 2, 16)));
    for place in [0, 4, 5, 7] {
        let mut broken = good;
        broken[place] ^= 1;
        assert!(!start(&broken), "{place}");
    }
}

#[test]
fn the_first_message_is_refused_in_the_right_order() {
    let read = |payload: Value| client::Init::from_clear(&message("client/init", payload));
    let good = json!({"client_id": KEY, "version": 1, "suite": "25519_AESGCM_SHA256"});
    let init = client::Init {
        client_id: key(),
        version: Version,
        suite: client::Suite::AesGcm,
    };
    assert_eq!(read(good.clone()), Ok(init.clone()));
    assert_eq!(client::Init::from_clear(&init.clear()), Ok(init));
    // Another version can look quite different, so nothing else is looked at.
    assert_eq!(
        read(json!({"version": 2})),
        Err(client::Refusal::UnsupportedVersion)
    );
    // Also one that is larger than any number of ours.
    for version in [json!(1e20), json!(-1e20)] {
        let refusal = read(json!({"version": version})).unwrap_err();
        assert_eq!(refusal, client::Refusal::UnsupportedVersion);
    }
    let suite = json!({"version": 1, "suite": "448_X"});
    assert_eq!(read(suite), Err(client::Refusal::UnsupportedSuite));
    for (path, value) in [
        ("/version", json!("1")),
        ("/version", json!(null)),
        ("/suite", json!(null)),
        ("/client_id", json!("AAEC")),
        ("/client_id", json!(format!("{KEY}="))),
        // 43 characters, but the last one has bits that belong to no byte.
        ("/client_id", json!(format!("{}9", &KEY[..42]))),
    ] {
        let read = read(changed(good.clone(), path, value.clone()));
        assert_eq!(read, Err(client::Refusal::Malformed), "{path} {value}");
    }
    let mut large = good;
    large["more"] = json!("x".repeat(MAX_CLEAR));
    assert_eq!(read(large), Err(client::Refusal::Malformed));
    assert_eq!(
        client::Init::from_clear(b"GET /"),
        Err(client::Refusal::Malformed)
    );

    let init = server::First::Init(server::Init {
        server_id: key(),
        version: Version,
    });
    assert_eq!(server::First::from_clear(&init.clear()), Ok(init));
    let error = |reason: &str| {
        server::First::from_clear(&message("server/error", json!({"reason": reason})))
    };
    let refused = |reason| Ok(server::First::Error(server::Error { reason }));
    assert_eq!(
        error("malformed"),
        refused(Some(client::Refusal::Malformed))
    );
    assert_eq!(error("tired"), refused(None));
    let other = message("server/init", json!({"server_id": KEY, "version": 2}));
    assert!(server::First::from_clear(&other).is_err());

    let noise = Handshake {
        data: Bytes(vec![1, 2]),
    };
    assert_eq!(Handshake::from_clear(&noise.clear()), Ok(noise));
    assert!(Handshake::from_clear(&message("client/time", json!({"data": "AQ"}))).is_err());
    let choice = server::KeyChoice {
        psk_id: key(),
        psk_category: server::KeyKind::Sentinel,
    };
    assert_eq!(server::KeyChoice::from_bytes(&choice.bytes()), Ok(choice));
    assert!(server::KeyChoice::from_bytes(b"{\"psk_id\":\"a\"}").is_err());
    assert!(server::is_key_answer(server::KEY_ANSWER));
    assert!(!server::is_key_answer(b""));
}

/// Nothing that names a device or opens it gets into a log.
#[test]
fn secrets_and_ids_are_not_printed() {
    let secret = Secret([0xab; 32]);
    let shown = format!("{:?} {:?} {:?}", secret, key(), GroupId::new([0xab; 32]));
    assert_eq!(shown, "Secret(..) Raw<32>(..) GroupId(..)");
    let read = from_client("client/pair-finalize", json!({"long_term_psk": KEY}));
    let shown = format!("{read:?}");
    assert!(
        shown.contains("Secret(..)") && !shown.contains("31"),
        "{shown}"
    );
    let Ok(Some(Client::PairFinalize(read))) = read else {
        panic!("not read");
    };
    assert_eq!(read.long_term_psk, Some(Secret(key().0)));
    let shown = format!("{:?}", from_client("client/hello", hello()));
    for hidden in ["02:00", "Kitchen", "Made up"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    for (kind, payload) in of_server() {
        let shown = format!("{:?}", from_server(kind, payload));
        assert!(!shown.contains("Ä") && !shown.contains("Bath"), "{shown}");
    }
    let raw = b"{\"long_term_psk\":\"secret\"}";
    let shown = format!(
        "{:?} {:?} {:?}",
        FromClient::Json(raw),
        FromServer::Json(raw),
        Bytes(raw.to_vec())
    );
    assert_eq!(shown, "FromClient(..) FromServer(..) Bytes(26)");
}

fn sent(kind: u8, body: &[u8]) -> Vec<Vec<u8>> {
    pieces(kind, body)
        .map(|piece| [piece.head(), piece.data].concat())
        .collect()
}

#[test]
fn long_messages_are_cut_and_put_together_again() {
    let mut whole = Whole::new(300_000);
    for (length, count) in [
        (0, 1),
        (1, 1),
        (MAX_BODY, 1),
        (MAX_BODY + 1, 2),
        // Exactly two full ones, and one byte more.
        (2 * MAX_BODY - 3, 2),
        (2 * MAX_BODY - 2, 3),
        (300_000, 5),
    ] {
        let body: Vec<u8> = (0..length).map(|index| (index % 251) as u8).collect();
        let pieces = sent(AUDIO, &body);
        assert_eq!(pieces.len(), count, "{length}");
        assert!(pieces.iter().all(|piece| piece.len() <= MAX_BODY + 1));
        for (index, piece) in pieces.iter().enumerate() {
            let taken = whole.take(piece, |_| true).unwrap();
            if index + 1 < count {
                assert_eq!(taken, None);
            } else {
                assert_eq!(taken, Some((AUDIO, &body[..])));
            }
        }
    }
    // One that is not known is followed, but not kept.
    let long = vec![0; MAX_BODY + 1];
    for piece in sent(200, &long) {
        assert_eq!(whole.take(&piece, |kind| kind == JSON), Ok(None));
    }
    assert!(whole.buffer.is_empty());
    assert_eq!(whole.take(&[JSON, 1], |_| true), Ok(Some((JSON, &[1][..]))));

    // JSON has a lower limit, and nobody can choose one that is too high.
    let mut whole = Whole::new(usize::MAX);
    let pieces = sent(JSON, &vec![b' '; MAX_JSON + 1]);
    assert_eq!(whole.take(&pieces[0], |_| true), Ok(None));
    assert_eq!(whole.take(&pieces[1], |_| true), Err(Fault::TOO_LARGE));
    let mut whole = Whole::new(usize::MAX);
    let ends = sent(AUDIO, &vec![0; 2 * 1024 * 1024])
        .iter()
        .any(|piece| whole.take(piece, |_| true) == Err(Fault::TOO_LARGE));
    assert!(ends && whole.buffer.len() <= 1024 * 1024);

    // Whether it is of use is decided at its beginning: nobody gets half a message.
    let pieces = sent(SOURCE_AUDIO, &vec![7; 2 * MAX_BODY]);
    assert_eq!(pieces.len(), 3);
    for (answers, is_whole) in [([true, false, true], true), ([false, true, true], false)] {
        let mut whole = Whole::new(300_000);
        let mut length = None;
        for (piece, answer) in pieces.iter().zip(answers) {
            let taken = whole.take(piece, |_| answer).unwrap();
            length = taken.map(|(_, body)| body.len());
        }
        assert_eq!(length, is_whole.then_some(2 * MAX_BODY));
        // The room of a long one is given back with whatever comes next.
        assert_eq!(whole.take(&[JSON], |_| true), Ok(Some((JSON, &[][..]))));
        assert!(whole.buffer.capacity() <= 64 * 1024);
    }
}

#[test]
fn broken_fragments_close_the_connection() {
    let first = &[1, 0b10, 0, 5][..];
    for (before, broken, what) in [
        (None, &[][..], What::Binary),
        (None, &[1], What::Binary),
        (None, &[1, 0b10], What::Binary),
        (None, &[1, 0b10, 1], What::Binary),
        (None, &[1, 0b100, 0], What::Binary),
        (None, &[1, 0b00, 5], What::Sequence),
        (None, &[1, 0b01, 5], What::Sequence),
        (Some(first), first, What::Sequence),
        (Some(first), &[0, b'{'], What::Sequence),
        (Some(first), &[200], What::Sequence),
        (Some(first), &[1, 0b01, 1, 2, 3, 4], What::TooLarge),
    ] {
        let mut whole = Whole::new(4);
        if let Some(before) = before {
            assert_eq!(whole.take(before, |_| true), Ok(None));
        }
        let fault = whole.take(broken, |_| true).unwrap_err();
        assert_eq!(fault.what, what, "{broken:?}");
    }
    let mut whole = Whole::new(4);
    assert!(whole.take(&[0; 6], |_| true).is_err());
}

#[test]
fn sound_and_pictures_have_their_form() {
    let head = Audio::head(-2, Ahead::new(500, 100));
    assert_eq!(head.len(), AUDIO_HEAD);
    assert_eq!(head[0], AUDIO);
    assert_eq!(
        head[1..],
        [255, 255, 255, 255, 255, 255, 255, 254, 0, 0, 1, 144]
    );
    let read = FromServer::read(AUDIO, &head[1..]).unwrap();
    let FromServer::Audio(audio) = read else {
        panic!("{read:?}");
    };
    assert_eq!((audio.timestamp, audio.ahead.measured()), (-2, Some(400)));
    // Late, or too early for the field: nothing was measured.
    for (time, now) in [(5, 5), (5, 6), (i64::MAX, 0), (i64::MAX, i64::MIN)] {
        assert_eq!(Ahead::new(time, now).measured(), None);
    }
    assert!(FromServer::read(AUDIO, &head[2..]).is_err());

    let head = SourceAudio::head(7);
    let read = FromClient::read(head[0], &head[1..]).unwrap();
    let audio = SourceAudio {
        timestamp: 7,
        data: &[],
    };
    assert_eq!(read, FromClient::Audio(audio));
    assert!(FromClient::read(SOURCE_AUDIO, &head[2..]).is_err());

    let part = vec![9; MAX_PART];
    for step in [
        ArtworkStep::Announce {
            timestamp: 1,
            total: 3,
        },
        ArtworkStep::Part(&part),
        ArtworkStep::Part(&[]),
        ArtworkStep::Cancel,
    ] {
        let body = step.write().unwrap();
        assert_eq!(sent(ARTWORK + 3, &body).len(), 1);
        let read = FromServer::read(ARTWORK + 3, &body);
        assert_eq!(read, Ok(FromServer::Artwork { channel: 3, step }));
    }
    let announce = ArtworkStep::Announce {
        timestamp: 1,
        total: 3,
    }
    .write()
    .unwrap();
    let too_long = vec![9; MAX_PART + 1];
    assert_eq!(ArtworkStep::Part(&too_long).write(), Err(Fault::TOO_LARGE));
    for broken in [
        &[][..],
        &[0b11],
        &[0b100],
        &[0b01, 0],
        &announce[..12],
        &[&announce[..], &[0]].concat(),
        &vec![0; MAX_BODY + 1],
    ] {
        assert!(
            FromServer::read(ARTWORK, broken).is_err(),
            "{}",
            broken.len()
        );
    }

    for what in [
        Seen::Loudness(65_535),
        Seen::Beat { is_downbeat: true },
        Seen::FPeak {
            hz: 440,
            amplitude: 1,
        },
        Seen::Spectrum(vec![1, 2, 3]),
        Seen::Spectrum(vec![]),
        Seen::Peak { strength: 255 },
    ] {
        let sighting = Sighting { timestamp: 5, what };
        let message = sighting.write();
        let read = FromServer::read(message[0], &message[1..]);
        assert_eq!(read, Ok(FromServer::Sighting(sighting)));
        assert!(FromServer::read(message[0], &message[1..8]).is_err());
    }
}

#[test]
fn binary_messages_of_roles_that_are_not_active_are_left_out() {
    let of = |roles: &[Role]| -> Vec<u8> {
        let roles = Set::of(roles);
        (0..=255)
            .filter(|kind| FromServer::is_known(*kind, roles))
            .collect()
    };
    assert_eq!(of(&[]), [0]);
    assert_eq!(of(&[Role::Player, Role::Color, Role::Source]), [0, 4]);
    assert_eq!(of(&[Role::Artwork]), [0, 8, 9, 10, 11]);
    assert_eq!(of(&[Role::Visualizer]), [0, 16, 17, 18, 19, 20]);
    let known = |roles: &[Role]| {
        let roles = Set::of(roles);
        (0..=255)
            .filter(|kind| FromClient::is_known(*kind, roles))
            .collect::<Vec<u8>>()
    };
    assert_eq!(known(&[Role::Player]), [0]);
    assert_eq!(known(&[Role::Source]), [0, 12]);
}

/// A simple generator of numbers, so that each run is the same.
struct Dice(u64);

impl Dice {
    fn throw(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }
}

/// Good messages with some bytes changed, taken out or doubled: never a panic, and whatever is
/// still read can be written again.
#[test]
fn damaged_messages_never_panic() {
    let mut dice = Dice(0x5eed);
    let mut read = 0;
    let ours: Vec<_> = of_client()
        .into_iter()
        .map(|(kind, all)| message(kind, all))
        .collect();
    let theirs: Vec<_> = of_server()
        .into_iter()
        .map(|(kind, all)| message(kind, all))
        .collect();
    let interesting = b"\"{}[]:,0919.-enulltf\\ \x00\xff";
    for _ in 0..20_000 {
        let is_client = dice.throw(2) == 0;
        let good = if is_client { &ours } else { &theirs };
        let mut text = good[dice.throw(good.len())].clone();
        for _ in 0..=dice.throw(3) {
            let place = dice.throw(text.len());
            match dice.throw(3) {
                0 => text[place] = interesting[dice.throw(interesting.len())],
                1 => drop(text.remove(place)),
                _ => text.insert(place, text[place]),
            }
            if text.is_empty() {
                break;
            }
        }
        // What is written is read again, and gives the same once more. Words that are not known
        // here are lost on the way, and without them a message can be a wrong one.
        if is_client {
            if let Ok(Some(message)) = Client::read(&text, &all_of_client()) {
                if let Ok(Some(again)) = Client::read(&message.json(), &all_of_client()) {
                    assert_eq!(again.json(), message.json());
                    read += 1;
                }
            }
        } else if let Ok(Some(message)) = Server::read(&text, &all_of_server()) {
            if let Ok(Some(again)) = Server::read(&message.json(), &all_of_server()) {
                assert_eq!(again.json(), message.json());
                read += 1;
            }
        }
        for kind in 0..=21 {
            for end in [text.len(), text.len().min(20)] {
                let _ = FromServer::read(kind, &text[..end]);
                let _ = FromClient::read(kind, &text[..end]);
            }
        }
    }
    assert!(read > 1_000, "{read}");
    // Whatever bytes come as JSON.
    for _ in 0..20_000 {
        let text: Vec<u8> = (0..dice.throw(30))
            .map(|_| interesting[dice.throw(interesting.len())])
            .collect();
        let _ = json::Json::parse(&text);
    }
}
