use super::*;
use std::task::Waker;

const SECOND: Duration = Duration::from_secs(1);

fn now<F: Future>(future: F) -> Poll<F::Output> {
    std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
}

struct Never;
impl Command for Never {
    fn hand_over(self: Box<Self>, _: Call) -> Result<Answer, NotTaken> {
        unreachable!("no test here hands anything over")
    }
}

fn job(id: u32, deadline: Instant, stage: Stage<'static>) -> Job<'static> {
    Job {
        id,
        deadline,
        number: u64::from(id),
        stage,
        _memory: None,
    }
}

fn answer(outcome: Option<Outcome>) -> Stage<'static> {
    Stage::Handed(match outcome {
        Some(outcome) => Box::pin(std::future::ready(outcome)),
        None => Box::pin(std::future::pending()),
    })
}

#[test]
fn an_answer_that_is_there_wins_over_the_deadline() {
    let mut flight = Flight::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    let due = deadline - ANSWER_TIME;
    for (stage, answered) in [(Some(Outcome::Accepted), true), (None, false)] {
        flight.put(Place::Stop, job(1, deadline, answer(stage)));
        assert_eq!(flight.due(), Some(due));
        let early = now(flight.expire(due - Duration::from_nanos(1)));
        assert!(matches!(early, Poll::Ready(None)));
        let Poll::Ready(Some((1, Done::Answered(outcome)))) = now(flight.expire(due)) else {
            panic!("one final outcome")
        };
        assert_eq!(matches!(outcome, Outcome::Accepted), answered);
        assert_eq!(matches!(outcome, Outcome::Unknown), !answered);
        assert!(flight.due().is_none() && flight.is_free(Place::Stop));
    }
}

#[test]
fn a_play_that_is_ready_too_late_is_given_up() {
    let mut flight = Flight::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    let ready: Preparing = Box::pin(std::future::ready(Ok(Box::new(Never) as Box<dyn Command>)));
    flight.put(Place::Command, job(1, deadline, Stage::Preparing(ready)));
    assert_eq!(flight.due(), Some(deadline - HANDOVER_TIME));
    let ended = now(flight.expire(deadline - HANDOVER_TIME));
    assert!(matches!(
        ended,
        Poll::Ready(Some((1, Done::Read(Err("deadline_exceeded")))))
    ));
    assert!(now(flight.done()).is_pending());
}

#[test]
fn only_what_the_player_has_cannot_be_cancelled() {
    let mut flight = Flight::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    flight.put(Place::Command, job(1, deadline, answer(None)));
    flight.put(
        Place::Stop,
        job(2, deadline, Stage::Waiting(Box::new(Never))),
    );
    assert!(!flight.cancel(1) && !flight.cancel(3));
    assert!(flight.cancel(2) && !flight.cancel(2));
    assert!(!flight.is_free(Place::Command));
}

#[test]
fn stops_leave_in_the_order_in_which_they_came() {
    let mut flight = Flight::new(Arc::default());
    let deadline = Instant::now() + 5 * SECOND;
    flight.put(
        Place::Stop,
        job(9, deadline, Stage::Waiting(Box::new(Never))),
    );
    flight.put(
        Place::Other,
        job(4, deadline, Stage::Waiting(Box::new(Never))),
    );
    assert!(flight.place_for_stop().is_none());
    let mut next = || flight.take_stop().map(|(_, job)| job.id);
    assert_eq!([next(), next(), next()], [Some(4), Some(9), None]);
}

#[test]
fn the_budget_covers_one_request_in_each_place_and_counts_abandoned_calls() {
    let flight = Flight::new(Arc::default());
    let used = || flight.budget.0.load(Ordering::Relaxed);
    let list = flight.call(Slot::Browse, 1).unwrap();
    let play = flight.call(Slot::Play, 2).unwrap();
    let places = [Place::Browse, Place::Command, Place::Other];
    let requests = places.map(|place| flight.reserve(place).unwrap());
    assert!(flight.reserve(Place::Other).is_none());
    assert!(used() + TRANSPORT + STOPS <= BUDGET);
    drop(requests);
    // Storage still has both calls, so their memory still counts.
    assert_eq!(used(), LIST + COMMAND);
    drop((list, play));
    assert_eq!(used(), 0);
}

#[test]
fn only_a_known_kind_is_a_command() {
    let kind = |body| match Operation::parse("localplayer.command", body) {
        Some(Operation::Command(kind, _)) => Some(kind),
        _ => None,
    };
    assert_eq!(kind(r#"{"kind":"stop"}"#), Some(Kind::Stop));
    assert_eq!(kind(r#"{"kind":"play","id":"x"}"#), Some(Kind::Play));
    for bad in ["{}", r#"{"kind":"Stop"}"#, r#"{"kind":1}"#] {
        assert_eq!(kind(bad), None, "{bad}");
    }
    assert!(Operation::parse("localplayer.other", "{}").is_none());
}
