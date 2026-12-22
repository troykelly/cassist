//! The loop of a player connection, against a player whose every step the test
//! completes. The client and the server share one thread, so both sides of a race
//! are ready before the server looks.
use super::*;
use crate::{
    lan::{AccessList, PairingReceipt, Permission},
    lan_service::{
        player::flight::{Answer, Call, Command, Kind, NotTaken, Player, Preparing, Reading},
        LocalService,
    },
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::sync::{Arc, TryLockError, Weak};
use tokio::{
    io::DuplexStream,
    sync::{mpsc, oneshot},
    task::unconstrained,
};

const LIMIT: Duration = Duration::from_secs(30);
const WIDE: usize = 256 * 1024;

type Prepared = Result<Box<dyn Command>, Refusal>;
type Read = Result<String, &'static str>;

/// Whether this thread, or any other for long, has the authority locked.
fn assert_unlocked(state: &Weak<State>) {
    let Some(state) = state.upgrade() else { return };
    let limit = std::time::Instant::now() + LIMIT;
    while matches!(state.authority.try_lock(), Err(TryLockError::WouldBlock)) {
        assert!(
            std::time::Instant::now() < limit,
            "dropped under the authority"
        );
        std::thread::yield_now();
    }
}

struct Fake {
    state: Weak<State>,
    events: mpsc::UnboundedSender<Event>,
    refuse: Arc<AtomicBool>,
}

struct FakeCommand {
    kind: Kind,
    state: Weak<State>,
    events: mpsc::UnboundedSender<Event>,
    refuse: Arc<AtomicBool>,
}

impl Drop for FakeCommand {
    fn drop(&mut self) {
        assert_unlocked(&self.state);
    }
}

/// What the player was asked to do. Dropping it ends the call without a result.
enum Event {
    Watch(oneshot::Sender<Read>),
    Browse(oneshot::Sender<Read>, Call),
    Prepare(oneshot::Sender<Prepared>, Call, FakeCommand),
    Handed(Kind, oneshot::Sender<Outcome>, Call, Box<FakeCommand>),
}

impl Event {
    fn read(self, result: Read) {
        let done = match self {
            Event::Watch(done) => done,
            Event::Browse(done, call) => {
                drop(call);
                done
            }
            _ => panic!("not a read"),
        };
        let _ = done.send(result);
    }

    fn prepared(self, refusal: Option<Refusal>) {
        let Event::Prepare(done, call, command) = self else {
            panic!("not a play")
        };
        drop(call);
        let _ = done.send(match refusal {
            Some(refusal) => Err(refusal),
            None => Ok(Box::new(command)),
        });
    }

    fn answer(self, expected: Kind, outcome: Outcome) {
        let Event::Handed(kind, done, call, _command) = self else {
            panic!("not handed over")
        };
        assert_eq!(kind, expected);
        drop(call);
        let _ = done.send(outcome);
    }

    fn is_handed(&self, expected: Kind) -> bool {
        matches!(self, Event::Handed(kind, ..) if *kind == expected)
    }
}

impl Fake {
    fn make(&self, kind: Kind) -> FakeCommand {
        FakeCommand {
            kind,
            state: self.state.clone(),
            events: self.events.clone(),
            refuse: self.refuse.clone(),
        }
    }

    fn tell(&self, event: Event) {
        assert_unlocked(&self.state);
        assert!(self.events.send(event).is_ok());
    }
}

impl Player for Fake {
    fn watch(&self) -> Reading {
        let (done, result) = oneshot::channel();
        self.tell(Event::Watch(done));
        Box::pin(async { result.await.unwrap_or(Err("unavailable")) })
    }

    fn browse(&self, _: Box<str>, call: Call) -> Reading {
        let (done, result) = oneshot::channel();
        self.tell(Event::Browse(done, call));
        Box::pin(async { result.await.unwrap_or(Err("unavailable")) })
    }

    fn prepare(&self, _: Box<str>, call: Call) -> Preparing {
        let (done, result) = oneshot::channel();
        self.tell(Event::Prepare(done, call, self.make(Kind::Play)));
        Box::pin(async {
            let gone = Err(Refusal::Error("unavailable"));
            result.await.unwrap_or(gone)
        })
    }

    fn command(&self, kind: Kind, _: Box<str>) -> Box<dyn Command> {
        Box::new(self.make(kind))
    }
}

impl Command for FakeCommand {
    fn hand_over(self: Box<Self>, call: Call) -> Result<Answer, NotTaken> {
        let state = self.state.upgrade().unwrap();
        assert!(matches!(
            state.authority.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
        if self.refuse.load(Ordering::Relaxed) {
            return Err(NotTaken {
                code: "rate_limited",
                _command: self,
                _call: call,
            });
        }
        let (done, result) = oneshot::channel();
        let events = self.events.clone();
        assert!(events
            .send(Event::Handed(self.kind, done, call, self))
            .is_ok());
        Ok(Box::pin(async { result.await.unwrap_or(Outcome::Unknown) }))
    }
}

struct Rig {
    service: LocalService,
    pair: PairingReceipt,
    player: Fake,
}

type Events = mpsc::UnboundedReceiver<Event>;

impl Rig {
    fn new() -> (Self, Events) {
        Self::with(Permission::Control, AccessList::for_local_player())
    }

    fn with(permission: Permission, acl: AccessList) -> (Self, Events) {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let service =
            LocalService::start(listener, &origin, certificate.cert.into(), key.into()).unwrap();
        let handoff = service.issue_grant(permission, acl).unwrap();
        let envelope: Value = serde_json::from_slice(&handoff.envelope).unwrap();
        let grant = Secret::parse(envelope["grant"].as_str().unwrap()).unwrap();
        let nonce = Secret::parse(&URL_SAFE_NO_PAD.encode([7; 32])).unwrap();
        let pair = service
            .state
            .authority()
            .unwrap()
            .redeem(ClockSample::now().unwrap(), &grant, &nonce)
            .unwrap();
        let (events, received) = mpsc::unbounded_channel();
        let player = Fake {
            state: Arc::downgrade(&service.state),
            events,
            refuse: Arc::default(),
        };
        let rig = Self {
            service,
            pair,
            player,
        };
        (rig, received)
    }

    fn admission(&self, offered: bool) -> Admission<'_> {
        let bearer = Secret::parse(self.pair.access_token.expose()).unwrap();
        Admission::new(&self.service.state, bearer, false, false, false)
            .unwrap()
            .with_local_player(offered)
    }

    /// One connection, from the hello until both sides have ended.
    fn connect(&self, script: impl AsyncFnOnce(&mut Peer)) {
        self.connect_with(WIDE, script);
    }

    fn connect_with(&self, capacity: usize, script: impl AsyncFnOnce(&mut Peer)) {
        block_on(async {
            let (client, server) = tokio::io::duplex(capacity);
            let state = &self.service.state;
            let serve = serve_with(server, state, self.admission(true), Some(&self.player));
            let script = async {
                let mut peer = Peer::new(client).await;
                assert_eq!(peer.json().await["maxInFlight"], 4);
                script(&mut peer).await;
            };
            tokio::join!(unconstrained(serve), script);
        });
    }

    fn live(&self) -> usize {
        self.service.state.app.controllers().live()
    }

    fn revoke(&self) {
        let id = self.pair.controller_id;
        assert!(self.service.revoke_controller(id).unwrap());
    }

    fn expire(&self) {
        let state = &self.service.state;
        let mut authority = state.authority().unwrap();
        let expired = ClockSample {
            unix_seconds: self.pair.expires_at_unix_seconds,
            ..ClockSample::now().unwrap()
        };
        state.maintain_locked(&mut authority, false, Ok(expired));
    }
}

fn block_on(work: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async { time::timeout(LIMIT, work).await.expect("a side hangs") });
}

struct Peer(WebSocketStream<DuplexStream>);

impl Peer {
    async fn new(stream: DuplexStream) -> Self {
        Self(WebSocketStream::from_raw_socket(stream, Role::Client, None).await)
    }

    async fn send(&mut self, text: String) {
        self.0.send(Message::Text(text.into())).await.unwrap();
    }

    async fn request(&mut self, id: u32, op: &str, body: &str) {
        self.timed(id, op, body, 5000).await;
    }

    async fn timed(&mut self, id: u32, op: &str, body: &str, limit: u16) {
        self.send(format!(
            r#"{{"type":"request","id":{id},"op":"{op}","timeoutMs":{limit},"body":{body}}}"#
        ))
        .await;
    }

    async fn command(&mut self, id: u32, kind: &str) {
        let body = format!(r#"{{"kind":"{kind}"}}"#);
        self.request(id, "localplayer.command", &body).await;
    }

    async fn browse(&mut self, id: u32) {
        self.request(id, "localplayer.browse", "{}").await;
    }

    async fn watch(&mut self, id: u32) {
        self.request(id, "localplayer.watch", "{}").await;
    }

    async fn cancel(&mut self, id: u32) {
        self.send(format!(r#"{{"type":"cancel","id":{id}}}"#)).await;
    }

    async fn text(&mut self) -> String {
        let message = self.0.next().await.expect("open").expect("message");
        message.into_text().unwrap().to_string()
    }

    async fn json(&mut self) -> Value {
        serde_json::from_str(&self.text().await).unwrap()
    }

    async fn code(&mut self, id: u32, code: &str) {
        assert_eq!(self.text().await, error_text(id, code));
    }

    async fn outcome(&mut self, id: u32, outcome: &str) {
        let expected = json!({"type":"result","id":id,"body":{"outcome":outcome}});
        assert_eq!(self.json().await, expected);
    }

    /// The server has handled everything before this, and sent nothing for it.
    async fn quiet(&mut self, id: u32) {
        self.request(id, "engine.capabilities", "{}").await;
        let reply = self.json().await;
        assert_eq!(
            (&reply["type"], &reply["id"]),
            (&json!("result"), &json!(id))
        );
    }

    /// The server has gone, and sent nothing before.
    async fn gone(&mut self) {
        match self.0.next().await {
            None | Some(Err(_)) => {}
            Some(Ok(message)) => panic!("unexpected {message:?}"),
        }
    }
}

fn error_text(id: u32, code: &str) -> String {
    let retry = if matches!(code, "rate_limited" | "unavailable") {
        r#","retryAfterMs":1000"#
    } else {
        ""
    };
    format!(r#"{{"type":"error","id":{id},"code":"{code}"{retry}}}"#)
}

fn body(text: &str) -> Read {
    let mut body = String::with_capacity(text.len() + flight::ENVELOPE);
    body.push_str(text);
    Ok(body)
}

/// Browse 1, pause 2, watch 3 and stop 4.
async fn fill(peer: &mut Peer, events: &mut Events) -> [Event; 4] {
    peer.browse(1).await;
    peer.command(2, "pause").await;
    peer.watch(3).await;
    peer.command(4, "stop").await;
    let mut next = async || events.recv().await.unwrap();
    let all = [next().await, next().await, next().await, next().await];
    assert!(matches!(all[0], Event::Browse(..)));
    assert!(all[1].is_handed(Kind::Pause));
    assert!(matches!(all[2], Event::Watch(_)));
    assert!(all[3].is_handed(Kind::Stop));
    all
}

#[test]
fn four_requests_finish_in_any_order_and_a_fifth_is_refused() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        let [browse, pause, watch, stop] = fill(peer, &mut events).await;
        peer.browse(5).await;
        peer.code(5, "rate_limited").await;
        peer.command(6, "resume").await;
        peer.code(6, "rate_limited").await;
        peer.request(7, "engine.capabilities", "{}").await;
        peer.code(7, "rate_limited").await;
        peer.command(8, "stop").await;
        peer.code(8, "rate_limited").await;

        stop.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(4, "accepted").await;
        watch.read(body(r#"{"b":1,"a":[]}"#));
        assert_eq!(
            peer.text().await,
            r#"{"type":"result","id":3,"body":{"b":1,"a":[]}}"#
        );
        pause.answer(Kind::Pause, Outcome::Rejected("not_active"));
        assert_eq!(
            peer.json().await["body"],
            json!({"outcome":"rejected","reason":"not_active"})
        );
        browse.read(Err("cursor_expired"));
        peer.code(1, "cursor_expired").await;
        // Every place is free again.
        drop(fill_again(peer, &mut events).await);
    });
    assert!(events.try_recv().is_err());
    assert_eq!(rig.live(), 0);
}

async fn fill_again(peer: &mut Peer, events: &mut Events) -> Vec<Event> {
    peer.browse(11).await;
    peer.command(12, "pause").await;
    peer.watch(13).await;
    peer.command(14, "stop").await;
    let mut all = Vec::new();
    while all.len() < 4 {
        all.push(events.recv().await.unwrap());
    }
    all
}

#[test]
fn a_stop_drops_a_play_that_waits_for_storage() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.command(1, "play").await;
        let play = events.recv().await.unwrap();
        peer.command(2, "stop").await;
        peer.code(1, "cancelled").await;
        let stop = events.recv().await.unwrap();
        // Storage still has the first call, and the player has the stop.
        peer.command(3, "play").await;
        peer.code(3, "rate_limited").await;
        stop.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(2, "accepted").await;
        peer.command(4, "play").await;
        peer.code(4, "rate_limited").await;
        play.prepared(None);
        peer.quiet(5).await;
        assert!(events.try_recv().is_err(), "the play never starts");

        peer.command(6, "play").await;
        events.recv().await.unwrap().prepared(None);
        let play = events.recv().await.unwrap();
        play.answer(Kind::Play, Outcome::Accepted);
        peer.outcome(6, "accepted").await;
    });
    assert_eq!(rig.live(), 0);
}

#[test]
fn a_stop_that_fails_has_still_dropped_the_play() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.command(1, "play").await;
        let _play = events.recv().await.unwrap();
        let stop = r#"{"kind":"stop"}"#;
        peer.timed(2, "localplayer.command", stop, 499).await;
        peer.code(1, "cancelled").await;
        peer.code(2, "deadline_exceeded").await;
        assert!(events.try_recv().is_err());
    });
}

#[test]
fn a_second_stop_waits_for_the_answer_to_the_first() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.command(1, "stop").await;
        let first = events.recv().await.unwrap();
        peer.command(2, "stop").await;
        peer.command(3, "pause").await;
        peer.code(3, "rate_limited").await;
        assert!(events.try_recv().is_err());
        first.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(1, "accepted").await;
        let second = events.recv().await.unwrap();

        // One that waits can be cancelled. The one before is not affected.
        peer.command(4, "stop").await;
        peer.cancel(4).await;
        peer.code(4, "cancelled").await;
        second.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(2, "accepted").await;
        peer.quiet(5).await;
        assert!(events.try_recv().is_err());
    });
}

#[test]
fn a_stop_that_waits_too_long_never_reaches_the_player() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.command(1, "stop").await;
        let first = events.recv().await.unwrap();
        let stop = r#"{"kind":"stop"}"#;
        peer.timed(2, "localplayer.command", stop, 700).await;
        peer.code(2, "deadline_exceeded").await;
        first.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(1, "accepted").await;
        peer.quiet(3).await;
        assert!(events.try_recv().is_err());
    });
}

#[test]
fn open_calls_of_an_earlier_connection_still_count() {
    let (rig, mut events) = Rig::new();
    let mut open = Vec::new();
    rig.connect(async |peer| {
        peer.browse(1).await;
        open.push(events.recv().await.unwrap());
        peer.command(2, "play").await;
        open.push(events.recv().await.unwrap());
        // Drops the play, and leaves the player with a stop.
        peer.command(3, "stop").await;
        open.push(events.recv().await.unwrap());
    });
    assert_eq!(rig.live(), 1);
    let [browse, play, stop]: [Event; 3] = open.try_into().ok().unwrap();
    rig.connect(async |peer| {
        peer.browse(1).await;
        peer.code(1, "rate_limited").await;
        peer.command(2, "pause").await;
        peer.code(2, "rate_limited").await;
        peer.command(3, "stop").await;
        peer.quiet(4).await;
        assert!(events.try_recv().is_err(), "the earlier stop is open");
        stop.answer(Kind::Stop, Outcome::Accepted);
        let second = events.recv().await.unwrap();
        second.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(3, "accepted").await;
        peer.command(5, "play").await;
        peer.code(5, "rate_limited").await;
        play.prepared(None);
        browse.read(body("{}"));
        peer.quiet(6).await;
        assert!(events.try_recv().is_err(), "nothing late is used");
        peer.command(7, "play").await;
        assert!(matches!(events.recv().await, Some(Event::Prepare(..))));
        peer.code(7, "unavailable").await;
    });
    assert_eq!(rig.live(), 0);
}

#[test]
fn a_play_of_an_earlier_connection_never_starts_after_a_stop() {
    let (rig, mut events) = Rig::new();
    let mut open = None;
    rig.connect(async |peer| {
        peer.command(1, "play").await;
        open = events.recv().await;
    });
    rig.connect(async |peer| {
        peer.command(1, "stop").await;
        let stop = events.recv().await.unwrap();
        open.take().unwrap().prepared(None);
        stop.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(1, "accepted").await;
        peer.quiet(2).await;
        assert!(events.try_recv().is_err());
    });
}

#[test]
fn a_cancel_and_a_completion_give_one_reply() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        // Both are ready at once, before the player has it: the cancel wins.
        peer.command(1, "play").await;
        let play = events.recv().await.unwrap();
        peer.cancel(1).await;
        play.prepared(None);
        peer.code(1, "cancelled").await;
        peer.quiet(2).await;
        assert!(events.try_recv().is_err());

        // The player has it: the cancel changes nothing.
        peer.command(3, "pause").await;
        let pause = events.recv().await.unwrap();
        peer.cancel(3).await;
        peer.quiet(4).await;
        pause.answer(Kind::Pause, Outcome::Accepted);
        peer.outcome(3, "accepted").await;
        peer.command(5, "resume").await;
        let resume = events.recv().await.unwrap();
        peer.cancel(5).await;
        resume.answer(Kind::Resume, Outcome::Accepted);
        peer.outcome(5, "accepted").await;
        peer.cancel(5).await;
        peer.quiet(6).await;

        peer.browse(7).await;
        let browse = events.recv().await.unwrap();
        peer.cancel(7).await;
        browse.read(body("{}"));
        peer.code(7, "cancelled").await;
        peer.quiet(8).await;
    });
}

#[test]
fn an_unanswered_command_becomes_unknown_and_still_counts() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        let pause = r#"{"kind":"pause"}"#;
        peer.timed(1, "localplayer.command", pause, 499).await;
        peer.code(1, "deadline_exceeded").await;
        assert!(events.try_recv().is_err());
        peer.timed(2, "localplayer.command", pause, 2000).await;
        let open = events.recv().await.unwrap();
        peer.outcome(2, "unknown").await;
        peer.command(3, "resume").await;
        peer.code(3, "rate_limited").await;
        // One stop may follow it.
        peer.command(4, "stop").await;
        let stop = events.recv().await.unwrap();
        stop.answer(Kind::Stop, Outcome::Accepted);
        peer.outcome(4, "accepted").await;
        open.answer(Kind::Pause, Outcome::Accepted);
        peer.quiet(5).await;
        peer.command(6, "resume").await;
        assert!(events.recv().await.unwrap().is_handed(Kind::Resume));
        peer.outcome(6, "unknown").await;
    });
}

#[test]
fn a_revocation_or_expiry_ends_four_requests_without_a_reply() {
    for end in [Rig::revoke, Rig::expire] {
        let (rig, mut events) = Rig::new();
        let mut open = None;
        rig.connect(async |peer| {
            open = Some(fill(peer, &mut events).await);
            end(&rig);
            peer.gone().await;
        });
        // The player still has two commands. Nothing else keeps the state.
        assert_eq!(rig.live(), 1);
        let [browse, pause, watch, stop] = open.unwrap();
        browse.read(body("{}"));
        watch.read(body("{}"));
        pause.answer(Kind::Pause, Outcome::Accepted);
        assert_eq!(rig.live(), 1);
        stop.answer(Kind::Stop, Outcome::Accepted);
        assert_eq!(rig.live(), 0);
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn nothing_is_handed_over_after_a_revocation() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.command(1, "play").await;
        let play = events.recv().await.unwrap();
        play.prepared(None);
        rig.revoke();
        peer.gone().await;
    });
    assert!(events.try_recv().is_err());
    assert_eq!(rig.live(), 0);
}

#[test]
fn a_peer_that_closes_leaves_only_what_the_player_has() {
    let (rig, mut events) = Rig::new();
    let mut open = None;
    rig.connect(async |peer| {
        open = Some(fill(peer, &mut events).await);
        peer.0.close(None).await.unwrap();
        while let Some(message) = peer.0.next().await {
            assert!(matches!(message, Ok(Message::Close(_)) | Err(_)));
        }
    });
    assert_eq!(rig.live(), 1);
    drop(open);
    assert_eq!(rig.live(), 0);
}

#[test]
fn a_peer_that_does_not_read_loses_its_connection_but_not_its_stop() {
    let (rig, mut events) = Rig::new();
    let mut handed = None;
    // Room for four refusals of 67 bytes, but not for one more reply.
    rig.connect_with(300, async |peer| {
        peer.command(1, "play").await;
        let _play = events.recv().await.unwrap();
        for id in 2..6 {
            peer.command(id, "play").await;
        }
        peer.command(6, "stop").await;
        handed = events.recv().await;
        for id in 2..6 {
            peer.code(id, "rate_limited").await;
        }
        peer.gone().await;
    });
    assert!(handed.unwrap().is_handed(Kind::Stop));
}

#[test]
fn an_exhausted_budget_still_leaves_room_for_two_stops() {
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let stream = Timed {
            inner: server,
            started: None,
            frame_timer: None,
            byte_budget: MAX_INPUT * 2,
            control_started: false,
            state,
            admission: &admission,
            write_deadline: None,
            watch_fence: None,
            command_fence: None,
            library_fence: None,
            local_wave_fence: false,
        };
        let ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
        let orders = state.app.controllers().get(admission.controller);
        let flight = Flight::new(orders);
        let mut all: Vec<_> = std::iter::from_fn(|| flight.reserve(Place::Other)).collect();
        all.extend(std::iter::from_fn(|| flight.reserve(Place::Command)));
        let serve = serve_player(ws, state, &admission, &rig.player, flight);
        let script = async {
            let mut peer = Peer::new(client).await;
            peer.browse(1).await;
            peer.code(1, "rate_limited").await;
            peer.watch(2).await;
            peer.code(2, "rate_limited").await;
            peer.command(3, "play").await;
            peer.code(3, "rate_limited").await;
            peer.command(4, "stop").await;
            let first = events.recv().await.unwrap();
            peer.command(5, "stop").await;
            first.answer(Kind::Stop, Outcome::Accepted);
            peer.outcome(4, "accepted").await;
            let second = events.recv().await.unwrap();
            second.answer(Kind::Stop, Outcome::Accepted);
            peer.outcome(5, "accepted").await;
            drop(all);
            peer.quiet(6).await;
        };
        tokio::join!(unconstrained(serve), script);
    });
}

#[test]
fn a_refusal_reaches_the_client_and_is_dropped_without_a_lock() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        rig.player.refuse.store(true, Ordering::Relaxed);
        peer.command(1, "pause").await;
        peer.code(1, "rate_limited").await;
        rig.player.refuse.store(false, Ordering::Relaxed);
        peer.command(2, "play").await;
        let refusal = Refusal::Rejected("library_busy");
        events.recv().await.unwrap().prepared(Some(refusal));
        assert_eq!(
            peer.json().await["body"],
            json!({"outcome":"rejected","reason":"library_busy"})
        );
        peer.command(3, "pause").await;
        assert!(events.recv().await.unwrap().is_handed(Kind::Pause));
        // The player ended without an answer.
        peer.outcome(3, "unknown").await;
    });
}

#[test]
fn the_body_comes_before_the_permission() {
    let (rig, mut events) = Rig::with(Permission::Read, AccessList::for_local_player());
    rig.connect(async |peer| {
        peer.command(1, "unheard").await;
        peer.code(1, "invalid_request").await;
        for (id, kind) in [(2, "play"), (3, "stop")] {
            peer.command(id, kind).await;
            peer.code(id, "forbidden").await;
        }
        assert!(events.try_recv().is_err());
        peer.watch(4).await;
        events.recv().await.unwrap().read(body("{}"));
        assert_eq!(peer.json().await["id"], 4);
    });
}

/// Every connection that lacks the offer, the right or a player.
#[test]
fn other_connections_keep_one_request_and_the_same_bytes() {
    let engine = || AccessList::new(&["target"], &[], &[], &[]).unwrap();
    for (acl, offered, with_player) in [
        (engine(), true, true),
        (engine(), false, false),
        (AccessList::for_local_player(), false, true),
        (AccessList::for_local_player(), true, false),
    ] {
        let (rig, mut events) = Rig::with(Permission::Control, acl);
        block_on(async {
            let (client, server) = tokio::io::duplex(WIDE);
            let state = &rig.service.state;
            let admission = rig.admission(offered);
            let connection = URL_SAFE_NO_PAD.encode(admission.connection_id);
            let player = with_player.then_some(&rig.player as &dyn Player);
            let serve = serve_with(server, state, admission, player);
            let script = async {
                let mut peer = Peer::new(client).await;
                let instance = &state.instance;
                assert_eq!(
                    peer.text().await,
                    format!(
                        r#"{{"type":"hello","version":1,"engineInstance":"{instance}","connectionId":"{connection}","binding":"direct_tls","maxInFlight":1}}"#
                    )
                );
                // All of these are there before the server reads the first.
                for id in 1..=4 {
                    peer.request(id, "engine.capabilities", "{}").await;
                }
                for id in 2..=4 {
                    peer.code(id, "rate_limited").await;
                }
                let bearer = &rig.pair.access_token;
                let body = serde_json::to_value(http::capabilities(state, bearer).unwrap());
                assert_eq!(
                    peer.text().await,
                    format!(r#"{{"type":"result","id":1,"body":{}}}"#, body.unwrap())
                );
                peer.request(5, "engine.capabilities", "{}").await;
                peer.cancel(5).await;
                peer.code(5, "cancelled").await;
                for (id, op) in [(6, "watch"), (7, "browse"), (8, "command")] {
                    let op = format!("localplayer.{op}");
                    peer.request(id, &op, r#"{"kind":"stop"}"#).await;
                    peer.code(id, "capability_unsupported").await;
                }
            };
            tokio::join!(unconstrained(serve), script);
        });
        assert!(events.try_recv().is_err());
        assert_eq!(rig.live(), 0);
    }
}
