//! Actual pinned HTTPS staging driven in parallel with the composed RTP owner.
use super::*;
use crate::{
    broadcast_clock::ptp,
    lan_service::{
        sessions::watch::{self, Subscription, WatchScope},
        ws,
    },
    session::reservation::{Decoded, HandoffFence, SwitchGate},
    url_source::{url_wave_slot, FixedHttpsWave, HttpsTrust, Limits as UrlLimits},
};
use std::{
    net::{Ipv4Addr, TcpListener, UdpSocket},
    sync::mpsc::{self, Receiver, SyncSender},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{rustls, TlsAcceptor};

const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UrlCase {
    Accept,
    Cancel,
    CancelPartial,
    CancelStaged,
    CancelParked,
    DeadlineParked,
    ControlRevoked,
    Stale,
    WrongEntry,
    WrongSession,
    ShortGrant,
    Unreachable,
    Unsealed,
    NotFound,
    Short,
    Malformed,
    Late,
    Retire,
    ExpireAfterAccept,
}

impl UrlCase {
    fn pre_io_denial(self) -> bool {
        matches!(
            self,
            Self::Stale
                | Self::WrongEntry
                | Self::WrongSession
                | Self::ShortGrant
                | Self::Unreachable
                | Self::Unsealed
        )
    }

    /// Staged successfully, then refused while A keeps playing.
    fn rejects_staged(self) -> bool {
        matches!(
            self,
            Self::CancelStaged | Self::CancelParked | Self::DeadlineParked | Self::ControlRevoked
        )
    }

    fn accepts(self) -> bool {
        matches!(self, Self::Accept | Self::ExpireAfterAccept)
    }
}

#[test]
fn live_file_to_https_wave_preserves_rtp_and_changes_active_entry() {
    composed_service_worker(Composed::Url(UrlCase::Accept));
}

#[test]
fn stalled_partial_wave_holds_one_slot_until_cancel_and_keeps_old_rtp() {
    composed_service_worker(Composed::Url(UrlCase::CancelPartial));
}

#[test]
fn live_https_wave_switch_rejects_or_retires_at_exact_boundaries() {
    for case in [
        UrlCase::Cancel,
        UrlCase::CancelStaged,
        UrlCase::CancelParked,
        UrlCase::DeadlineParked,
        UrlCase::ControlRevoked,
        UrlCase::Stale,
        UrlCase::WrongEntry,
        UrlCase::WrongSession,
        UrlCase::ShortGrant,
        UrlCase::Unreachable,
        UrlCase::Unsealed,
        UrlCase::NotFound,
        UrlCase::Short,
        UrlCase::Malformed,
        UrlCase::Late,
        UrlCase::Retire,
        UrlCase::ExpireAfterAccept,
    ] {
        composed_service_worker(Composed::Url(case));
    }
}

#[test]
fn url_grant_is_bound_to_one_registration_not_its_alias_strings() {
    let local = Fixture::new(&wave(2, &[0; 8])).open().unwrap();
    let (_clock, _ptp, owner, _control, _render) = fixture();
    let g = 1.try_into().unwrap();
    let generations = Generations {
        source: g,
        target: g,
        graph: g,
        roster: g,
        route: g,
        clock: g,
    };
    let catalog = || SessionCatalog::new(&["target"], &["source", "url"]).unwrap();
    let register = |catalog: &SessionCatalog| {
        Registered::new(
            ["source", "target", "graph"],
            &local,
            &owner,
            (SOURCE, TAP),
            generations,
        )
        .unwrap()
        .with_url(catalog, "url")
        .unwrap()
    };
    let canonical = catalog();
    let live = register(&canonical);
    let sibling = register(&canonical);
    let foreign = register(&catalog());

    let now = ClockSample::now().unwrap();
    let mut authority = LanAuthority::start(now).unwrap();
    let acl = AccessList::new(&["target"], &["source", "url"], &["graph"], &[]).unwrap();
    let grant = authority
        .issue(now, crate::lan::Permission::Control, acl)
        .unwrap();
    let pair = authority
        .redeem(
            now,
            &grant.secret,
            &Secret::parse(&URL_SAFE_NO_PAD.encode([8; 32])).unwrap(),
        )
        .unwrap();
    let user = authority.authenticate(now, &pair.access_token).unwrap();
    let mut sessions = Sessions::new(canonical, [1; 16]).unwrap();
    sessions
        .control
        .create(0, SessionAuthority::new(pair.controller_id), now.monotonic)
        .unwrap();
    for alias in ["source", "url"] {
        sessions
            .control
            .edit(
                0,
                Edit::Enqueue {
                    source: sessions.catalog.source(alias).unwrap(),
                    before: None,
                },
                now.monotonic,
            )
            .unwrap();
    }
    let session = &sessions.control.sessions[0];
    let entry = &session.queue[1].id;
    for (issuer, accepted) in [(&live, true), (&sibling, false), (&foreign, false)] {
        let (_https, policy) = PausedHttps::new();
        let grant = issuer
            .url_grant(&session.id, policy, now.monotonic)
            .unwrap();
        let result =
            live.authorize_url_entry(&grant.registration, session, entry, &sessions, &user);
        if accepted {
            assert!(result.is_ok(), "{result:?}");
        } else {
            assert!(matches!(result, Err(Problem::InvalidState)), "{result:?}");
        }
    }
    // Even its own grant cannot name another catalog's equally spelled source.
    let registration = foreign.url.as_ref().unwrap();
    let result = foreign.authorize_url_entry(registration, session, entry, &sessions, &user);
    assert!(matches!(result, Err(Problem::InvalidState)), "{result:?}");
}

struct PausedHttps {
    listener: TcpListener,
    tls: TlsAcceptor,
}

impl PausedHttps {
    fn new() -> (Self, FixedHttpsWave) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["cutover.invalid".into()]).unwrap();
        let trust = HttpsTrust::from_der(&[cert.cert.der().as_ref()]).unwrap();
        let port = listener.local_addr().unwrap().port();
        let policy = FixedHttpsWave::new(
            &format!("https://cutover.invalid:{port}/fixture.wav"),
            Ipv4Addr::LOCALHOST.into(),
            trust,
            UrlLimits {
                open: Duration::from_secs(4),
                read: Duration::from_secs(4),
                body_bytes: 4096,
            },
        )
        .unwrap();
        #[allow(deprecated)]
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
        (
            Self {
                listener,
                tls: TlsAcceptor::from(Arc::new(config)),
            },
            policy,
        )
    }

    fn serve(
        self,
        case: UrlCase,
        reply_ready: SyncSender<()>,
        body_release: tokio::sync::oneshot::Receiver<()>,
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(WAIT, async {
                let listener = tokio::net::TcpListener::from_std(self.listener).unwrap();
                let (tcp, _) = listener.accept().await.unwrap();
                let mut tls = self.tls.accept(tcp).await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len() < 1024);
                    request.push(tls.read_u8().await.unwrap());
                }
                let request = std::str::from_utf8(&request).unwrap().to_ascii_lowercase();
                assert!(request.starts_with("get /fixture.wav http/1.1\r\n"));
                for absent in ["\r\nauthorization:", "\r\ncookie:", "\r\nrange:"] {
                    assert!(!request.contains(absent));
                }
                if case == UrlCase::NotFound {
                    reply_ready.send(()).unwrap();
                    body_release.await.unwrap();
                    tls.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .unwrap();
                    let _ = tls.shutdown().await;
                    return;
                }
                let mut body = wave(2, &(1000..1482).collect::<Vec<_>>());
                let declared = body.len();
                if case == UrlCase::Malformed {
                    body[0] = b'X';
                } else if case == UrlCase::Short {
                    body.truncate(44);
                }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\n\r\n");
                tls.write_all(response.as_bytes()).await.unwrap();
                if case == UrlCase::CancelPartial {
                    // Flush the WAV header and 48 stereo frames before signalling.
                    // This proves server progress, not how much the client decoded.
                    tls.write_all(&body[..44 + 48 * 4]).await.unwrap();
                }
                tls.flush().await.unwrap();
                reply_ready.send(()).unwrap();
                if matches!(
                    case,
                    UrlCase::Cancel | UrlCase::CancelPartial | UrlCase::Late | UrlCase::Retire
                ) {
                    // Never finish the body. The client must abandon the
                    // transfer before this fixture's independent timeout.
                    let _closed = tls.read_u8().await.unwrap_err();
                } else {
                    body_release.await.unwrap();
                    tls.write_all(&body).await.unwrap();
                    let _ = tls.shutdown().await;
                }
            })
            .await
            .expect("paused HTTPS fixture timed out");
        });
    }
}

struct ObserveUrl<'a> {
    inner: worker::FixtureSchedule,
    case: UrlCase,
    state: &'a State,
    expiry: Instant,
    deadline: Instant,
    grant_id: crate::lan::GrantId,
    watch: &'a Subscription,
    id: &'a str,
    old_entry: &'a str,
    url_entry: &'a str,
    fence: &'a Arc<HandoffFence>,
    gate: &'a SwitchGate,
    rx: &'a UdpSocket,
    raw: &'a [i16],
    reply_ready: &'a Receiver<()>,
    release: Cell<Option<tokio::sync::oneshot::Sender<()>>>,
    staged: &'a Receiver<bool>,
    observe_stage: mpsc::Sender<bool>,
    owner_took: &'a Receiver<()>,
    observe_took: mpsc::Sender<()>,
    saw_old: Cell<bool>,
    prepared: Cell<bool>,
    published: Cell<bool>,
    expired: Cell<bool>,
    rejected: Cell<bool>,
    reclaimed: Cell<bool>,
}

impl ObserveUrl<'_> {
    fn check_mapping(&self, switched: bool) {
        let sessions = self.state.sessions.as_ref().unwrap().lock().unwrap();
        let session = &sessions.control.sessions[sessions.index(self.id).unwrap()];
        let active = session.active.as_ref().unwrap();
        assert!(Arc::ptr_eq(&active.fence, self.fence));
        assert_eq!(active.start_revision, 3);
        assert_eq!(session.revision, 3 + u64::from(switched));
        assert_eq!(active.generation, if switched { "g4" } else { "g3" });
        assert_eq!(
            active.entry,
            if switched {
                self.url_entry
            } else {
                self.old_entry
            }
        );
        assert!(session
            .queue
            .iter()
            .map(|entry| entry.id.as_str())
            .eq([self.old_entry, self.url_entry]));
        assert!(matches!(sessions.receipts[0].kind, Committed::Started(3)));
        // A reader permitted both sources sees no change until the switch.
        assert_eq!(self.watch.release_fence().current(), !switched);
    }

    fn first_old_packet(&self) {
        if self.saw_old.get() {
            return;
        }
        let mut bytes = [0; 205];
        let n = match self.rx.peek_from(&mut bytes) {
            Ok((n, _)) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
            Err(e) => panic!("peek old RTP for {:?}: {e}", self.case),
        };
        assert_eq!(n, 204);
        let packet = Packet::parse(&bytes[..n]).unwrap();
        assert_eq!(packet.sequence, 65534);
        assert!(packet
            .payload
            .iter()
            .copied()
            .eq(self.raw[2..98].iter().flat_map(|s| s.to_be_bytes())));
        self.saw_old.set(true);
        self.check_mapping(false);
        if self.case.pre_io_denial() {
            return;
        }
        // The reply is still incomplete despite the actual old RTP datagram.
        self.reply_ready
            .recv_timeout(WAIT)
            .expect("HTTPS fixture ready");
        assert!(matches!(
            self.staged.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        match self.case {
            UrlCase::Cancel => assert!(self.gate.cancel()),
            UrlCase::CancelPartial => {
                // The fixture holds URL_WAVE_TEST_LOCK, so only this transfer
                // can own the single ingest slot. A second loan cannot start.
                assert!(matches!(
                    url_wave_slot().try_acquire(),
                    Err(tokio::sync::TryAcquireError::NoPermits)
                ));
                assert!(self.gate.cancel());
            }
            UrlCase::Late => return,
            UrlCase::Retire => assert!(self.fence.revoke()),
            _ => self.release.take().unwrap().send(()).unwrap(),
        }
        if self.case != UrlCase::Retire {
            let ready = self
                .staged
                .recv_timeout(WAIT)
                .expect("URL helper staged response");
            assert_eq!(
                ready,
                self.case.accepts() || self.case.rejects_staged(),
                "{:?}",
                self.case
            );
        }
        // Only the first of two packets before the boundary has been sent.
        match self.case {
            UrlCase::NotFound => self.check_mapping(false),
            UrlCase::CancelPartial => {
                // Failed staging has returned, not merely received cancellation.
                let _slot = url_wave_slot()
                    .try_acquire()
                    .expect("partial body retained");
                self.check_mapping(false);
            }
            UrlCase::CancelParked => {
                assert_eq!(url_wave_slot().available_permits(), 0);
                assert!(self.gate.cancel());
                assert!(!self.rejected.replace(true));
            }
            UrlCase::DeadlineParked => assert!(!self.rejected.replace(true)),
            UrlCase::ControlRevoked => {
                let mut authority = self.state.authority().unwrap();
                let now = ClockSample::now().unwrap();
                assert!(authority.revoke_grant(now, self.grant_id));
                assert!(!self.fence.revoked());
            }
            _ => (),
        }
    }
}

impl worker::Schedule for ObserveUrl<'_> {
    type Alarm = u64;

    fn now(&self) -> Option<u64> {
        self.inner.now()
    }
    fn sample(&self) -> Option<(Instant, u64, u64)> {
        self.inner.sample()
    }
    fn at(&self, value: u64) -> Option<u64> {
        self.inner.at(value)
    }
    fn loaned(&self) {
        self.inner.loaned();
    }
    fn completed(&self) {
        self.inner.completed();
    }

    fn seek_prepared(&self, result: Result<(), &Problem>) {
        assert!(!self.prepared.replace(true));
        let denied = self.case.pre_io_denial();
        assert_eq!(self.gate.pending(), !denied, "{:?}", self.case);
        assert!(!denied || !self.gate.cancel(), "{:?}", self.case);
        match self.case {
            UrlCase::Stale => assert!(matches!(result, Err(Problem::StaleRevision)), "{result:?}"),
            UrlCase::WrongEntry | UrlCase::Unsealed => {
                assert!(matches!(result, Err(Problem::InvalidState)), "{result:?}")
            }
            UrlCase::WrongSession | UrlCase::ShortGrant | UrlCase::Unreachable => {
                assert!(matches!(result, Err(Problem::Unavailable)), "{result:?}")
            }
            _ => assert!(result.is_ok(), "{:?}: {result:?}", self.case),
        }
    }

    fn url_stage_observer(&self) -> Option<mpsc::Sender<bool>> {
        Some(self.observe_stage.clone())
    }

    fn url_owner_took_observer(&self) -> Option<mpsc::Sender<()>> {
        Some(self.observe_took.clone())
    }

    fn before_seek_apply(&self) {
        if self.case == UrlCase::CancelStaged {
            // B is staged and canonically authorized; only the claim remains.
            assert!(self.gate.pending());
            assert!(self.gate.cancel());
        }
    }

    fn after_seek_publish(&self, result: &Result<u64, Problem>) {
        if matches!(self.case, UrlCase::CancelStaged | UrlCase::ControlRevoked) {
            if self.case == UrlCase::ControlRevoked {
                assert!(
                    matches!(result, Err(Problem::Unauthenticated)),
                    "{result:?}"
                );
            } else {
                assert!(matches!(result, Err(Problem::Unavailable)), "{result:?}");
                // The cancelled helper has found the slot empty and is now
                // waiting for this poll to settle.
                self.owner_took
                    .recv_timeout(WAIT)
                    .expect("helper must wait for the owner to settle");
            }
            self.check_mapping(false);
            // The owner took this candidate, so even a cancelled helper must
            // keep its escrow: this paced poll never frees the retained body.
            assert_eq!(url_wave_slot().available_permits(), 0);
            assert!(!self.rejected.replace(true));
            return;
        }
        assert!(self.case.accepts());
        assert!(matches!(result, Ok(4)), "{result:?}");
        assert!(!self.published.replace(true));
        self.check_mapping(true);
        // Too late to cancel: B stays selected for all remaining packets.
        assert!(!self.gate.cancel());
        assert!(self.gate.installed());
    }

    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut worker::ClockInbox,
        decoded: &mut tokio::sync::mpsc::Receiver<Decoded<'a>>,
        alarm: Self::Alarm,
    ) -> worker::Wake<'a> {
        self.first_old_packet();
        if self.rejected.get() && !self.reclaimed.replace(true) {
            // Outside the poll, with A still live and packets left to send,
            // wait for the helper's release event rather than for teardown.
            let slot = tokio::time::timeout(WAIT, url_wave_slot().acquire())
                .await
                .expect("rejected URL body retained during live playback")
                .unwrap();
            drop(slot);
            match self.case {
                // Cancellation itself woke the helper, not its deadline.
                UrlCase::CancelParked => assert!(Instant::now() < self.deadline),
                UrlCase::DeadlineParked => assert!(Instant::now() >= self.deadline),
                _ => (),
            }
            assert!(!self.gate.pending() && !self.gate.installed());
            assert!(!self.fence.revoked());
            self.check_mapping(false);
        }
        if self.case == UrlCase::ExpireAfterAccept
            && self.published.get()
            && !self.expired.replace(true)
        {
            // `after_seek_publish` precedes the first B render/send. The next
            // worker wait advances the real LAN authority to the original
            // deadline. Parent checks exactly two A packets and one B packet.
            let mut authority = self.state.authority().unwrap();
            let mut now = ClockSample::now().unwrap();
            assert!(now.monotonic < self.expiry);
            let remaining = self.expiry - now.monotonic;
            now.unix_seconds += remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
            now.monotonic = self.expiry;
            assert!(!self.fence.revoked());
            authority.maintain(now).unwrap();
            assert!(self.fence.revoked());
        }
        self.inner.wait(fence, captures, decoded, alarm).await
    }
}

#[allow(clippy::too_many_arguments)] // private fixture's exact running route and observation endpoints
pub(super) fn drive(
    case: UrlCase,
    running: composition::Running<'_, '_, impl FnMut(Datagram<'_>) -> io::Result<()>>,
    clock: &mut BroadcastClock,
    ptp: &ptp::Admission,
    inbox: worker::ClockInbox,
    runtime: &tokio::runtime::Runtime,
    admission: &ws::Admission<'_>,
    state: &State,
    id: &str,
    entry: &str,
    url_entry: &str,
    fence: &Arc<HandoffFence>,
    expiry: Instant,
    grant_id: crate::lan::GrantId,
    rx: &UdpSocket,
    raw: &[i16],
) -> (worker::End, worker::Cost) {
    let (fixture, policy) = PausedHttps::new();
    let mut fixture = Some(fixture);
    let gate = Arc::new(SwitchGate::default());
    let watch = admission
        .authorized_at(state, |user, _| {
            let controller = user
                .authorize(crate::lan::Operation::ReadEngine)?
                .controller_id;
            let scope = WatchScope::Detail {
                session_id: id.to_owned(),
            };
            Ok(watch::register(state, user, controller, scope)?.0)
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    std::thread::scope(|scope| {
        let (ready_tx, ready) = mpsc::sync_channel(1);
        let (release, body_rx) = tokio::sync::oneshot::channel();
        let server = if case.pre_io_denial() {
            None
        } else {
            let fixture = fixture.take().unwrap();
            Some(scope.spawn(move || fixture.serve(case, ready_tx, body_rx)))
        };
        let (observe_stage, staged) = mpsc::channel();
        let (observe_took, owner_took) = mpsc::channel();
        let schedule = ObserveUrl {
            inner: worker::FixtureSchedule::new(101_000_100),
            case,
            state,
            expiry,
            deadline,
            grant_id,
            watch: &watch,
            id,
            old_entry: entry,
            url_entry,
            fence,
            gate: &gate,
            rx,
            raw,
            reply_ready: &ready,
            release: Cell::new(Some(release)),
            staged: &staged,
            observe_stage,
            owner_took: &owner_took,
            observe_took,
            saw_old: Cell::new(false),
            prepared: Cell::new(false),
            published: Cell::new(false),
            expired: Cell::new(false),
            rejected: Cell::new(false),
            reclaimed: Cell::new(false),
        };
        let result = running.run_with_url(
            clock,
            ptp,
            &schedule,
            inbox,
            runtime,
            admission,
            composition::UrlIntent {
                at: composition::SeekIntent {
                    expected_revision: if case == UrlCase::Stale { 2 } else { 3 },
                    // 5,000 packets take over 4 s even from the end of a window.
                    programme: START
                        + if case == UrlCase::Unreachable {
                            48 * 5_000
                        } else {
                            96
                        },
                    frame: 97,
                    deadline,
                },
                session: if case == UrlCase::WrongSession {
                    "other-session"
                } else {
                    id
                },
                entry: if case == UrlCase::WrongEntry {
                    entry
                } else {
                    url_entry
                },
                policy,
                valid_through: if case == UrlCase::ShortGrant {
                    expiry - Duration::from_nanos(1)
                } else {
                    expiry
                },
                gate: Arc::clone(&gate),
            },
        );
        assert!(
            schedule.prepared.get() && schedule.saw_old.get(),
            "{case:?}: {result:?}"
        );
        assert_eq!(
            schedule.published.get(),
            case.accepts(),
            "{case:?}: {result:?}"
        );
        assert_eq!(
            schedule.expired.get(),
            case == UrlCase::ExpireAfterAccept,
            "{case:?}: {result:?}"
        );
        assert_eq!(
            (schedule.rejected.get(), schedule.reclaimed.get()),
            (case.rejects_staged(), case.rejects_staged()),
            "{case:?}: {result:?}"
        );
        if let Some(server) = server {
            if matches!(case, UrlCase::Late | UrlCase::Retire) {
                assert!(!staged.recv_timeout(WAIT).expect("URL cancellation result"));
            }
            server.join().unwrap();
        } else {
            assert!(
                matches!(fixture.unwrap().listener.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
                "{case:?}: denied request reached HTTPS listener"
            );
        }
        result
    })
}
