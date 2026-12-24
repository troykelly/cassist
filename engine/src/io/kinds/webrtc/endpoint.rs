// SPDX-License-Identifier: Apache-2.0
//! One endpoint: its sockets, its peers, and the thread that serves them.

use super::{
    clock::Now,
    crypto,
    http::{self, Reply, Request},
    sdp::{self, Role},
    settings::{may_reach, Settings},
    sound::{self, Feed, Open, Packet, Source},
};
use crate::io::{
    Control, Fact, Format, Input, InputKind, Listener, Opened, Output, OutputKind, RawTime, Reason,
    State, MAX_EVENTS,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io,
    net::{IpAddr, SocketAddr, TcpListener, UdpSocket},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};
use str0m::{
    change::SdpOffer,
    config::DtlsCert,
    crypto::{CryptoError, CryptoProvider, DtlsError},
    format::{Codec, FormatParams},
    media::{Frequency, MediaKind, MediaTime, Mid},
    net::{DatagramRecv, Protocol, Receive},
    rtp::{AbsCaptureTime, Extension},
    Candidate, Event, IceConnectionState, IceCreds, Output as Out, Rtc, RtcConfig, RtcError,
};
use tokio::{
    net::{TcpListener as AsyncTcp, UdpSocket as AsyncUdp, UnixStream},
    sync::{mpsc, oneshot, Notify, Semaphore},
    task::JoinHandle,
};

const NO_SENDER: Reason = Reason::new("no_sender");
const NO_LISTENER: Reason = Reason::new("no_listener");
/// The last one had an RSA certificate, which the DTLS library cannot check. GStreamer makes
/// itself such a one.
const RSA: Reason = Reason::new("peer_certificate_not_ecdsa");
/// The other side agreed on no key for the sound.
const NO_KEYS: Reason = Reason::new("no_srtp");
/// Too many packets for it did not leave.
const STALLED: Reason = Reason::new("listener_stalled");
/// A mistake in a library or here, which ended this one session only.
const FAILED: Reason = Reason::new("session_failed");
const CONNECTED: Reason = Reason::new("connected");
const DISCONNECTED: Reason = Reason::new("disconnected");
const CLOSED: Reason = Reason::new("closed");
const PORT: Reason = Reason::new("port_in_use");
const INTERFACE: Reason = Reason::new("no_interface");
const SYSTEM: Reason = Reason::new("system_error");

/// Open connections, one for each request.
const CONNECTIONS: usize = 256;
/// Of these, from one address, so that one computer cannot take all places. Many browsers
/// can be behind one address.
const CONNECTIONS_EACH: usize = 64;
/// Peers that have an answer, but are not connected. Each has so long for it.
const CONNECTING: usize = 64;
const CONNECT_TIME: Duration = Duration::from_secs(15);
/// Packets for one peer that have not left, 2 seconds. The peer is dropped then.
const WAITING: usize = 100;
/// Addresses from which one peer can send.
const SOURCES: usize = 32;
/// Without a packet for so long, a sender is gone, and another one may come.
const SILENT_TIME: Duration = Duration::from_secs(2);
/// How long the state says why nobody could connect.
const REFUSED_TIME: Duration = Duration::from_secs(60);
/// How long a hole waits for a packet that comes late.
const REORDER_TIME: Duration = Duration::from_millis(60);
/// Packets that are later than this are of no use to anybody.
const STALE_NS: u64 = 1_000_000_000;
/// Every second, a packet says when its sound was captured.
const STAMP_EVERY: u64 = 50;
/// Datagrams that are read before the peers get their turn.
const DATAGRAMS: usize = 64;
const MAX_DATAGRAM: usize = 2_048;

pub(super) struct Whip;
pub(super) struct Whep;

impl InputKind for Whip {
    fn open(&self, settings: &Value) -> Result<Opened<dyn Input>, Reason> {
        let settings = Settings::read(settings, None)?;
        let (mut reader, feed) = sound::input().ok_or(SYSTEM)?;
        let (control, open) = start(settings, Sound::In(feed))?;
        reader.open = Some(open);
        Ok(Opened {
            stream: Box::new(reader),
            control,
        })
    }
}

impl OutputKind for Whep {
    fn open(&self, settings: &Value, _: Format) -> Result<Opened<dyn Output>, Reason> {
        let settings = Settings::read(settings, None)?;
        let (mut sink, source) =
            sound::output(settings.bitrate, settings.delay_ms).ok_or(SYSTEM)?;
        let (control, open) = start(settings, Sound::Out(source))?;
        sink.open = Some(open);
        Ok(Opened {
            stream: Box::new(sink),
            control,
        })
    }
}

#[allow(clippy::large_enum_variant, reason = "there is one")]
enum Sound {
    In(Feed),
    Out(Source),
}

impl Sound {
    fn role(&self) -> Role {
        match self {
            Self::In(_) => Role::Whip,
            Self::Out(_) => Role::Whep,
        }
    }
}

type Sockets = (TcpListener, UdpSocket);

/// The same port for both. Fills in a port that was left open.
fn bind(settings: &mut Settings) -> Result<Sockets, Reason> {
    let reason = |error: io::Error| match error.kind() {
        io::ErrorKind::AddrInUse => PORT,
        io::ErrorKind::AddrNotAvailable => INTERFACE,
        _ => SYSTEM,
    };
    let mut tries = 0;
    let (tcp, udp) = loop {
        let tcp = TcpListener::bind(settings.address).map_err(reason)?;
        let address = tcp.local_addr().map_err(reason)?;
        match UdpSocket::bind(address) {
            Ok(udp) => {
                settings.address = address;
                break (tcp, udp);
            }
            Err(error) if settings.address.port() != 0 || tries == 16 => return Err(reason(error)),
            Err(_) => tries += 1,
        }
    };
    tcp.set_nonblocking(true).map_err(reason)?;
    udp.set_nonblocking(true).map_err(reason)?;
    // str0m takes no address that belongs to one link only.
    Candidate::host(settings.address, "udp").map_err(|_| INTERFACE)?;
    Ok((tcp, udp))
}

struct Change {
    settings: Settings,
    sockets: Option<Sockets>,
    /// Whether the peers must come again.
    anew: bool,
}

#[derive(Default)]
struct Facts {
    connections: u64,
    frames_lost: u64,
    /// On the way to listeners, as they say.
    packets_lost: u64,
    stalled: u64,
    dropped: u64,
    /// When, what, whom, and why.
    events: VecDeque<(RawTime, Reason, u64, Option<Reason>)>,
}

/// What everybody but the renderer sees.
struct Shared {
    role: Role,
    settings: Mutex<Settings>,
    state: Mutex<State>,
    listeners: Mutex<Vec<u64>>,
    facts: Mutex<Facts>,
    changes: mpsc::UnboundedSender<Change>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Each holds whole values only, so a panic elsewhere leaves nothing half done.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Control for Shared {
    fn state(&self) -> State {
        *lock(&self.state)
    }

    fn settings(&self) -> Value {
        lock(&self.settings).show(self.role.path(), self.role == Role::Whep)
    }

    fn apply(&self, settings: &Value) -> Result<(), Reason> {
        let mut now = lock(&self.settings);
        let mut new = Settings::read(settings, Some(&now))?;
        if new.address.port() == 0 && new.address.ip() == now.address.ip() {
            new.address = now.address;
        }
        // Only after this it cannot fail any more, so the old ones stay until then.
        let sockets = if new.address == now.address {
            None
        } else {
            Some(bind(&mut new)?)
        };
        // A listener need not notice another bit rate or delay.
        let sound = (new.bitrate, new.delay_ms) != (now.bitrate, now.delay_ms);
        let anew = sockets.is_some() || !sound || self.role == Role::Whip || !new.same_token(&now);
        let change = Change {
            settings: new.clone(),
            sockets,
            anew,
        };
        self.changes.send(change).map_err(|_| CLOSED)?;
        *now = new;
        Ok(())
    }

    fn listeners(&self, each: &mut dyn FnMut(Listener)) -> bool {
        for &id in lock(&self.listeners).iter() {
            // RTCP tells what arrived, never what was heard.
            each(Listener {
                id,
                heard: None,
                buffered: None,
                gaps: None,
            });
        }
        self.role == Role::Whep
    }

    fn report(&self, each: &mut dyn FnMut(Fact)) -> bool {
        let mut facts = lock(&self.facts);
        for (word, value) in [
            (Reason::new("connections"), facts.connections),
            (Reason::new("frames_lost"), facts.frames_lost),
            (Reason::new("packets_lost_by_listeners"), facts.packets_lost),
            (Reason::new("listeners_stalled"), facts.stalled),
            (Reason::new("events_dropped"), facts.dropped),
        ] {
            each(Fact::Total { word, value });
        }
        for (at, word, listener, reason) in facts.events.drain(..) {
            each(Fact::Event {
                at,
                word,
                listener: (self.role == Role::Whep).then_some(listener),
                reason,
                value: None,
            });
        }
        true
    }
}

impl Shared {
    fn note(&self, word: Reason, peer: u64, reason: Option<Reason>) {
        let mut facts = lock(&self.facts);
        if facts.events.len() == MAX_EVENTS {
            facts.events.pop_front();
            facts.dropped += 1;
        }
        facts.events.push_back((RawTime::now(), word, peer, reason));
    }
}

/// Says that it is over, also after a panic.
struct Ending(Arc<Shared>);

impl Drop for Ending {
    fn drop(&mut self) {
        lock(&self.0.listeners).clear();
        *lock(&self.0.state) = State::Ended(CLOSED);
    }
}

fn start(settings: Settings, sound: Sound) -> Result<(Arc<dyn Control>, Open), Reason> {
    start_with(settings, sound, crypto::provider())
}

fn start_with(
    mut settings: Settings,
    sound: Sound,
    provider: CryptoProvider,
) -> Result<(Arc<dyn Control>, Open), Reason> {
    let sockets = bind(&mut settings)?;
    let certificate = provider
        .dtls_provider
        .generate_certificate()
        .ok_or(SYSTEM)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| SYSTEM)?;
    let (changes, changed) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        role: sound.role(),
        settings: Mutex::new(settings.clone()),
        state: Mutex::new(State::Starting),
        listeners: Mutex::default(),
        facts: Mutex::default(),
        changes,
    });
    let ending = Ending(shared.clone());
    let closed = Arc::new(Notify::new());
    let until = closed.clone();
    let thread = std::thread::Builder::new()
        .name(format!("webrtc-{}", settings.address.port()))
        .spawn(move || {
            let shared = ending.0.clone();
            // It fails only if the system has no room for the sockets.
            let _ = runtime.block_on(async {
                let own = (certificate, Arc::new(provider));
                let endpoint = Endpoint::new(shared, settings, sockets, sound, own)?;
                endpoint.run(changed, &until).await
            });
        })
        .map_err(|_| SYSTEM)?;
    let open = Open {
        closed,
        thread: Some(thread),
    };
    Ok((shared, open))
}

struct Peer {
    /// In its URL. Nobody can guess it.
    name: String,
    tag: String,
    /// Of its ICE session.
    user: String,
    id: u64,
    rtc: Rtc,
    mid: Option<Mid>,
    connected: bool,
    gone: bool,
    /// Its work ended in a panic. Nobody touches its state any more.
    broken: bool,
    /// Why it is gone, if there is more to say than that it left.
    why: Option<Reason>,
    since: Instant,
    /// When it wants its turn.
    due: Instant,
    /// The last sound from it.
    heard: Option<Instant>,
    round_trip_ns: Option<u64>,
    sent: u64,
    /// Given to str0m, and not seen to leave.
    waiting: usize,
    /// Packets that it says it did not get.
    lost: u64,
    /// Where packets of it came from.
    sources: Vec<SocketAddr>,
}

type Asked = (Request, oneshot::Sender<Reply>);

struct Endpoint {
    shared: Arc<Shared>,
    settings: Settings,
    sound: Sound,
    certificate: DtlsCert,
    provider: Arc<CryptoProvider>,
    udp: AsyncUdp,
    /// Reads the requests.
    door: JoinHandle<()>,
    asked: mpsc::Sender<Asked>,
    questions: mpsc::Receiver<Asked>,
    peers: Vec<Peer>,
    next_id: u64,
    refused: Option<Instant>,
    /// What everybody sees now, so that a turn without a change takes no lock.
    shown: (State, Vec<u64>),
}

impl Endpoint {
    fn new(
        shared: Arc<Shared>,
        settings: Settings,
        (tcp, udp): Sockets,
        sound: Sound,
        (certificate, provider): (DtlsCert, Arc<CryptoProvider>),
    ) -> io::Result<Self> {
        let (asked, questions) = mpsc::channel(CONNECTIONS);
        Ok(Self {
            shared,
            settings,
            sound,
            certificate,
            provider,
            udp: AsyncUdp::from_std(udp)?,
            door: tokio::spawn(answer(AsyncTcp::from_std(tcp)?, asked.clone())),
            asked,
            questions,
            peers: Vec::new(),
            next_id: 0,
            refused: None,
            shown: (State::Starting, Vec::new()),
        })
    }

    async fn run(
        mut self,
        mut changed: mpsc::UnboundedReceiver<Change>,
        closed: &Notify,
    ) -> io::Result<()> {
        let mut buffer = [0; MAX_DATAGRAM];
        let ear = match &mut self.sound {
            Sound::Out(source) => source.ear.take().map(UnixStream::from_std).transpose()?,
            Sound::In(_) => None,
        };
        loop {
            let next = self.turn();
            tokio::select! {
                () = closed.notified() => break,
                Some(change) = changed.recv() => self.change(change)?,
                Some((request, reply)) = self.questions.recv() => {
                    let _ = reply.send(self.handle(&request));
                }
                received = self.udp.recv_from(&mut buffer) => {
                    // An error here is about a packet that we sent before.
                    if let Ok((length, from)) = received {
                        self.receive(&buffer[..length], from);
                    }
                    for _ in 1..DATAGRAMS {
                        let Ok((length, from)) = self.udp.try_recv_from(&mut buffer) else {
                            break;
                        };
                        self.receive(&buffer[..length], from);
                    }
                }
                () = until(next) => {}
                () = heard(ear.as_ref()) => {}
            }
        }
        self.door.abort();
        self.close_all();
        Ok(())
    }

    fn change(&mut self, change: Change) -> io::Result<()> {
        if change.anew {
            self.close_all();
        }
        if let Some((tcp, udp)) = change.sockets {
            self.door.abort();
            self.udp = AsyncUdp::from_std(udp)?;
            self.door = tokio::spawn(answer(AsyncTcp::from_std(tcp)?, self.asked.clone()));
        }
        if let Sound::Out(source) = &mut self.sound {
            source.set_bitrate(change.settings.bitrate);
            source.set_delay(change.settings.delay_ms);
        }
        self.settings = change.settings;
        Ok(())
    }

    /// Everything that is due now. Says when to come again, if anything has a time.
    fn turn(&mut self) -> Option<Instant> {
        let both = Now::read();
        let now = both.library;
        let mut packets = Vec::new();
        if let Sound::Out(source) = &mut self.sound {
            source.set_listened(self.peers.iter().any(|peer| peer.connected));
            source.encode();
            while let Some(packet) = source.ready.pop_front_if(|packet| packet.at <= both.raw) {
                if both.raw.since(packet.at) < STALE_NS {
                    packets.push(packet);
                }
            }
        }
        for index in 0..self.peers.len() {
            self.guarded(index, |endpoint| {
                for packet in &packets {
                    endpoint.send(index, packet);
                }
                let peer = &mut endpoint.peers[index];
                if peer.due <= now {
                    peer.gone |= peer.rtc.handle_input(str0m::Input::Timeout(now)).is_err();
                    endpoint.drain(index);
                }
            });
            let peer = &mut self.peers[index];
            peer.gone |= !peer.connected && now - peer.since > CONNECT_TIME;
        }
        for index in (0..self.peers.len()).rev() {
            if self.peers[index].gone {
                self.close(index);
            }
        }
        self.show(now);

        let sound = match &mut self.sound {
            Sound::Out(source) => source.next(RawTime::now()),
            Sound::In(_) => None,
        };
        let sound = sound.map(|at| Now::read().wake(at));
        let refused = self.refused.map(|at| at + REFUSED_TIME);
        self.peers
            .iter()
            .flat_map(|peer| {
                let patience = (!peer.connected).then_some(peer.since + CONNECT_TIME);
                // Only the moment at which a sender counts as silent.
                let silent = peer.heard.map(|at| at + SILENT_TIME).filter(|&at| at > now);
                [Some(peer.due), patience, silent]
            })
            .chain([sound, refused])
            .flatten()
            .min()
    }

    /// All work of a peer goes through here, so that a fault in it ends the one peer, and neither
    /// the others nor the sound.
    fn guarded(&mut self, index: usize, work: impl FnOnce(&mut Self)) {
        if self.peers[index].broken || caught(|| work(self)).is_some() {
            return;
        }
        let peer = &mut self.peers[index];
        (peer.broken, peer.gone) = (true, true);
        let id = peer.id;
        self.shared.note(DISCONNECTED, id, Some(FAILED));
        if let Sound::In(feed) = &mut self.sound {
            // With another decoder: this one may be half done.
            feed.restart();
        }
    }

    fn show(&mut self, now: Instant) {
        self.refused = self.refused.filter(|&at| now - at < REFUSED_TIME);
        let refused = self.refused.is_some();
        let nobody = |reason| State::Suspended(if refused { RSA } else { reason });
        let role = self.sound.role();
        let connected = || self.peers.iter().filter(|peer| peer.connected);
        let state = match role {
            Role::Whip if self.peers.iter().any(|peer| peer.is_heard(now)) => State::Running,
            Role::Whip => nobody(NO_SENDER),
            Role::Whep if connected().next().is_some() => State::Running,
            Role::Whep => nobody(NO_LISTENER),
        };
        if role == Role::Whep
            && !connected()
                .map(|peer| peer.id)
                .eq(self.shown.1.iter().copied())
        {
            self.shown.1 = connected().map(|peer| peer.id).collect();
            lock(&self.shared.listeners).clone_from(&self.shown.1);
        }
        if state != self.shown.0 {
            self.shown.0 = state;
            *lock(&self.shared.state) = state;
        }
    }

    fn send(&mut self, index: usize, packet: &Packet) {
        let at = Now::read().library_time(packet.at);
        let delay = MediaTime::from_millis(self.settings.delay_ms.into());
        let peer = &mut self.peers[index];
        if peer.gone {
            return;
        }
        let Some(mut writer) = peer
            .mid
            .filter(|_| peer.connected)
            .and_then(|mid| peer.rtc.writer(mid))
        else {
            return;
        };
        let Some(kind) = writer.payload_params().next().map(|kind| kind.pt()) else {
            peer.gone = true;
            return;
        };
        writer = writer.start_of_talkspurt(packet.begins || peer.sent == 0);
        if peer.sent.is_multiple_of(STAMP_EVERY) {
            // The planned time, as in the reports: the sound is due `delay` later.
            let capture_time =
                SystemTime::now() - Duration::from_nanos(RawTime::now().since(packet.at));
            writer = writer
                .playout_delay(delay, delay)
                .abs_capture_time(AbsCaptureTime {
                    capture_time,
                    clock_offset: Some(0),
                });
        }
        let time = MediaTime::new(packet.time, Frequency::FORTY_EIGHT_KHZ);
        peer.gone |= writer.write(kind, at, time, packet.bytes.clone()).is_err();
        peer.sent += 1;
        peer.waiting += 1;
        if peer.waiting > WAITING {
            (peer.gone, peer.why) = (true, Some(STALLED));
            lock(&self.shared.facts).stalled += 1;
        }
        self.drain(index);
        // str0m lets it go only when its clock moves on.
        let peer = &mut self.peers[index];
        let input = str0m::Input::Timeout(Instant::now());
        peer.gone |= peer.rtc.handle_input(input).is_err();
        self.drain(index);
    }

    fn receive(&mut self, bytes: &[u8], source: SocketAddr) {
        let Some(Ok(contents)) = caught(|| DatagramRecv::try_from(bytes)) else {
            return;
        };
        if !may_reach(self.settings.address.ip(), source.ip()) {
            return;
        }
        let input = str0m::Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source,
                destination: self.settings.address,
                contents,
            },
        );
        for index in 0..self.peers.len() {
            let sources = &self.peers[index].sources;
            let is_known = sources.contains(&source);
            if !is_known && sources.len() >= SOURCES {
                continue;
            }
            let mut accepts = false;
            self.guarded(index, |endpoint| {
                accepts = endpoint.peers[index].rtc.accepts(&input);
            });
            if accepts {
                if !is_known {
                    self.peers[index].sources.push(source);
                }
                self.guarded(index, |endpoint| {
                    #[cfg(test)]
                    assert!(!bytes.ends_with(tests::FAULT), "asked for by a test");
                    #[cfg(test)]
                    if bytes.ends_with(tests::STALL) {
                        // One can be on its way out at this moment.
                        endpoint.peers[index].waiting = WAITING + 1;
                    }
                    // Anybody can send nonsense, so no other error ends anything.
                    if let Err(error) = endpoint.peers[index].rtc.handle_input(input) {
                        endpoint.look_at(index, &error);
                    }
                    endpoint.drain(index);
                });
                return;
            }
        }
    }

    /// Must follow every change to a peer, as str0m wants it.
    fn drain(&mut self, index: usize) {
        loop {
            let peer = &mut self.peers[index];
            match peer.rtc.poll_output() {
                Err(error) => {
                    peer.gone = true;
                    self.look_at(index, &error);
                    return;
                }
                Ok(Out::Timeout(due)) => {
                    peer.due = due;
                    peer.gone |= !peer.rtc.is_alive();
                    return;
                }
                Ok(Out::Transmit(packet)) => {
                    // RTP, not RTCP (RFC 5761, section 4), and nothing of ICE or DTLS.
                    if let [128..=191, kind, ..] = packet.contents[..] {
                        if !(64..=95).contains(&(kind & 127)) {
                            peer.waiting = peer.waiting.saturating_sub(1);
                        }
                    }
                    // The only place that sends. Without room, it is lost, as in any network.
                    if may_reach(self.settings.address.ip(), packet.destination.ip()) {
                        let _ = self.udp.try_send_to(&packet.contents, packet.destination);
                    }
                }
                Ok(Out::Event(event)) => self.event(index, event),
            }
        }
    }

    /// We ask for an ECDSA certificate, and who has none sends an empty list. str0m passes on
    /// only the words of the error, so they are compared with those of the same error.
    fn look_at(&mut self, index: usize, error: &RtcError) {
        let RtcError::Dtls(DtlsError::CryptoError(CryptoError::Other(words))) = error else {
            return;
        };
        let none = dimpl::CertificateError::NoClientCertificateReceived;
        if words.ends_with(&dimpl::Error::CertificateError(none).to_string()) {
            let now = Instant::now();
            self.peers[index].gone = true;
            self.refused = Some(now);
            let id = self.peers[index].id;
            self.shared.note(DISCONNECTED, id, Some(RSA));
        }
    }

    fn event(&mut self, index: usize, event: Event) {
        let peer = &mut self.peers[index];
        match event {
            // The sound goes only to peers with keys for it.
            Event::Connected if !peer.rtc.is_connected() => {
                peer.gone = true;
                self.shared.note(DISCONNECTED, peer.id, Some(NO_KEYS));
            }
            Event::Connected => {
                peer.connected = true;
                self.shared.note(CONNECTED, peer.id, None);
                lock(&self.shared.facts).connections += 1;
                self.refused = None;
            }
            Event::Closed | Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                peer.gone = true;
            }
            Event::MediaAdded(media) if media.kind == MediaKind::Audio => {
                peer.mid = Some(media.mid);
            }
            Event::PeerStats(stats) => {
                peer.round_trip_ns = stats
                    .selected_candidate_pair
                    .and_then(|pair| pair.current_round_trip_time)
                    .map(|time| time.as_nanos() as u64);
            }
            // A sum, so an old report that comes again changes nothing. It has 24 bits, and
            // can be below zero after packets that came twice.
            Event::MediaEgressStats(stats) => {
                let lost = stats.remote.map_or(0, |remote| remote.packets_lost);
                if lost < 1 << 23 && lost > peer.lost {
                    lock(&self.shared.facts).packets_lost += lost - peer.lost;
                    peer.lost = lost;
                }
            }
            Event::MediaData(data) if Some(data.mid) == peer.mid => {
                let Sound::In(feed) = &mut self.sound else {
                    return;
                };
                if peer.heard.is_none() {
                    feed.restart();
                }
                peer.heard = Some(data.network_time);
                let arrived = Now::read().moment(data.network_time);
                feed.take(
                    data.time.rebase(Frequency::FORTY_EIGHT_KHZ).numer(),
                    &data.data,
                    arrived,
                    peer.round_trip_ns,
                );
                lock(&self.shared.facts).frames_lost = feed.lost;
            }
            _ => {}
        }
    }

    fn close(&mut self, index: usize) {
        self.guarded(index, |endpoint| {
            // Says goodbye, so that the other side does not have to find out.
            let _ = endpoint.peers[index].rtc.close();
            endpoint.drain(index);
        });
        let peer = self.peers.swap_remove(index);
        if peer.connected && !peer.broken {
            self.shared.note(DISCONNECTED, peer.id, peer.why);
        }
        let _ = caught(|| drop(peer));
    }

    fn close_all(&mut self) {
        for index in (0..self.peers.len()).rev() {
            self.close(index);
        }
    }

    fn handle(&mut self, request: &Request) -> Reply {
        let role = self.sound.role();
        let Some(rest) = request.path.strip_prefix(role.path()) else {
            return Reply::status(404);
        };
        let name = rest.strip_prefix('/').filter(|name| !name.is_empty());
        if name.is_none() && !rest.is_empty() && rest != "/" {
            return Reply::status(404);
        }
        // Before a request with a token, a browser asks without one whether it may.
        if request.method == "OPTIONS" {
            return Reply::status(200)
                .field("Accept-Post", "application/sdp")
                .field("Access-Control-Allow-Methods", "POST, PATCH, DELETE, GET")
                .field(
                    "Access-Control-Allow-Headers",
                    "Authorization, Content-Type, If-Match",
                );
        }
        let token = request.token.as_ref();
        if !token.is_some_and(|token| self.settings.admits(token.as_bytes())) {
            return Reply::status(401).field("WWW-Authenticate", "Bearer");
        }
        let Some(name) = name else {
            return match request.method.as_str() {
                "GET" | "HEAD" => Reply::status(204),
                "POST" => self.connect(request).unwrap_or_else(|reply| reply),
                _ => Reply::status(405).field("Allow", "GET, POST, OPTIONS"),
            };
        };
        let Some(index) = self.peers.iter().position(|peer| peer.name == name) else {
            return Reply::status(404);
        };
        match request.method.as_str() {
            "GET" | "HEAD" => Reply::status(204),
            "DELETE" => {
                self.close(index);
                Reply::status(200)
            }
            "PATCH" => self.trickle(index, request),
            _ => Reply::status(405).field("Allow", "GET, PATCH, DELETE, OPTIONS"),
        }
    }

    fn connect(&mut self, request: &Request) -> Result<Reply, Reply> {
        let refuse = |status| Reply::status(status);
        if !is_type(request, "application/sdp") {
            return Err(refuse(415));
        }
        let role = self.sound.role();
        let now = Instant::now();
        if role == Role::Whip && self.peers.iter().any(|peer| peer.is_heard(now)) {
            return Err(refuse(409).field("Retry-After", "5"));
        }
        if self.peers.iter().filter(|peer| !peer.connected).count() >= CONNECTING {
            return Err(refuse(503).field("Retry-After", "5"));
        }
        let user = sdp::user(&request.body).ok_or(refuse(400))?.to_owned();
        let offer = sdp::offer(&request.body, role).ok_or(refuse(422))?;
        if !offer.to_ascii_lowercase().contains(" opus/48000/2") {
            return Err(refuse(422));
        }
        let secret = || random().ok_or(refuse(503));
        let (name, tag) = (secret()?, secret()?);
        // 128 bits each, as RFC 8445, section 5.3, asks for.
        let ice = IceCreds {
            ufrag: secret()?,
            pass: secret()?,
        };
        let made = caught(|| {
            let offer = SdpOffer::from_sdp_string(&offer).map_err(|_| refuse(400))?;
            let mut rtc = configuration(self.provider.clone(), self.certificate.clone())
                .set_local_ice_credentials(ice)
                .build(now);
            let own = Candidate::host(self.settings.address, "udp").map_err(|_| refuse(503))?;
            rtc.add_local_candidate(own);
            let answer = rtc
                .sdp_api()
                .accept_offer(offer)
                .map_err(|_| refuse(422))?
                .to_sdp_string();
            Ok((rtc, answer))
        });
        let (rtc, answer) = made.unwrap_or_else(|| Err(refuse(422)))?;
        if role == Role::Whip {
            // The one before is silent, or never came.
            self.close_all();
        }
        let reply = Reply {
            status: 201,
            body: sdp::answer(&answer, &request.body, role, self.settings.bitrate),
            ..Reply::default()
        }
        .field("Content-Type", "application/sdp")
        .field("Location", &format!("{}/{name}", role.path()))
        .field("ETag", &format!("\"{tag}\""));
        self.next_id += 1;
        self.peers.push(Peer {
            name,
            tag,
            user,
            id: self.next_id,
            rtc,
            mid: None,
            connected: false,
            gone: false,
            broken: false,
            why: None,
            since: now,
            due: now,
            heard: None,
            round_trip_ns: None,
            sent: 0,
            waiting: 0,
            lost: 0,
            sources: Vec::new(),
        });
        let index = self.peers.len() - 1;
        self.guarded(index, |endpoint| endpoint.drain(index));
        Ok(reply)
    }

    /// Candidates are read and left out: see [`sdp::offer`].
    fn trickle(&self, index: usize, request: &Request) -> Reply {
        if !is_type(request, "application/trickle-ice-sdpfrag") {
            return Reply::status(415);
        }
        let peer = &self.peers[index];
        match request.if_match.as_deref().map(str::trim) {
            None => return Reply::status(428),
            Some("*") => {}
            Some(tag) if tag.trim_matches('"') == peer.tag => {}
            Some(_) => return Reply::status(412),
        }
        // Another name asks for a new ICE session, which we do not offer.
        if sdp::user(&request.body).is_some_and(|user| user != peer.user) {
            return Reply::status(422);
        }
        Reply::status(204)
    }
}

/// Of every peer.
fn configuration(provider: Arc<CryptoProvider>, certificate: DtlsCert) -> RtcConfig {
    let mut configuration = RtcConfig::new()
        .set_crypto_provider(provider)
        .set_dtls_cert(certificate)
        .set_reordering_timeout_audio(Some(REORDER_TIME))
        .set_stats_interval(Some(Duration::from_secs(1)))
        .set_rtcp_report_interval_audio(Duration::from_secs(1))
        .clear_codecs()
        .clear_extension_map()
        .set_extension(1, Extension::RtpMid)
        .set_extension(2, Extension::AbsoluteCaptureTime)
        .set_extension(3, Extension::PlayoutDelay);
    configuration.codec_config().add_config(
        111.into(),
        None,
        Codec::Opus,
        Frequency::FORTY_EIGHT_KHZ,
        Some(2),
        FormatParams {
            min_p_time: Some(10),
            stereo: Some(true),
            sprop_stereo: Some(true),
            // Our decoder does not use it, so nobody should spend bits on it.
            use_inband_fec: None,
            ..FormatParams::default()
        },
    );
    configuration
}

impl Peer {
    fn is_heard(&self, now: Instant) -> bool {
        self.heard
            .is_some_and(|at| now.saturating_duration_since(at) < SILENT_TIME)
    }
}

/// `None` after a panic. Whoever calls this must not use again what `work` had in its hands.
fn caught<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work)).ok()
}

fn is_type(request: &Request, expected: &str) -> bool {
    let content = request.content.as_deref().unwrap_or_default();
    let name = content.split(';').next().unwrap_or_default();
    name.trim().eq_ignore_ascii_case(expected)
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

/// Once the bell of the sound has rung. It is silent again after that.
async fn heard(ear: Option<&UnixStream>) {
    let Some(ear) = ear else {
        return std::future::pending().await;
    };
    loop {
        if ear.readable().await.is_err() {
            break;
        }
        match ear.try_read(&mut [0; 64]) {
            // The renderer's side is gone: that ends the endpoint anyway.
            Ok(0) => break,
            Ok(_) => return,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
    }
    std::future::pending().await
}

/// 128 bits.
fn random() -> Option<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// The addresses of all open connections.
type Doorstep = Arc<Mutex<Vec<IpAddr>>>;

struct Visit(Doorstep, IpAddr);

impl Visit {
    fn new(doorstep: &Doorstep, from: IpAddr) -> Option<Self> {
        let mut open = lock(doorstep);
        if open.iter().filter(|&&other| other == from).count() >= CONNECTIONS_EACH {
            return None;
        }
        open.push(from);
        Some(Self(doorstep.clone(), from))
    }
}

impl Drop for Visit {
    fn drop(&mut self) {
        let mut open = lock(&self.0);
        if let Some(index) = open.iter().position(|&other| other == self.1) {
            open.swap_remove(index);
        }
    }
}

async fn answer(tcp: AsyncTcp, asked: mpsc::Sender<Asked>) {
    let own = tcp.local_addr().map(|address| address.ip());
    let room = Arc::new(Semaphore::new(CONNECTIONS));
    let doorstep = Doorstep::default();
    loop {
        let Ok(place) = room.clone().acquire_owned().await else {
            return;
        };
        let (mut stream, from) = match tcp.accept().await {
            Ok(accepted) => accepted,
            Err(_) => {
                // No free descriptor, for example. That can pass.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !own.as_ref().is_ok_and(|&own| may_reach(own, from.ip())) {
            continue;
        }
        let Some(visit) = Visit::new(&doorstep, from.ip()) else {
            continue;
        };
        let asked = asked.clone();
        tokio::spawn(async move {
            let _held = (place, visit);
            let reply = match http::read(&mut stream).await {
                Ok(request) => {
                    let (sender, reply) = oneshot::channel();
                    if asked.send((request, sender)).await.is_err() {
                        return;
                    }
                    reply.await.unwrap_or_else(|_| Reply::status(503))
                }
                Err(Some(status)) => Reply::status(status),
                Err(None) => return,
            };
            let _ = http::write(&mut stream, &reply).await;
        });
    }
}

#[cfg(test)]
mod tests;
