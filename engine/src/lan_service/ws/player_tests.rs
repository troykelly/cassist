//! The loop of a player connection, against a player whose every step the test
//! completes. The client and the server share one thread, so both sides of a race
//! are ready before the server looks.
use super::*;
use crate::{
    lan::{AccessList, PairingReceipt, Permission},
    lan_service::{
        player::{
            flight::{Browsing, Call, Handover, Listing, NotTaken, Player, Prepared, Preparing},
            watch::{self, Modes},
        },
        LocalService, SessionCatalog,
    },
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::sync::{atomic::AtomicUsize, Arc, TryLockError, Weak};
use tokio::{
    io::DuplexStream,
    sync::{mpsc, oneshot},
    task::unconstrained,
};

const LIMIT: Duration = Duration::from_secs(30);
const WIDE: usize = 256 * 1024;

type Listed = Result<Box<dyn Listing>, &'static str>;
type Ready = Result<Box<dyn Prepared>, Refusal>;
const PAUSE: Option<Control> = Some(Control::Pause);
const STOP: Option<Control> = Some(Control::Stop);
const OFF: Modes = Modes {
    repeat: "off",
    shuffle: false,
    applies: true,
};
const PLAY: Option<Control> = None;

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

#[derive(Clone)]
struct Fake {
    state: Weak<State>,
    events: mpsc::UnboundedSender<Event>,
    refuse: Arc<Mutex<Option<NotTaken>>>,
    show: Arc<Mutex<Show>>,
    /// How many calls to storage were dropped before they began.
    unpolled: Arc<AtomicUsize>,
}

/// The real player can drop the call when this is polled or dropped. So the
/// authority must not be locked then.
struct Unlocked<T> {
    state: Weak<State>,
    work: flight::Work<'static, T>,
    /// Counts the drop, until this is polled.
    unpolled: Option<Arc<AtomicUsize>>,
}

impl<T> Future for Unlocked<T> {
    type Output = T;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        assert_unlocked(&self.state);
        self.unpolled = None;
        self.work.as_mut().poll(cx)
    }
}

impl<T> Drop for Unlocked<T> {
    fn drop(&mut self) {
        assert_unlocked(&self.state);
        if let Some(unpolled) = &self.unpolled {
            unpolled.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What the player shows. Without `changed` it is gone.
struct Show {
    event: watch::Event,
    position_ms: u64,
    /// The age of the next snapshots. After these they are new.
    ages: Vec<Duration>,
    snapshots: usize,
    changed: Option<tokio::sync::watch::Sender<()>>,
}

impl Default for Show {
    fn default() -> Self {
        Self {
            event: watch::Event {
                state: "stopped",
                track: None,
                queue: None,
                skipped: None,
                error: None,
                volume: Some(100),
                modes: Some(OFF),
                tags: None,
                jumps: 0,
                preparing: None,
            },
            position_ms: 0,
            ages: Vec::new(),
            snapshots: 0,
            changed: Some(tokio::sync::watch::Sender::new(())),
        }
    }
}

struct Signal(tokio::sync::watch::Receiver<()>);

impl watch::Changes for Signal {
    fn wait(&mut self) -> flight::Work<'_, bool> {
        Box::pin(async move { self.0.changed().await.is_ok() })
    }
}

/// What the player was asked to do. Dropping it ends the call without a result.
enum Event {
    /// The title of the folder.
    Browse(Option<String>, oneshot::Sender<Listed>, Call),
    Prepare(oneshot::Sender<Ready>, Call, Fake),
    /// `PLAY` or any other command.
    Handed(Option<Control>, oneshot::Sender<Outcome>, Call),
}

impl Event {
    fn listed(self, result: Listed) {
        let Event::Browse(_, done, call) = self else {
            panic!("not a browse")
        };
        drop(call);
        let _ = done.send(result);
    }

    fn prepared(self, refusal: Option<Refusal>) {
        let Event::Prepare(done, call, fake) = self else {
            panic!("not a play")
        };
        // Like the facade, which gives the call back only at the handover.
        let _ = done.send(match refusal {
            Some(refusal) => {
                drop(call);
                Err(refusal)
            }
            None => Ok(Box::new(Opened {
                fake,
                call: Some(call),
            })),
        });
    }

    fn answer(self, expected: Option<Control>, outcome: Outcome) {
        let Event::Handed(control, done, call) = self else {
            panic!("not handed over")
        };
        assert_eq!(control, expected);
        drop(call);
        let _ = done.send(outcome);
    }

    fn is_handed(&self, expected: Option<Control>) -> bool {
        matches!(self, Event::Handed(control, ..) if *control == expected)
    }
}

impl Fake {
    fn tell(&self, event: Event) {
        assert_unlocked(&self.state);
        assert!(self.events.send(event).is_ok());
    }

    fn unlocked<T: 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> flight::Work<'static, T> {
        Box::pin(Unlocked {
            state: self.state.clone(),
            work: Box::pin(work),
            unpolled: Some(Arc::clone(&self.unpolled)),
        })
    }

    fn assert_locked(&self) {
        let state = self.state.upgrade().unwrap();
        assert!(matches!(
            state.authority.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
    }

    /// The player changes, and tells so once.
    fn change(&self, change: impl FnOnce(&mut Show)) {
        let mut show = self.show.lock().unwrap();
        change(&mut show);
        if let Some(changed) = &show.changed {
            changed.send_replace(());
        }
    }

    fn snapshots(&self) -> usize {
        self.show.lock().unwrap().snapshots
    }

    fn take(&self, command: Option<Control>, call: Call) -> Handover {
        self.assert_locked();
        if let Some(reason) = *self.refuse.lock().unwrap() {
            return Err((reason, call));
        }
        let (done, result) = oneshot::channel();
        assert!(self.events.send(Event::Handed(command, done, call)).is_ok());
        Ok(Box::pin(async { result.await.unwrap_or(Outcome::Unknown) }))
    }
}

impl Player for Fake {
    fn root(&self) -> PlayerEntry {
        PlayerEntry::new("", None)
    }

    fn browse(&self, folder: &PlayerEntry, call: Call) -> Browsing {
        let (done, result) = oneshot::channel();
        let title = folder.title().map(str::to_owned);
        self.tell(Event::Browse(title, done, call));
        self.unlocked(async { result.await.unwrap_or(Err("unavailable")) })
    }

    fn prepare(&self, _: &PlayerEntry, call: Call, _: bool) -> Preparing {
        let (done, result) = oneshot::channel();
        self.tell(Event::Prepare(done, call, self.clone()));
        self.unlocked(async {
            let gone = Err(Refusal::Error("unavailable"));
            result.await.unwrap_or(gone)
        })
    }

    fn hand_over(&self, command: Control, call: Call) -> Handover {
        self.take(Some(command), call)
    }

    fn snapshot(&self) -> Option<watch::Snapshot> {
        self.assert_locked();
        let mut show = self.show.lock().unwrap();
        show.changed.as_ref()?;
        show.snapshots += 1;
        let age = show.ages.pop().unwrap_or_default();
        Some(watch::Snapshot {
            sampled_at: std::time::Instant::now().checked_sub(age).unwrap(),
            position_ms: show.position_ms,
            event: show.event.clone(),
        })
    }

    fn changes(&self) -> Option<Box<dyn watch::Changes>> {
        let show = self.show.lock().unwrap();
        let changed = show.changed.as_ref()?;
        Some(Box::new(Signal(changed.subscribe())))
    }
}

/// Has its call until it is played or dropped.
struct Opened {
    fake: Fake,
    call: Option<Call>,
}

impl Prepared for Opened {
    fn play(mut self: Box<Self>, call: Call) -> (Handover, Option<Call>) {
        (self.fake.take(PLAY, call), self.call.take())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.call.is_some() {
            assert_unlocked(&self.fake.state);
        }
    }
}

/// A folder with this many tracks, each with a title of this length.
struct List(usize, usize);

impl Listing for List {
    fn folder(&self) -> PlayerEntry {
        PlayerEntry::new("", None)
    }
    fn len(&self) -> usize {
        self.0
    }
    fn page(&self, first: usize, count: usize) -> Vec<PlayerEntry> {
        let numbers = (first..self.0).take(count);
        let entry = |n| PlayerEntry::new(&format!("{n:0width$}", width = self.1), None);
        numbers.map(entry).collect()
    }
    fn truncated(&self) -> bool {
        false
    }
    fn held_bytes(&self) -> usize {
        self.0 * self.1
    }
}

fn list(len: usize) -> Listed {
    Ok(Box::new(List(len, 4)))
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
        let service = LocalService::start_with_sessions(
            listener,
            &origin,
            certificate.cert.into(),
            key.into(),
            SessionCatalog::new(&["target"], &["source"]).unwrap(),
        )
        .unwrap();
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
            show: Arc::default(),
            unpolled: Arc::default(),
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
        Admission::new(&self.service.state, bearer, true, false, false)
            .unwrap()
            .with_local_player(offered)
    }

    /// One connection, from the hello until both sides have ended.
    fn connect(&self, script: impl AsyncFnOnce(&mut Peer)) {
        self.connect_with(WIDE, script);
    }

    fn connect_with(&self, capacity: usize, script: impl AsyncFnOnce(&mut Peer)) {
        self.connect_as(self.admission(true), capacity, script);
    }

    fn connect_as(
        &self,
        admission: Admission<'_>,
        capacity: usize,
        script: impl AsyncFnOnce(&mut Peer),
    ) {
        block_on(async {
            let (client, server) = tokio::io::duplex(capacity);
            let state = &self.service.state;
            let extension = Extension::On(Some(&self.player));
            let serve = serve_with(server, state, admission, extension);
            let script = async {
                let mut peer = Peer::new(client, self.track()).await;
                assert_eq!(peer.json().await["maxInFlight"], 4);
                script(&mut peer).await;
            };
            tokio::join!(unconstrained(serve), script);
        });
    }

    /// The state of the loop, for a test that takes single steps.
    fn socket<'s, 'a>(
        &'a self,
        ws: &'s mut WebSocketStream<Timed<'a, DuplexStream>>,
        admission: &'a Admission<'a>,
    ) -> PlayerSocket<'s, 'a, DuplexStream> {
        let state: &State = &self.service.state;
        PlayerSocket {
            ws,
            state,
            admission,
            player: Some(&self.player),
            flight: Flight::new(state.app.controllers().get(admission.controller)),
            base: Base::new(state, admission, IDLE),
            pages: None,
            watch: None,
            browses: (Instant::now(), 0),
            life: Life::default(),
        }
    }

    /// Creates a session over HTTP, which changes the list of sessions.
    async fn create_session(&self) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let state = &self.service.state;
        let body = r#"{"targetSetId":"target"}"#;
        let request = format!(
            "POST /v1/sessions HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
             Engine-Instance: {}\r\nIdempotency-Key: 00000000-0000-4000-8000-000000000001\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.service.address,
            self.pair.access_token.expose(),
            state.instance,
            body.len()
        );
        let (mut client, mut server) = tokio::io::duplex(WIDE);
        client.write_all(request.as_bytes()).await.unwrap();
        http::serve(&mut server, state).await.unwrap();
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 201 "), "{response}");
    }

    /// An identifier that this controller has for a track.
    fn track(&self) -> String {
        let identifiers = self.service.state.app.identifiers();
        let track = vec![PlayerEntry::new("synthetic", None)];
        let (ids, discarded) = identifiers.issue(self.pair.controller_id, 0, track);
        drop(discarded);
        ids.unwrap()[0].wire()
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

async fn server_socket<'a>(
    stream: DuplexStream,
    state: &'a State,
    admission: &'a Admission<'a>,
) -> WebSocketStream<Timed<'a, DuplexStream>> {
    let stream = Timed {
        inner: stream,
        started: None,
        frame_timer: None,
        byte_budget: MAX_INPUT * 2,
        control_started: false,
        state,
        admission,
        write_deadline: None,
        watch_fence: None,
        command_fence: None,
        library_fence: None,
        resource_fence: None,
    };
    WebSocketStream::from_raw_socket(stream, Role::Server, None).await
}

/// A job that has just ended.
fn job(id: u32, deadline: Instant) -> PlayerJob<'static> {
    Job {
        id,
        deadline,
        number: 1,
        stage: Stage::Waiting,
        _memory: None,
    }
}

/// The client, and the identifier of a track that it knows.
struct Peer(WebSocketStream<DuplexStream>, String);

impl Peer {
    async fn new(stream: DuplexStream, track: String) -> Self {
        let socket = WebSocketStream::from_raw_socket(stream, Role::Client, None).await;
        Self(socket, track)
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
        let track = &self.1;
        let body = match kind {
            "play" => format!(r#"{{"kind":"play","id":"{track}"}}"#),
            _ => format!(r#"{{"kind":"{kind}"}}"#),
        };
        self.request(id, "localplayer.command", &body).await;
    }

    async fn browse(&mut self, id: u32) {
        self.request(id, "localplayer.browse", "{}").await;
    }

    /// Registers a player watch, and gives its ID and the first snapshot.
    async fn watch(&mut self, id: u32) -> (String, Value) {
        self.request(id, "localplayer.watch", "{}").await;
        let mut reply = self.json().await;
        assert_eq!(
            (&reply["type"], &reply["id"], &reply["body"]["sequence"]),
            (&json!("result"), &json!(id), &json!(0))
        );
        let watch = reply["body"]["watchId"].as_str().unwrap().to_owned();
        (watch, reply["body"]["snapshot"].take())
    }

    async fn ack(&mut self, watch: &str, sequence: u32) {
        self.send(format!(
            r#"{{"type":"watchAck","watchId":"{watch}","sequence":{sequence}}}"#
        ))
        .await;
    }

    async fn close_watch(&mut self, watch: &str) {
        self.send(format!(r#"{{"type":"watchClose","watchId":"{watch}"}}"#))
            .await;
    }

    async fn event(&mut self, watch: &str, sequence: u32) -> Value {
        let mut event = self.json().await;
        assert_eq!(
            (&event["type"], &event["watchId"], &event["sequence"]),
            (&json!("watchEvent"), &json!(watch), &json!(sequence))
        );
        event["snapshot"].take()
    }

    async fn end(&mut self, watch: &str, code: &str) {
        let expected = json!({"type":"watchEnd","watchId":watch,"code":code});
        assert_eq!(self.json().await, expected);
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

/// Browse 1, pause 2, stop 3, and a second stop 4 that waits for the first.
async fn fill(peer: &mut Peer, events: &mut Events) -> [Event; 3] {
    peer.browse(1).await;
    peer.command(2, "pause").await;
    peer.command(3, "stop").await;
    peer.command(4, "stop").await;
    let mut next = async || events.recv().await.unwrap();
    let all = [next().await, next().await, next().await];
    assert!(matches!(all[0], Event::Browse(None, ..)));
    assert!(all[1].is_handed(PAUSE));
    assert!(all[2].is_handed(STOP));
    all
}

#[test]
fn four_requests_finish_in_any_order_and_a_fifth_is_refused() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        let [browse, pause, stop] = fill(peer, &mut events).await;
        peer.browse(5).await;
        peer.code(5, "rate_limited").await;
        peer.command(6, "resume").await;
        peer.code(6, "rate_limited").await;
        peer.request(7, "engine.capabilities", "{}").await;
        peer.code(7, "rate_limited").await;
        peer.command(8, "stop").await;
        peer.code(8, "rate_limited").await;
        assert!(events.try_recv().is_err());

        stop.answer(STOP, Outcome::Accepted);
        peer.outcome(3, "accepted").await;
        let second = events.recv().await.unwrap();
        second.answer(STOP, Outcome::Accepted);
        peer.outcome(4, "accepted").await;
        pause.answer(PAUSE, Outcome::Rejected("not_active"));
        assert_eq!(
            peer.json().await["body"],
            json!({"outcome":"rejected","reason":"not_active"})
        );
        browse.listed(Err("unavailable"));
        peer.code(1, "unavailable").await;

        // Every place is free again.
        peer.browse(9).await;
        events.recv().await.unwrap().listed(list(1));
        assert_eq!(peer.json().await["id"], 9);
        peer.command(10, "pause").await;
        let pause = events.recv().await.unwrap();
        pause.answer(PAUSE, Outcome::Accepted);
        peer.outcome(10, "accepted").await;
        peer.quiet(11).await;
    });
    assert!(events.try_recv().is_err());
    assert_eq!(rig.live(), 0);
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
        // The player has the stop, and storage still has the first call.
        peer.command(3, "play").await;
        peer.code(3, "rate_limited").await;
        stop.answer(STOP, Outcome::Accepted);
        peer.outcome(2, "accepted").await;
        peer.command(4, "play").await;
        peer.code(4, "rate_limited").await;
        play.prepared(None);
        peer.quiet(5).await;
        assert!(events.try_recv().is_err(), "the play never starts");

        peer.command(6, "play").await;
        events.recv().await.unwrap().prepared(None);
        let play = events.recv().await.unwrap();
        play.answer(PLAY, Outcome::Accepted);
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
        first.answer(STOP, Outcome::Accepted);
        peer.outcome(1, "accepted").await;
        let second = events.recv().await.unwrap();

        // One that waits can be cancelled. The one before is not affected.
        peer.command(4, "stop").await;
        peer.cancel(4).await;
        peer.code(4, "cancelled").await;
        second.answer(STOP, Outcome::Accepted);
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
        first.answer(STOP, Outcome::Accepted);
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
        stop.answer(STOP, Outcome::Accepted);
        let second = events.recv().await.unwrap();
        second.answer(STOP, Outcome::Accepted);
        peer.outcome(3, "accepted").await;
        peer.command(5, "play").await;
        peer.code(5, "rate_limited").await;
        play.prepared(None);
        browse.listed(list(1));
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
        stop.answer(STOP, Outcome::Accepted);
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
        pause.answer(PAUSE, Outcome::Accepted);
        peer.outcome(3, "accepted").await;
        peer.command(5, "pause").await;
        let pause = events.recv().await.unwrap();
        peer.cancel(5).await;
        pause.answer(PAUSE, Outcome::Accepted);
        peer.outcome(5, "accepted").await;
        peer.cancel(5).await;
        peer.quiet(6).await;

        peer.browse(7).await;
        let browse = events.recv().await.unwrap();
        peer.cancel(7).await;
        browse.listed(list(1));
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
        stop.answer(STOP, Outcome::Accepted);
        peer.outcome(4, "accepted").await;
        open.answer(PAUSE, Outcome::Accepted);
        peer.quiet(5).await;
        peer.command(6, "pause").await;
        assert!(events.recv().await.unwrap().is_handed(PAUSE));
        // The player ended without an answer.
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
        // The player still has its calls. Nothing else keeps the state.
        assert_eq!(rig.live(), 1);
        let [browse, pause, stop] = open.unwrap();
        browse.listed(list(1));
        pause.answer(PAUSE, Outcome::Accepted);
        assert_eq!(rig.live(), 1);
        stop.answer(STOP, Outcome::Accepted);
        assert_eq!(rig.live(), 0);
        assert!(events.try_recv().is_err(), "the second stop is dropped");
    }
}

#[test]
fn nothing_is_handed_over_after_a_revocation() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.command(1, "play").await;
        let play = events.recv().await.unwrap();
        peer.browse(2).await;
        let browse = events.recv().await.unwrap();
        play.prepared(None);
        browse.listed(list(100));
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
    assert!(handed.unwrap().is_handed(STOP));
}

#[test]
fn an_exhausted_budget_still_leaves_room_for_two_stops() {
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let ws = server_socket(server, state, &admission).await;
        let flight = Flight::new(state.app.controllers().get(admission.controller));
        let all: Vec<_> = std::iter::from_fn(|| flight.reserve_command()).collect();
        let player: Option<&dyn Player> = Some(&rig.player);
        let serve = serve_player(ws, state, &admission, player, flight, IDLE);
        let script = async {
            let mut peer = Peer::new(client, rig.track()).await;
            peer.browse(1).await;
            peer.code(1, "rate_limited").await;
            peer.request(2, "engine.capabilities", "{}").await;
            peer.code(2, "rate_limited").await;
            for (id, kind) in [(3, "play"), (4, "pause")] {
                peer.command(id, kind).await;
                peer.code(id, "rate_limited").await;
            }
            peer.command(5, "stop").await;
            let first = events.recv().await.unwrap();
            peer.command(6, "stop").await;
            first.answer(STOP, Outcome::Accepted);
            peer.outcome(5, "accepted").await;
            let second = events.recv().await.unwrap();
            second.answer(STOP, Outcome::Accepted);
            peer.outcome(6, "accepted").await;
            drop(all);
            peer.quiet(7).await;
        };
        tokio::join!(unconstrained(serve), script);
    });
}

#[test]
fn a_refusal_reaches_the_client() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        *rig.player.refuse.lock().unwrap() = Some(NotTaken::Full);
        peer.command(1, "pause").await;
        peer.code(1, "rate_limited").await;
        peer.command(2, "play").await;
        events.recv().await.unwrap().prepared(None);
        peer.code(2, "rate_limited").await;
        *rig.player.refuse.lock().unwrap() = None;
        // The refused play has given its place back.
        peer.command(3, "play").await;
        let refusal = Refusal::Rejected("library_busy");
        events.recv().await.unwrap().prepared(Some(refusal));
        assert_eq!(
            peer.json().await["body"],
            json!({"outcome":"rejected","reason":"library_busy"})
        );
        peer.1 = "A".repeat(22);
        peer.command(4, "play").await;
        assert_eq!(
            peer.json().await["body"],
            json!({"outcome":"rejected","reason":"not_found"})
        );
        assert!(events.try_recv().is_err());
    });
}

#[test]
fn a_player_that_has_ended_takes_no_command() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        *rig.player.refuse.lock().unwrap() = Some(NotTaken::Gone);
        for (id, kind) in [(1, "pause"), (2, "stop")] {
            peer.command(id, kind).await;
            peer.code(id, "unavailable").await;
        }
        assert!(events.try_recv().is_err());
    });
    assert_eq!(rig.live(), 0);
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
        peer.browse(4).await;
        events.recv().await.unwrap().listed(list(0));
        assert_eq!(peer.json().await["body"]["items"], json!([]));
    });
}

fn page_body(page: &Value) -> String {
    json!({"id":page["body"]["id"],"cursor":page["body"]["nextCursor"]}).to_string()
}

#[test]
fn a_listing_has_pages_until_the_next_browse_is_admitted() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.browse(1).await;
        events.recv().await.unwrap().listed(list(130));
        let first = peer.json().await;
        assert_eq!(first["body"]["items"].as_array().unwrap().len(), 64);
        let next = page_body(&first);
        // Every page comes from the held list, without storage.
        peer.request(2, "localplayer.browse", &next).await;
        let second = peer.json().await;
        assert_eq!(second["body"]["items"][0]["title"], "0064");
        assert_eq!(second["body"]["id"], first["body"]["id"]);
        peer.request(3, "localplayer.browse", &page_body(&second))
            .await;
        let last = peer.json().await;
        assert_eq!(last["body"]["items"].as_array().unwrap().len(), 2);
        assert_eq!(last["body"]["nextCursor"], Value::Null);
        peer.request(4, "localplayer.browse", &next).await;
        assert_eq!(peer.json().await["body"], second["body"]);

        // The held list never leaves too little memory for the next one.
        let track = json!({"id":second["body"]["items"][0]["id"]}).to_string();
        peer.request(5, "localplayer.browse", &track).await;
        let browse = events.recv().await.unwrap();
        assert!(matches!(&browse, Event::Browse(Some(title), ..) if title == "0064"));
        peer.request(6, "localplayer.browse", &next).await;
        peer.code(6, "rate_limited").await;
        browse.listed(Err("not_found"));
        peer.code(5, "not_found").await;
        peer.request(7, "localplayer.browse", &next).await;
        peer.code(7, "cursor_expired").await;

        let unknown = json!({"id":"A".repeat(22)}).to_string();
        peer.request(8, "localplayer.browse", &unknown).await;
        peer.code(8, "not_found").await;
        assert!(events.try_recv().is_err());
    });
    assert_eq!(rig.live(), 0);
}

#[test]
fn a_page_is_never_larger_than_the_protocol_allows() {
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        peer.browse(1).await;
        let browse = events.recv().await.unwrap();
        browse.listed(Ok(Box::new(List(64, 1100))));
        peer.code(1, "unavailable").await;
        peer.quiet(2).await;
    });
}

#[test]
fn a_silent_client_loses_its_connection_even_with_a_request_in_progress() {
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    let limit = Duration::from_millis(300);
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let ws = server_socket(server, state, &admission).await;
        let flight = Flight::new(state.app.controllers().get(admission.controller));
        let start = Instant::now();
        let player: Option<&dyn Player> = Some(&rig.player);
        let serve = serve_player(ws, state, &admission, player, flight, limit);
        let script = async {
            let mut peer = Peer::new(client, String::new()).await;
            peer.browse(1).await;
            let _browse = events.recv().await.unwrap();
            peer.gone().await;
        };
        tokio::join!(unconstrained(serve), script);
        assert!(start.elapsed() >= limit);
    });
}

#[test]
fn too_many_messages_in_a_second_end_the_connection() {
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        // Unknown requests, so that nothing is answered.
        for _ in 0..100 {
            let cancel = r#"{"type":"cancel","id":9}"#;
            if peer.0.send(Message::Text(cancel.into())).await.is_err() {
                break;
            }
        }
        peer.gone().await;
    });
}

#[test]
fn a_bad_message_closes_with_its_code_and_a_ping_gets_a_pong() {
    use tungstenite::protocol::frame::{
        coding::{Data, OpCode},
        Frame,
    };
    let (rig, _events) = Rig::new();
    let text = |text: &str| Message::Text(text.into());
    let not_utf8 = Frame::message(vec![0xff], OpCode::Data(Data::Text), true);
    for (message, code) in [
        (Message::Binary(vec![1].into()), CloseCode::Protocol),
        (text("[]"), CloseCode::Protocol),
        (text("{"), CloseCode::Invalid),
        (Message::Frame(not_utf8), CloseCode::Invalid),
        (text(&" ".repeat(MAX_INPUT + 1)), CloseCode::Size),
    ] {
        rig.connect(async |peer| {
            peer.0.send(Message::Ping(vec![7].into())).await.unwrap();
            let pong = peer.0.next().await.unwrap().unwrap();
            assert_eq!(pong, Message::Pong(vec![7].into()));
            peer.quiet(1).await;
            peer.0.send(message).await.unwrap();
            let Some(Ok(Message::Close(Some(close)))) = peer.0.next().await else {
                panic!("no close frame for {code}")
            };
            assert_eq!(close.code, code);
        });
    }
}

/// The timer normally ends such a request first.
#[test]
fn a_late_result_is_not_used_even_if_the_timer_did_not_run() {
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let now = Instant::now();
        let listed = socket.finish(job(1, now), Done::Listed(list(100)));
        assert!(listed.await.is_ok());
        peer.code(1, "deadline_exceeded").await;
        assert!(socket.pages.is_none());
        let play: Box<dyn Prepared> = Box::new(Opened {
            fake: rig.player.clone(),
            call: None,
        });
        let soon = now + Duration::from_millis(499);
        let prepared = socket.finish(job(2, soon), Done::Prepared(Ok(play)));
        assert!(prepared.await.is_ok());
        peer.code(2, "deadline_exceeded").await;
    });
    assert!(events.try_recv().is_err());
}

#[test]
fn a_page_or_browse_that_arrives_too_late_is_not_served() {
    use flight::Operation as Asked;
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let later = Instant::now() + LIMIT;
        let listed = socket.finish(job(1, later), Done::Listed(list(100)));
        assert!(listed.await.is_ok());
        let first = peer.json().await;
        let id = |name: &str| Identifier::parse(first["body"][name].as_str().unwrap()).unwrap();
        let page = Asked::Page(id("id"), id("nextCursor"));
        assert!(socket.admit(2, Instant::now(), page).await.is_ok());
        peer.code(2, "deadline_exceeded").await;
        // The cursor still works for a request in time.
        assert!(socket.admit(3, later, page).await.is_ok());
        assert_eq!(peer.json().await["body"]["nextCursor"], Value::Null);
        let browse = Asked::Browse(None);
        assert!(socket.admit(4, Instant::now(), browse).await.is_ok());
        peer.code(4, "deadline_exceeded").await;
    });
    assert!(events.try_recv().is_err(), "storage was never asked");
}

/// The loop normally sees the revocation first.
#[test]
fn no_identifier_is_issued_after_a_revocation() {
    let (rig, _events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (_client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut socket = rig.socket(&mut ws, &admission);
        rig.revoke();
        let later = Instant::now() + LIMIT;
        let listed = socket.finish(job(1, later), Done::Listed(list(100)));
        assert!(matches!(listed.await, Err(End::Silent)));
    });
    assert!(!state.app.identifiers().holds(rig.pair.controller_id));
}

#[test]
fn a_session_watch_gets_its_events_in_the_player_loop() {
    let (rig, _events) = Rig::with(Permission::Control, engine());
    rig.connect(async |peer| {
        peer.request(1, "session.watch", r#"{"scope":"list"}"#)
            .await;
        let registered = peer.json().await;
        let watch = registered["body"]["watchId"].as_str().unwrap();
        let ack = format!(r#"{{"type":"watchAck","watchId":"{watch}","sequence":0}}"#);
        peer.send(ack).await;
        rig.create_session().await;
        let event = peer.json().await;
        assert_eq!(event["type"], "watchEvent");
        assert_eq!(event["watchId"], watch);
        assert_eq!(event["sequence"], 1);
        assert_ne!(event["snapshot"], registered["body"]["snapshot"]);
    });
}

#[test]
fn a_session_watch_without_an_acknowledgement_ends_in_the_player_loop() {
    let (rig, _events) = Rig::with(Permission::Control, engine());
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let ready = Some(super::Ready::Watch(WatchScope::List {}));
        let later = Instant::now() + LIMIT;
        assert!(socket
            .finish(job(1, later), Done::Base(ready))
            .await
            .is_ok());
        // The real limit is 10 seconds after the snapshot.
        let watch = socket.base.watches[0].as_mut().unwrap();
        let due = watch.due.replace(Instant::now()).unwrap();
        assert_eq!(due, watch.last_release + Duration::from_secs(10));
        let script = async {
            let mut peer = peer;
            let registered = peer.json().await;
            let end = peer.json().await;
            assert_eq!(end["type"], "watchEnd");
            assert_eq!(end["watchId"], registered["body"]["watchId"]);
            assert_eq!(end["code"], "resync_required");
        };
        tokio::join!(unconstrained(socket.run()), script);
    });
}

#[test]
fn a_shutdown_does_not_wait_for_calls_that_the_player_still_has() {
    let (rig, mut events) = Rig::new();
    let mut open = None;
    rig.connect(async |peer| open = Some(fill(peer, &mut events).await));
    assert_eq!(rig.live(), 1);
    let state = Arc::downgrade(&rig.service.state);
    let Rig { service, .. } = rig;
    service.shutdown().unwrap();
    assert!(state.upgrade().is_none(), "a call keeps the service");
    drop(open);
}

fn engine() -> AccessList {
    AccessList::new(&["target"], &["source"], &[], &[]).unwrap()
}

/// One connection of a controller that may use the engine, not the player.
fn base_replies(extension: impl Fn(&Rig) -> Extension<'_>) -> (Value, Vec<Value>) {
    let (rig, mut events) = Rig::with(Permission::Control, engine());
    let mut hello = Value::Null;
    let mut replies = Vec::new();
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let serve = serve_with(
            server,
            &rig.service.state,
            rig.admission(true),
            extension(&rig),
        );
        let script = async {
            let mut peer = Peer::new(client, "A".repeat(22)).await;
            hello = peer.json().await["maxInFlight"].take();
            let requests = [
                ("engine.capabilities", "{}"),
                ("library.providers", "{}"),
                ("localwave.metadata.v1", "{}"),
                ("session.command", "{}"),
                ("session.watch", r#"{"scope":"list"}"#),
                ("session.watch", r#"{"scope":"list"}"#),
                ("unheard", "{}"),
            ];
            for (id, (op, body)) in (1..).zip(requests) {
                peer.request(id, op, body).await;
                let mut reply = peer.json().await;
                if let Some(watch) = reply["body"].get_mut("watchId") {
                    let watch = watch.take();
                    let watch = watch.as_str().unwrap();
                    peer.send(format!(
                        r#"{{"type":"watchAck","watchId":"{watch}","sequence":0}}"#
                    ))
                    .await;
                }
                if let Some(body) = reply["body"].as_object_mut() {
                    body.remove("engineInstance");
                }
                replies.push(reply);
            }
            assert_eq!(replies[0]["type"], "result");
            assert_eq!(replies[4]["type"], "result");
            if hello == 4 {
                let mut id = 20;
                for kind in ["play", "stop"] {
                    id += 1;
                    peer.command(id, kind).await;
                    peer.code(id, "not_found").await;
                }
                peer.browse(30).await;
                peer.code(30, "not_found").await;
                peer.request(31, "localplayer.watch", "{}").await;
                peer.code(31, "not_found").await;
                peer.command(32, "unheard").await;
                peer.code(32, "invalid_request").await;
            }
        };
        tokio::join!(unconstrained(serve), script);
    });
    assert!(events.try_recv().is_err());
    (hello, replies)
}

#[test]
fn the_extension_serves_base_requests_and_hides_the_player_without_the_right() {
    let (before, expected) = base_replies(|_| Extension::Off);
    assert_eq!(before, 1);
    for with_player in [true, false] {
        let (hello, replies) =
            base_replies(|rig| Extension::On(with_player.then_some(&rig.player as &dyn Player)));
        assert_eq!(hello, 4);
        assert_eq!(replies, expected);
    }
}

#[test]
fn an_engine_without_a_player_answers_like_one_without_the_right() {
    let (rig, _events) = Rig::with(Permission::Read, AccessList::for_local_player());
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let admission = rig.admission(true);
        let serve = serve_with(server, &rig.service.state, admission, Extension::On(None));
        let script = async {
            let mut peer = Peer::new(client, rig.track()).await;
            assert_eq!(peer.json().await["maxInFlight"], 4);
            peer.command(1, "stop").await;
            peer.code(1, "not_found").await;
            peer.browse(2).await;
            peer.code(2, "not_found").await;
            peer.quiet(3).await;
        };
        tokio::join!(unconstrained(serve), script);
    });
}

/// Every connection that did not negotiate the extension.
#[test]
fn other_connections_keep_one_request_and_the_same_bytes() {
    let player_only = AccessList::for_local_player;
    for (acl, offered, enabled) in [
        (engine(), false, true),
        (engine(), true, false),
        (player_only(), false, true),
        (player_only(), true, false),
    ] {
        let (rig, mut events) = Rig::with(Permission::Control, acl);
        block_on(async {
            let (client, server) = tokio::io::duplex(WIDE);
            let state = &rig.service.state;
            // Without session watches, as this admission did not ask for them.
            let bearer = Secret::parse(rig.pair.access_token.expose()).unwrap();
            let admission = Admission::new(state, bearer, false, false, false)
                .unwrap()
                .with_local_player(offered);
            let connection = URL_SAFE_NO_PAD.encode(admission.connection_id);
            let extension = if enabled {
                Extension::On(Some(&rig.player))
            } else {
                Extension::Off
            };
            let serve = serve_with(server, state, admission, extension);
            let script = async {
                let mut peer = Peer::new(client, String::new()).await;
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

fn playing(show: &mut Show) {
    show.event.state = "playing";
    show.event.track = Some(watch::Track {
        instance: 7,
        title: "synthetic".into(),
        duration_ms: None,
    });
}

#[test]
fn a_player_watch_shows_every_change_once_it_may() {
    let (rig, _events) = Rig::new();
    let player = &rig.player;
    let begin = Instant::now();
    rig.connect(async |peer| {
        let (watch, first) = peer.watch(1).await;
        assert_eq!(
            first,
            json!({"state":"stopped","controlAllowed":true,"track":null,
                "queue":null,"skipped":null,"error":null})
        );
        peer.request(2, "localplayer.watch", "{}").await;
        peer.code(2, "rate_limited").await;

        // Nothing without an acknowledgement, however much changes.
        player.change(playing);
        player.change(|show| show.position_ms = 5_000);
        time::sleep(Duration::from_millis(1_100)).await;
        peer.quiet(3).await;
        peer.ack(&watch, 0).await;
        let event = peer.event(&watch, 1).await;
        assert_eq!(event["state"], "playing");
        assert_eq!(event["track"]["trackInstance"], 7);
        assert_eq!(event["track"]["positionMs"], 5_000);

        // The time that passes is no event, although the player may signal.
        peer.ack(&watch, 1).await;
        let looked = player.snapshots();
        player.change(|show| show.position_ms = 6_000);
        time::sleep(Duration::from_millis(1_100)).await;
        peer.quiet(4).await;
        assert_eq!(player.snapshots(), looked + 1);

        // A pause and a resume look the same, but the position has jumped.
        player.change(|show| show.event.jumps += 1);
        player.change(|show| show.event.jumps += 1);
        let released = Instant::now();
        let event = peer.event(&watch, 2).await;
        assert_eq!(event["track"]["positionMs"], 6_000);
        assert!(event.get("jumps").is_none());
        // At once: more than a second has passed. The next one has to wait.
        assert!(released.elapsed() < Duration::from_millis(900));
        peer.ack(&watch, 2).await;
        player.change(|show| show.event.state = "paused");
        assert_eq!(peer.event(&watch, 3).await["state"], "paused");
        assert!(begin.elapsed() >= Duration::from_secs(3));

        // An older acknowledgement permits nothing, and one from the future ends it.
        peer.ack(&watch, 2).await;
        peer.ack(&watch, 4).await;
        peer.end(&watch, "resync_required").await;
        let (again, _) = peer.watch(5).await;
        assert_ne!(again, watch);
        peer.close_watch(&again).await;
        player.change(playing);
        time::sleep(Duration::from_millis(1_100)).await;
        peer.quiet(6).await;
        peer.watch(7).await;
    });
}

#[test]
fn only_a_client_that_negotiated_the_volume_knows_it() {
    const QUIETER: &str = r#"{"kind":"volume","percent":40}"#;
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        let (watch, first) = peer.watch(1).await;
        assert_eq!(first.get("volume"), None);
        peer.ack(&watch, 0).await;
        rig.player.change(|show| show.event.volume = Some(70));
        time::sleep(Duration::from_millis(1_100)).await;
        // Or an event would come before this answer.
        peer.quiet(2).await;
        peer.request(3, "localplayer.command", QUIETER).await;
        peer.code(3, "invalid_request").await;
    });
    let admission = rig.admission(true).with_volume(true);
    rig.connect_as(admission, WIDE, async |peer| {
        let (watch, first) = peer.watch(1).await;
        assert_eq!(first["volume"], 70);
        peer.ack(&watch, 0).await;
        peer.request(2, "localplayer.command", QUIETER).await;
        let command = events.recv().await.unwrap();
        command.answer(Some(Control::Volume(40)), Outcome::Accepted);
        peer.outcome(2, "accepted").await;
        rig.player.change(|show| show.event.volume = Some(40));
        assert_eq!(peer.event(&watch, 1).await["volume"], 40);
    });
}

#[test]
fn only_a_client_that_negotiated_them_knows_repeat_and_shuffle() {
    const SHUFFLE: &str = r#"{"kind":"shuffle","on":true}"#;
    let shuffled = Some(Modes {
        shuffle: true,
        ..OFF
    });
    let (rig, mut events) = Rig::new();
    rig.connect(async |peer| {
        let (watch, first) = peer.watch(1).await;
        assert_eq!(first.get("modes"), None);
        peer.ack(&watch, 0).await;
        rig.player.change(|show| show.event.modes = shuffled);
        time::sleep(Duration::from_millis(1_100)).await;
        // Or an event would come before this answer.
        peer.quiet(2).await;
        for (id, body) in [(3, SHUFFLE), (4, r#"{"kind":"repeat","mode":"all"}"#)] {
            peer.request(id, "localplayer.command", body).await;
            peer.code(id, "invalid_request").await;
        }
    });
    let admission = rig.admission(true).with_modes(true);
    rig.connect_as(admission, WIDE, async |peer| {
        let (watch, first) = peer.watch(1).await;
        let expected = json!({"repeat": "off", "shuffle": true, "applies": true});
        assert_eq!(first["modes"], expected);
        peer.ack(&watch, 0).await;
        peer.request(2, "localplayer.command", SHUFFLE).await;
        let command = events.recv().await.unwrap();
        command.answer(Some(Control::Shuffle(true)), Outcome::Accepted);
        peer.outcome(2, "accepted").await;
        rig.player.change(|show| show.event.modes = Some(OFF));
        assert_eq!(peer.event(&watch, 1).await["modes"]["shuffle"], false);
    });
}

#[test]
fn a_controller_that_may_only_read_sees_repeat_and_shuffle_but_sets_neither() {
    let (rig, mut events) = Rig::with(Permission::Read, AccessList::for_local_player());
    rig.player.change(|show| show.event.modes = Some(OFF));
    let admission = rig.admission(true).with_modes(true);
    rig.connect_as(admission, WIDE, async |peer| {
        let (_, first) = peer.watch(1).await;
        assert_eq!(first["modes"]["repeat"], "off");
        let shuffle = r#"{"kind":"shuffle","on":true}"#;
        for (id, body) in [(2, shuffle), (3, r#"{"kind":"repeat","mode":"one"}"#)] {
            peer.request(id, "localplayer.command", body).await;
            peer.code(id, "forbidden").await;
        }
        assert!(events.try_recv().is_err());
    });
}

#[test]
fn only_a_client_that_negotiated_them_sees_the_names_in_the_file() {
    let tags = |artist: &str| {
        Some(Tags {
            title: None,
            artist: Some(artist.to_owned()),
            album: None,
        })
    };
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        let (watch, first) = peer.watch(1).await;
        assert_eq!(first.get("tags"), None);
        peer.ack(&watch, 0).await;
        rig.player.change(|show| show.event.tags = tags("one"));
        time::sleep(Duration::from_millis(1_100)).await;
        // Or an event would come before this answer.
        peer.quiet(2).await;
    });
    let admission = rig.admission(true).with_tags(true);
    rig.connect_as(admission, WIDE, async |peer| {
        let (watch, first) = peer.watch(1).await;
        let expected = json!({"title": null, "artist": "one", "album": null});
        assert_eq!(first["tags"], expected);
        peer.ack(&watch, 0).await;
        rig.player.change(|show| show.event.tags = None);
        let event = peer.event(&watch, 1).await;
        assert_eq!(event.get("tags"), Some(&Value::Null));
    });
}

#[test]
fn a_controller_that_may_only_read_sees_that_in_the_snapshot() {
    let (rig, _events) = Rig::with(Permission::Read, AccessList::for_local_player());
    rig.connect(async |peer| {
        let (_, first) = peer.watch(1).await;
        assert_eq!(first["controlAllowed"], false);
    });
}

#[test]
fn a_player_watch_ends_with_the_player() {
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        let (watch, _) = peer.watch(1).await;
        // Without an acknowledgement, which the end does not need.
        rig.player.show.lock().unwrap().changed = None;
        peer.end(&watch, "unavailable").await;
        peer.request(2, "localplayer.watch", "{}").await;
        peer.code(2, "unavailable").await;
        peer.quiet(3).await;
    });
}

#[test]
fn a_snapshot_that_is_too_old_is_taken_again() {
    let (rig, _events) = Rig::new();
    rig.player.change(|show| {
        playing(show);
        show.ages = vec![Duration::from_secs(2), Duration::from_secs(6)];
    });
    rig.connect(async |peer| {
        let (watch, first) = peer.watch(1).await;
        let age = first["track"]["sampleAgeMs"].as_u64().unwrap();
        assert!((2_000..=5_000).contains(&age), "{age}");
        assert_eq!(rig.player.snapshots(), 2);
        peer.close_watch(&watch).await;
        rig.player
            .change(|show| show.ages = vec![Duration::from_secs(6); 3]);
        peer.request(2, "localplayer.watch", "{}").await;
        peer.code(2, "unavailable").await;
    });
}

#[test]
fn a_late_acknowledgement_ends_the_player_watch() {
    let (rig, _events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let later = Instant::now() + LIMIT;
        let before = Instant::now();
        let registered = socket.admit(1, later, flight::Operation::Watch).await;
        assert!(registered.is_ok());
        // The real limit is 10 seconds after the snapshot.
        let now = Instant::now();
        let due = &mut socket.watch.as_mut().unwrap().due;
        let limit = Duration::from_secs(10);
        assert!((before + limit..=now + limit).contains(&due.replace(now).unwrap()));
        let script = async {
            let reply = peer.json().await;
            let watch = reply["body"]["watchId"].as_str().unwrap();
            peer.end(watch, "resync_required").await;
            drop(peer);
        };
        tokio::join!(unconstrained(socket.run()), script);
    });
}

#[test]
fn a_player_watch_keeps_a_silent_connection_open() {
    let (rig, _events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    let limit = Duration::from_millis(300);
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let ws = server_socket(server, state, &admission).await;
        let flight = Flight::new(state.app.controllers().get(admission.controller));
        let player: Option<&dyn Player> = Some(&rig.player);
        let serve = serve_player(ws, state, &admission, player, flight, limit);
        let script = async {
            let mut peer = Peer::new(client, String::new()).await;
            let (watch, _) = peer.watch(1).await;
            peer.ack(&watch, 0).await;
            time::sleep(limit * 3).await;
            peer.quiet(2).await;
            peer.close_watch(&watch).await;
            let closed = Instant::now();
            peer.gone().await;
            assert!(closed.elapsed() >= limit / 2);
        };
        tokio::join!(unconstrained(serve), script);
    });
}

/// Asks for another connection of the same controller.
fn is_refused(rig: &Rig) -> bool {
    let bearer = Secret::parse(rig.pair.access_token.expose()).unwrap();
    let admission = Admission::new(&rig.service.state, bearer, true, false, false);
    matches!(admission, Err(Problem::RateLimited))
}

/// The network of a phone can keep its old connection open after the phone has gone.
#[test]
fn another_connection_gets_in_once_the_old_client_does_not_answer() {
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        // A watch, or it would end by itself.
        let (watch, _) = peer.watch(1).await;
        peer.ack(&watch, 0).await;
        peer.quiet(2).await;
        assert!(is_refused(&rig));
        time::sleep(PROBE_TIME / 2).await;
        assert!(is_refused(&rig));
        time::sleep(PROBE_TIME).await;
        assert!(!is_refused(&rig));
        let ping = peer.0.next().await.unwrap().unwrap();
        assert_eq!(ping, Message::Ping(Vec::new().into()));
        peer.gone().await;
    });
}

#[test]
fn a_client_that_answers_keeps_its_connection_however_often_another_asks() {
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        let (watch, _) = peer.watch(1).await;
        peer.ack(&watch, 0).await;
        peer.quiet(2).await;
        assert!(is_refused(&rig));
        let ping = peer.0.next().await.unwrap().unwrap();
        assert_eq!(ping, Message::Ping(Vec::new().into()));
        // The answer, and nothing else.
        peer.0.flush().await.unwrap();
        for _ in 0..4 {
            time::sleep(PROBE_TIME / 2).await;
            assert!(is_refused(&rig));
        }
        // Without another ping so soon, or this would not be the next message.
        peer.quiet(3).await;
    });
}

#[test]
fn a_revocation_ends_a_player_watch_without_another_event() {
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        let (watch, _) = peer.watch(1).await;
        peer.ack(&watch, 0).await;
        peer.quiet(2).await;
        rig.player.change(playing);
        rig.revoke();
        peer.gone().await;
    });
    // The count of open watches is right again.
    let watches = rig.service.state.app.watches();
    let all: Vec<_> = std::iter::from_fn(|| watches.open(rig.pair.controller_id, 0)).collect();
    assert_eq!(all.len(), 4);
}

/// The loop normally sees the revocation first.
#[test]
fn no_player_event_is_written_after_a_revocation() {
    let (rig, _events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let later = Instant::now() + LIMIT;
        let registered = socket.admit(1, later, flight::Operation::Watch).await;
        assert!(registered.is_ok());
        assert_eq!(peer.json().await["id"], 1);
        rig.player.change(playing);
        rig.revoke();
        assert!(matches!(socket.player_event().await, Err(End::Silent)));
        drop(socket);
        drop(ws);
        peer.gone().await;
    });
}

/// Rights do not change within a binding, so the loop cannot show this check.
#[test]
fn a_message_about_the_player_needs_the_right_when_it_is_written() {
    for (acl, allowed) in [(AccessList::for_local_player(), true), (engine(), false)] {
        let (rig, _events) = Rig::with(Permission::Control, acl);
        let admission = rig.admission(true);
        let state: &State = &rig.service.state;
        let limit = Some(Instant::now() + LIMIT);
        let write = |resource| {
            write_authority(state, &admission, limit, None, None, None, resource).is_ok()
        };
        assert!(write(None));
        assert_eq!(write(Some(Resource::Player)), allowed);
    }
}

#[test]
fn too_many_player_watches_are_refused() {
    let (rig, _events) = Rig::new();
    let watches = rig.service.state.app.watches();
    let mut open: Vec<_> = std::iter::from_fn(|| watches.open(rig.pair.controller_id, 0)).collect();
    rig.connect(async |peer| {
        peer.request(1, "localplayer.watch", "{}").await;
        peer.code(1, "rate_limited").await;
        drop(open.pop());
        peer.watch(2).await;
    });
}

#[test]
fn one_value_of_the_service_decides_whether_the_extension_is_negotiated() {
    let (rig, _events) = Rig::new();
    let on = LocalPlayer::On(Some(Linked::for_test(rig.player.clone())));
    for (player, offered, negotiated) in [
        (&on, true, true),
        (&on, false, false),
        (&LocalPlayer::On(None), true, true),
        (&LocalPlayer::Off, true, false),
    ] {
        let admission = rig.admission(offered);
        let extension = player.extension();
        assert_eq!(extension.negotiated(&admission).is_some(), negotiated);
        assert_eq!(player.echoes(&admission), negotiated);
    }
    // An engine without a player says that it knows the extension, if it could
    // have one.
    let admission = rig.admission(true);
    let echoes = rig.service.state.local_player.echoes(&admission);
    assert_eq!(echoes, cfg!(target_os = "linux"));
}

/// The player loop gives such a controller nothing but its own operations.
#[test]
fn a_player_controller_gets_no_other_operation() {
    let (rig, _events) = Rig::new();
    rig.connect(async |peer| {
        let item = "A".repeat(22);
        let item = format!(r#"{{"itemId":"{item}"}}"#);
        for (id, op, body) in [
            (1, "library.providers", "{}"),
            (2, "library.children", item.as_str()),
        ] {
            peer.request(id, op, body).await;
            peer.code(id, "not_found").await;
        }
        // Never offered to it, so the answer does not depend on the right.
        for (id, op) in [(3, "session.watch"), (4, "session.command")] {
            peer.request(id, op, r#"{"scope":"list"}"#).await;
            peer.code(id, "capability_unsupported").await;
        }
        peer.quiet(5).await;
    });
}

/// The fake player checks each drop.
#[test]
fn a_storage_call_that_never_began_is_dropped_without_the_authority_lock() {
    use flight::Operation as Asked;
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    let track = Identifier::parse(&rig.track()).unwrap();
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let later = Instant::now() + LIMIT;
        let unpolled = || rig.player.unpolled.load(Ordering::Relaxed);

        // By a cancel.
        assert!(socket.admit(1, later, Asked::Browse(None)).await.is_ok());
        assert!(socket.flight.cancel(1));
        assert_eq!(unpolled(), 1);
        drop(events.recv().await);
        // By a `stop`, which then goes to the player with the authority locked.
        assert!(socket.admit(2, later, Asked::Play(track)).await.is_ok());
        let play = events.recv().await;
        let stop = Asked::Control(Control::Stop);
        assert!(socket.admit(3, later, stop).await.is_ok());
        assert_eq!(unpolled(), 2);
        peer.code(2, "cancelled").await;
        assert!(events.recv().await.unwrap().is_handed(STOP));
        drop(play);
        // By a revocation and the end of the connection.
        assert!(socket.admit(4, later, Asked::Browse(None)).await.is_ok());
        rig.revoke();
        assert_eq!(unpolled(), 2);
        drop(socket);
        assert_eq!(unpolled(), 3);
    });
}

#[test]
fn only_a_message_about_the_player_asks_for_its_right() {
    let (rig, _events) = Rig::with(Permission::Control, engine());
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        for about_player in [false, true] {
            let (_client, server) = tokio::io::duplex(WIDE);
            let mut ws = server_socket(server, state, &admission).await;
            let mut socket = rig.socket(&mut ws, &admission);
            if about_player {
                let reply = socket.reply("{}".into()).await;
                assert!(matches!(reply, Err(End::Silent)));
            } else {
                assert!(socket.tell("{}".into()).await.is_ok());
            }
        }
    });
}

#[test]
fn one_connection_stays_free_of_watches() {
    use crate::lan_service::active_fence_tests::pair_with;
    let (rig, mut events) = Rig::new();
    let state: &State = &rig.service.state;
    let connect = |nonce: u8| {
        let (_, pair) = pair_with(&rig.service, nonce, AccessList::for_local_player());
        Admission::new(state, pair.access_token, false, false, false)
    };
    let mut watching: Vec<_> = (100..99 + MAX_SOCKETS as u8)
        .map(|nonce| {
            let admission = connect(nonce).ok().unwrap();
            let place = state
                .app
                .watches()
                .open(admission.controller, admission.revision);
            (place.unwrap(), admission)
        })
        .collect();
    rig.connect(async |peer| {
        assert!(matches!(
            connect(99 + MAX_SOCKETS as u8),
            Err(Problem::RateLimited)
        ));
        peer.request(1, "localplayer.watch", "{}").await;
        peer.code(1, "rate_limited").await;
        peer.command(2, "stop").await;
        events.recv().await.unwrap().answer(STOP, Outcome::Accepted);
        peer.outcome(2, "accepted").await;
        // It need not connect again to get a place that becomes free.
        drop(watching.pop());
        peer.watch(3).await;
    });
}

/// A session watch may be silent as well, so it takes one of the same seats.
#[test]
fn the_last_connection_gets_no_session_watch() {
    use crate::lan_service::active_fence_tests::pair_with;
    const LAST: usize = MAX_SOCKETS - 1;
    let (rig, _events) = Rig::with(Permission::Control, engine());
    let state: &State = &rig.service.state;
    let connect = |nonce: u8| {
        let (_, pair) = pair_with(&rig.service, nonce, engine());
        Admission::new(state, pair.access_token, true, false, false)
    };
    let connections: Vec<_> = (100..100 + MAX_SOCKETS as u8)
        .map(|n| connect(n).ok().unwrap())
        .collect();
    let watch = |n: usize| ActiveWatch::register(state, &connections[n], WatchScope::List {});
    let mut open: Vec<_> = (0..LAST).map(|n| watch(n).ok().unwrap().0).collect();
    assert!(matches!(watch(LAST), Err(Problem::RateLimited)));
    // One that has a seat can have its second watch.
    drop(watch(0).ok().unwrap());
    // This one had not started, so nothing is kept for it.
    drop(open.pop());
    assert!(watch(LAST).is_ok());
    // A registration that fails gives its seat back.
    let gone = WatchScope::Detail {
        session_id: "A".repeat(22),
    };
    let failed = ActiveWatch::register(state, &connections[LAST], gone);
    assert!(matches!(failed, Err(Problem::NotFound)));
    assert!(watch(LAST - 1).is_ok());
}

/// For both kinds of watch, from the connection to the revocation.
#[test]
fn a_kept_seat_waits_for_its_controller_and_holds_no_connection() {
    for (acl, op, body) in [
        (AccessList::for_local_player(), "localplayer.watch", "{}"),
        (engine(), "session.watch", r#"{"scope":"list"}"#),
    ] {
        let (rig, _events) = Rig::with(Permission::Control, acl);
        let app = &rig.service.state.app;
        let open = |n: u8| {
            let id = ControllerId::parse(&URL_SAFE_NO_PAD.encode([n; 16])).unwrap();
            app.watches().open(id, 0)
        };
        let _others: Vec<_> = (0..MAX_SOCKETS as u8 - 2)
            .map(|n| open(n).unwrap())
            .collect();
        for _ in 0..2 {
            rig.connect(async |peer| {
                peer.request(1, op, body).await;
                assert_eq!(peer.json().await["type"], "result", "{op}");
            });
            assert!(open(200).is_none(), "{op}: the seat is kept");
            let connections = app.0.lock().unwrap();
            assert!(connections.iter().all(Option::is_none), "{op}");
        }
        rig.revoke();
        assert!(
            open(200).is_some(),
            "{op}: nothing is kept after a revocation"
        );
    }
}

/// As a client that loads several large folders at once. The test sets the second in
/// which requests count, so that a slow machine changes nothing.
#[test]
fn too_many_browse_requests_are_refused_and_end_nothing() {
    use flight::Operation as Asked;
    let (rig, mut events) = Rig::new();
    let admission = rig.admission(true);
    let state: &State = &rig.service.state;
    block_on(async {
        let (client, server) = tokio::io::duplex(WIDE);
        let mut ws = server_socket(server, state, &admission).await;
        let mut peer = Peer::new(client, String::new()).await;
        let mut socket = rig.socket(&mut ws, &admission);
        let later = Instant::now() + LIMIT;
        let listed = socket.finish(job(1, later), Done::Listed(list(100)));
        assert!(listed.await.is_ok());
        let first = peer.json().await;
        let id = |name: &str| Identifier::parse(first["body"][name].as_str().unwrap()).unwrap();
        let page = Asked::Page(id("id"), id("nextCursor"));

        // This second has not ended for as long as the test runs.
        socket.browses = (later, 23);
        assert!(socket.admit(2, later, page).await.is_ok());
        assert_eq!(peer.json().await["type"], "result");
        for (id, refused) in [(3, page), (4, Asked::Browse(None))] {
            assert!(socket.admit(id, later, refused).await.is_ok());
            peer.code(id, "rate_limited").await;
        }
        assert!(events.try_recv().is_err(), "storage was never asked");
        // Nothing else is held back.
        let stop = Asked::Control(Control::Stop);
        assert!(socket.admit(5, later, stop).await.is_ok());
        assert!(events.recv().await.unwrap().is_handed(STOP));

        // In the next second it works again, and the list is still there.
        socket.browses = (Instant::now() - Duration::from_secs(1), 26);
        assert!(socket.admit(6, later, page).await.is_ok());
        assert_eq!(peer.json().await["body"]["nextCursor"], Value::Null);
        assert_eq!(socket.browses.1, 1);
    });
}

/// A client can be newer than this engine. See "Versions" in the contract.
#[test]
fn a_new_field_is_refused_in_every_message_of_a_client() {
    let examples: Value = serde_json::from_str(include_str!(
        "../../../../api/app-wire/local-player.examples.json"
    ))
    .unwrap();
    let extensions = Extensions {
        watch: false,
        commands: false,
        detail: false,
        local_wave: false,
        player: true,
    };
    let read = |frame: &Value| request(&frame.to_string(), Instant::now(), &mut 0, extensions);
    let mut seen = 0;
    for (name, group) in examples.as_object().unwrap() {
        if group["sender"] != "client" {
            continue;
        }
        for case in group["valid"].as_array().unwrap() {
            let frame = &case["frame"];
            let asks = frame["type"] == "request";
            match read(frame) {
                Ok(Frame::Request(request)) => assert!(asks && request.operation.is_ok(), "{name}"),
                Ok(Frame::Ack(..) | Frame::Close(_)) => assert!(!asks, "{name}"),
                _ => panic!("{name}: a valid example was refused"),
            }
            for place in ["", "/body"] {
                let mut changed = frame.clone();
                let Some(object) = changed.pointer_mut(place).and_then(Value::as_object_mut) else {
                    assert!(!asks, "{name}");
                    continue;
                };
                object.insert("fromTheFuture".to_owned(), json!(1));
                match read(&changed) {
                    Ok(Frame::Request(request)) => {
                        assert!(asks, "{name}");
                        assert_eq!(request.operation.err(), Some("invalid_request"), "{name}");
                    }
                    Err(CloseCode::Protocol) => assert!(!asks, "{name}"),
                    _ => panic!("{name}: a new field was accepted"),
                }
                seen += 1;
            }
        }
    }
    // Two places in each of 11 requests, one in watchAck and in watchClose.
    assert_eq!(seen, 24);
}
