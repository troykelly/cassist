use super::*;
use std::task::Waker;

const SECOND: Duration = Duration::from_secs(1);

fn now<F: Future>(future: F) -> Poll<F::Output> {
    std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
}

type Flights = Flight<'static, ()>;

struct Never;
impl Prepared for Never {
    fn play(self: Box<Self>, _: Call) -> (Handover, Option<Call>) {
        unreachable!("no test here hands anything over")
    }
}

fn job(id: u32, deadline: Instant, stage: Stage<'static, ()>) -> Job<'static, ()> {
    Job {
        id,
        deadline,
        number: u64::from(id),
        stage,
        _memory: None,
    }
}

fn answer(outcome: Option<Outcome>) -> Stage<'static, ()> {
    Stage::Handed(match outcome {
        Some(outcome) => Box::pin(std::future::ready(outcome)),
        None => Box::pin(std::future::pending()),
    })
}

#[test]
fn an_answer_that_is_there_wins_over_the_deadline() {
    let mut flight = Flights::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    let due = deadline - Duration::from_millis(250);
    for (stage, answered) in [(Some(Outcome::Accepted), true), (None, false)] {
        flight.put(Place::Stop, job(1, deadline, answer(stage)));
        assert_eq!(flight.due(), Some(due));
        let early = now(flight.expire(due - Duration::from_nanos(1)));
        assert!(matches!(early, Poll::Ready(None)));
        let Poll::Ready(Some((1, Some(outcome)))) = now(flight.expire(due)) else {
            panic!("one final outcome")
        };
        assert_eq!(matches!(outcome, Outcome::Accepted), answered);
        assert_eq!(matches!(outcome, Outcome::Unknown), !answered);
        assert!(flight.due().is_none() && flight.is_free(Place::Stop));
    }
}

#[test]
fn a_play_that_is_ready_too_late_is_given_up() {
    let mut flight = Flights::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    let ready: Preparing = Box::pin(std::future::ready(Ok(Box::new(Never) as Box<dyn Prepared>)));
    flight.put(Place::Command, job(1, deadline, Stage::Preparing(ready)));
    assert_eq!(flight.due(), Some(deadline - Duration::from_millis(500)));
    let ended = now(flight.expire(deadline - HANDOVER_TIME));
    assert!(matches!(ended, Poll::Ready(Some((1, None)))));
    assert!(now(flight.done()).is_pending());
}

#[test]
fn only_what_the_player_has_cannot_be_cancelled() {
    let mut flight = Flights::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    flight.put(Place::Command, job(1, deadline, answer(None)));
    flight.put(Place::Stop, job(2, deadline, Stage::Waiting));
    assert!(!flight.cancel(1) && !flight.cancel(3));
    assert!(flight.cancel(2) && !flight.cancel(2));
    assert!(!flight.is_free(Place::Command));
}

#[test]
fn stops_leave_in_the_order_in_which_they_came() {
    let mut flight = Flights::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    flight.put(Place::Stop, job(9, deadline, Stage::Waiting));
    flight.put(Place::Other, job(4, deadline, Stage::Waiting));
    assert!(flight.place_for_stop().is_none());
    let mut next = || flight.take_stop().map(|(_, job)| job.id);
    assert_eq!([next(), next(), next()], [Some(4), Some(9), None]);
}

#[test]
fn the_budget_covers_one_request_in_each_place_and_counts_abandoned_calls() {
    let flight = Flights::new(Arc::default());
    let used = || flight.budget.0.load(Ordering::Relaxed);
    let (list_call, list) = flight.call_storage(Slot::Browse, 1).unwrap();
    let (play_call, play) = flight.call_storage(Slot::Play, 2).unwrap();
    let command = flight.reserve_command().unwrap();
    let other = flight.admit_base(true).unwrap();
    assert!(flight.admit_base(true).is_none());
    assert!(used() + TRANSPORT + REPLY + STOPS + WATCH <= 512 * 1024);
    // The requests end, but storage still has both calls.
    drop((list, play, command, other));
    assert_eq!(used(), LIST + COMMAND);
    drop((list_call, play_call));
    assert_eq!(used(), 0);
    // Other controllers have no list, and get room for a full page.
    assert!(flight.admit_base(false).is_some());
}

#[test]
fn bodies_are_closed() {
    const ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    let id = Identifier::parse(ID).unwrap();
    let parse = |op: &str, body: &str| {
        let body = body.replace("ID", ID);
        Operation::parse(&format!("localplayer.{op}"), &body)
    };
    for (op, body, expected) in [
        ("watch", "{}", Operation::Watch),
        ("browse", "{}", Operation::Browse(None)),
        ("browse", r#"{"id":"ID"}"#, Operation::Browse(Some(id))),
        (
            "browse",
            r#"{"id":"ID","cursor":"ID"}"#,
            Operation::Page(id, id),
        ),
        (
            "command",
            r#"{"kind":"play","id":"ID"}"#,
            Operation::Play(id),
        ),
        (
            "command",
            r#"{"kind":"stop"}"#,
            Operation::Control(Control::Stop),
        ),
        (
            "command",
            r#"{"kind":"seek","positionMs":604800000,"trackInstance":1}"#,
            Operation::Control(Control::Seek {
                position_ms: 604_800_000,
                instance: 1,
            }),
        ),
        (
            "command",
            r#"{"kind":"volume","percent":0}"#,
            Operation::Control(Control::Volume(0)),
        ),
        (
            "command",
            r#"{"kind":"volume","percent":100}"#,
            Operation::Control(Control::Volume(100)),
        ),
        (
            "command",
            r#"{"kind":"repeat","mode":"one"}"#,
            Operation::Control(Control::Repeat(Repeat::One)),
        ),
        (
            "command",
            r#"{"kind":"shuffle","on":false}"#,
            Operation::Control(Control::Shuffle(false)),
        ),
    ] {
        assert_eq!(parse(op, body), Some(expected), "{body}");
    }
    for (op, body) in [
        ("watch", r#"{"player":"main"}"#),
        ("browse", r#"{"cursor":"ID"}"#),
        ("browse", r#"{"id":null}"#),
        ("browse", r#"{"id":"ID","cursor":null}"#),
        ("browse", r#"{"id":"short"}"#),
        ("command", "{}"),
        ("command", r#"{"kind":"Stop"}"#),
        ("command", r#"{"kind":"play"}"#),
        ("command", r#"{"kind":"play","id":"ID","positionMs":0}"#),
        ("command", r#"{"kind":"pause","trackInstance":7}"#),
        ("command", r#"{"kind":"seek","positionMs":1}"#),
        (
            "command",
            r#"{"kind":"seek","positionMs":604800001,"trackInstance":1}"#,
        ),
        (
            "command",
            r#"{"kind":"seek","positionMs":-1,"trackInstance":1}"#,
        ),
        (
            "command",
            r#"{"kind":"seek","positionMs":1,"trackInstance":0}"#,
        ),
        (
            "command",
            r#"{"kind":"seek","positionMs":1,"trackInstance":9007199254740992}"#,
        ),
        ("command", r#"{"kind":"repeat"}"#),
        ("command", r#"{"kind":"repeat","mode":"on"}"#),
        ("command", r#"{"kind":"repeat","mode":"One"}"#),
        ("command", r#"{"kind":"shuffle","on":1}"#),
        ("command", r#"{"kind":"shuffle","on":true,"mode":"all"}"#),
        ("command", r#"{"kind":"volume"}"#),
        ("command", r#"{"kind":"volume","percent":101}"#),
        ("command", r#"{"kind":"volume","percent":-1}"#),
        ("command", r#"{"kind":"volume","percent":40.5}"#),
        ("command", r#"{"kind":"volume","percent":"40"}"#),
        ("other", "{}"),
    ] {
        assert_eq!(parse(op, body), None, "{body}");
    }
}
