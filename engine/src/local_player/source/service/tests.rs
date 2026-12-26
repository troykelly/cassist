// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::local_player::{protocol::current_user, Scratch};
use std::{
    io::{BufRead, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    thread,
};

const TICK: Duration = Duration::from_millis(20);

fn text(answer: &Answer, protocol: u64) -> Option<String> {
    line(answer, protocol).map(|line| String::from_utf8(line).unwrap())
}

/// Each kind, with the bytes that the players without a number were made for.
fn first_version() -> Vec<(Answer, &'static str)> {
    let rows: Rows = serde_json::from_str(
        r#"{"rows":[{"name":"b-1","title":"Books","directory":true}],"truncated":false}"#,
    )
    .unwrap();
    let copy = |file, start| {
        let name = "a".to_owned();
        Answer::Copy(Copy { name, file, start })
    };
    vec![
        (Answer::Text("one".into()), r#"{"text":"one"}"#),
        (Answer::Problem("two".into()), r#"{"problem":"two"}"#),
        (
            Answer::Rows(rows),
            r#"{"rows":{"rows":[{"name":"b-1","title":"Books","directory":true}],"truncated":false}}"#,
        ),
        (
            copy(None, Some((2, 30))),
            r#"{"copy":{"name":"a","file":null,"start":[2,30]}}"#,
        ),
        (
            copy(Some(1), None),
            r#"{"copy":{"name":"a","file":1,"start":null}}"#,
        ),
        (Answer::Missing {}, r#"{"missing":{}}"#),
        (Answer::Percent(7), r#"{"percent":7}"#),
        (
            Answer::Refused("not_found".into()),
            r#"{"refused":"not_found"}"#,
        ),
    ]
}

#[test]
fn an_old_player_gets_the_bytes_that_it_knows() {
    for (answer, bytes) in first_version() {
        for protocol in 1..=PROTOCOL {
            assert_eq!(text(&answer, protocol).unwrap(), format!("{bytes}\n"));
        }
    }
    assert_eq!(text(&Answer::Waiting {}, 1), None);
    assert_eq!(text(&Answer::Waiting {}, 2).unwrap(), "{\"waiting\":{}}\n");
}

#[test]
fn a_request_says_what_its_player_can_read() {
    let read = |text: &str| read_request(text.as_bytes());
    // As the players without a number ask.
    let old = r#"{"command":"follow","path":"/a"}"#;
    assert!(matches!(read(old), Some((1, Some(Request::Follow { path }))) if path == "/a"));
    let new = Asked::line(&Request::Check {}).unwrap();
    assert_eq!(new, b"{\"protocol\":2,\"command\":\"check\"}\n");
    assert!(matches!(
        read_request(new.strip_suffix(b"\n").unwrap()),
        Some((PROTOCOL, Some(Request::Check {})))
    ));
    // Of a later one, not even the command is read.
    let later = r#"{"protocol":3,"command":"dance"}"#;
    assert!(matches!(read(later), Some((3, None))));
    for wrong in [
        r#"{"protocol":0,"command":"check"}"#,
        r#"{"protocol":-1,"command":"check"}"#,
        r#"{"protocol":"2","command":"check"}"#,
        r#"{"protocol":null,"command":"check"}"#,
        r#"{"protocol":2,"command":"dance"}"#,
        r#"{"command":"check","more":1}"#,
        r#"{"protocol":2}"#,
        "[]",
        "",
    ] {
        assert!(read(wrong).is_none(), "{wrong}");
    }
}

#[test]
fn a_field_of_a_later_service_is_left_out() {
    let more = r#""later":{"a":[1]}"#;
    let row = r#""name":"b-1","title":"Books","directory":true"#;
    let rows = format!(r#"{{"rows":{{"rows":[{{{row},{more}}}],"truncated":false,{more}}}}}"#);
    let copy = format!(r#"{{"copy":{{"name":"a","file":null,"start":[2,30],{more}}}}}"#);
    let missing = format!(r#"{{"missing":{{{more}}}}}"#);
    for (text, like) in [(rows, 2), (copy, 3), (missing, 5)] {
        let known = first_version().swap_remove(like).0;
        assert!(understand(text.as_bytes()) == Ok(known), "{text}");
    }
}

#[test]
fn an_answer_for_a_later_player_is_no_broken_one() {
    for text in [
        r#"{"later":{}}"#,
        r#""later""#,
        r#"{"refused":"later"}"#,
        r#"{"refused":"source_other_version"}"#,
        r#"{"percent":{"of":7}}"#,
        r#"{"percent":7,"later":1}"#,
    ] {
        assert!(understand(text.as_bytes()) == Err(NEWER), "{text}");
    }
    for text in ["", "something else", r#"{"rows":{"rows":["#] {
        assert!(understand(text.as_bytes()) == Err(ENDED), "{text}");
    }
    assert_eq!(refused(Err(NEWER)), OTHER_VERSION);
    assert_eq!(refused(Err(ENDED)), shelf::FAILED);
}

#[test]
fn whoever_follows_a_copy_hears_something_all_the_time() {
    // Nothing is known for 12 s, then a copy that stands still, and then goes on.
    let percent = |second| match second {
        0..12 => None,
        12..30 => Some(3),
        _ => Some(4),
    };
    let told = |protocol| -> Vec<_> {
        let start = Instant::now();
        let mut told = Told::new(start);
        let mut said = Vec::new();
        for second in 1..40 {
            let now = start + Duration::from_secs(second);
            if let Some(answer) = told.next(percent(second), protocol, now) {
                said.push((second, text(&answer, 2).unwrap()));
            }
        }
        said
    };
    let (waiting, three, four) = (
        "{\"waiting\":{}}\n",
        "{\"percent\":3}\n",
        "{\"percent\":4}\n",
    );
    let own = |said: &[(u64, &str)]| -> Vec<_> {
        let said = said.iter();
        said.map(|(second, text)| (*second, (*text).to_owned()))
            .collect()
    };
    assert_eq!(told(1), own(&[(12, three), (30, four)]));
    let all = [
        (5, waiting),
        (10, waiting),
        (12, three),
        (17, three),
        (22, three),
        (27, three),
        (32, four),
        (37, four),
    ];
    assert_eq!(told(2), own(&all));
}

/// Follows a copy at a service that is played by `serve`, after it has read the request.
fn followed(
    silence: Duration,
    serve: impl FnOnce(UnixStream) + Send + 'static,
) -> (Option<Result<Copy, &'static str>>, Vec<Option<u8>>) {
    let scratch = Scratch::new();
    let socket = scratch.0.join("source.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let service = thread::spawn(move || {
        let stream = listener.accept().unwrap().0;
        // If the player never leaves, the test fails and does not hang.
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut request = String::new();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        reader.read_line(&mut request).unwrap();
        assert_eq!(
            request,
            "{\"protocol\":2,\"command\":\"follow\",\"path\":\"/a\"}\n"
        );
        serve(stream);
    });
    let user = current_user().unwrap();
    let (_open, ended) = oneshot::channel();
    let told = std::cell::RefCell::new(Vec::new());
    let tell = |percent| told.borrow_mut().push(percent);
    let result = follow_at(Meeting { socket, user }, "/a", ended, tell, TICK, silence);
    service.join().unwrap();
    (result, told.into_inner())
}

#[test]
fn a_service_that_hangs_is_given_up() {
    let (result, _) = followed(Duration::from_millis(200), |mut stream| {
        stream.write_all(b"{\"percent\":7}\n").unwrap();
        // The connection stays open here, until the player closes it, which ends a copy.
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    assert!(matches!(result, Some(Err(UNREACHABLE))));
}

#[test]
fn a_slow_copy_is_not_given_up() {
    // Three times as long as the silence that is allowed.
    let (result, told) = followed(Duration::from_secs(2), |mut stream| {
        for part in 0..60 {
            let sign: &[u8] = match part < 30 {
                true => b"{\"waiting\":{}}\n",
                false => b"{\"percent\":0}\n",
            };
            stream.write_all(sign).unwrap();
            thread::sleep(Duration::from_millis(100));
        }
        let copy = b"{\"copy\":{\"name\":\"a\",\"file\":null,\"start\":null}}\n";
        stream.write_all(copy).unwrap();
    });
    assert!(matches!(result, Some(Ok(Copy { name, .. })) if name == "a"));
    // While it only waits, there is no percentage.
    assert!(told[0].is_none() && told.contains(&Some(0)));
}

#[test]
fn an_answer_for_a_later_player_ends_the_waiting_at_once() {
    for later in [&b"{\"later\":{}}\n"[..], b"{\"refused\":\"later\"}\n"] {
        // It would wait for an hour.
        let (result, _) = followed(Duration::from_secs(3_600), move |mut stream| {
            stream.write_all(b"{\"percent\":7}\n").unwrap();
            stream.write_all(later).unwrap();
            let _ = stream.read(&mut [0]);
        });
        assert!(matches!(result, Some(Err(OTHER_VERSION))));
    }
}
