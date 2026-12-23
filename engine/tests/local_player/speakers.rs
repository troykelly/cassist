//! The real player sends to a multicast group on the loopback interface, which
//! leaves this computer in no case. A recorder writes what arrives where the
//! stub output otherwise would. No sound card and no timing accuracy is tested.
use super::*;
use cassist_engine::{
    rtp::{Packet, MAX_DATAGRAM},
    shared_time::{Follower, Heard, RawClock, Wanted},
    speaker_stream::{Address, GROUP, PACKET_FRAMES},
};
use std::{
    net::{Ipv4Addr, UdpSocket},
    sync::{atomic::AtomicBool, Arc},
    thread::JoinHandle,
};

const MS: i64 = 1_000_000;

struct Recorder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Sequence number, timestamp and SSRC of each packet.
    headers: Arc<Mutex<Vec<(u16, u32, u32)>>>,
    /// When each of them arrived.
    arrived: Arc<Mutex<Vec<Instant>>>,
}

impl Recorder {
    fn start(address: Address, path: PathBuf) -> Self {
        let socket = UdpSocket::bind((GROUP, address.music().port())).unwrap();
        socket
            .join_multicast_v4(&GROUP, &Ipv4Addr::LOCALHOST)
            .unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        // The kernel may allow less. A busy machine then loses packets sooner.
        let _ = socket2::SockRef::from(&socket).set_recv_buffer_size(4 << 20);
        let stop = Arc::new(AtomicBool::new(false));
        let headers = Arc::new(Mutex::new(Vec::new()));
        let arrived = Arc::new(Mutex::new(Vec::new()));
        let (stopped, seen) = (Arc::clone(&stop), Arc::clone(&headers));
        let times = Arc::clone(&arrived);
        let thread = std::thread::spawn(move || {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            let mut bytes = [0; MAX_DATAGRAM + 1];
            while !stopped.load(Ordering::Relaxed) {
                let Ok((length, from)) = socket.recv_from(&mut bytes) else {
                    continue;
                };
                assert_eq!(from, address.music());
                times.lock().unwrap().push(Instant::now());
                let packet = Packet::parse(&bytes[..length]).unwrap();
                assert_eq!(packet.payload_type, 96);
                assert_eq!(packet.payload.len(), PACKET_FRAMES * 4);
                let mut audio = packet.payload.to_vec();
                for sample in audio.as_chunks_mut::<2>().0 {
                    sample.reverse();
                }
                file.write_all(&audio).unwrap();
                let header = (packet.sequence, packet.timestamp, packet.ssrc);
                seen.lock().unwrap().push(header);
            }
        });
        Self {
            stop,
            thread: Some(thread),
            headers,
            arrived,
        }
    }

    /// One stream so far, in which number and time always go on together, also
    /// where packets were left out.
    fn assert_one_stream(&self) -> Vec<(u16, u32, u32)> {
        let headers = self.headers.lock().unwrap().clone();
        for pair in headers.windows(2) {
            let ((sequence, timestamp, ssrc), next) = (pair[0], pair[1]);
            let packets = next.0.wrapping_sub(sequence);
            assert!((1..i16::MAX as u16).contains(&packets), "{pair:?}");
            let frames = u32::from(packets) * PACKET_FRAMES as u32;
            assert_eq!(next.1, timestamp.wrapping_add(frames), "{pair:?}");
            assert_eq!(next.2, ssrc);
        }
        headers
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

/// Two free ports next to each other, for this moment.
fn free_address() -> Address {
    loop {
        let music = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let Some(address) = Address::new(music.local_addr().unwrap()) else {
            continue;
        };
        if UdpSocket::bind(address.time()).is_ok() {
            return address;
        }
    }
}

fn with_speakers() -> (Fixture, Address, Recorder) {
    let mut fixture = Fixture::idle();
    let address = free_address();
    fixture.speakers = Some(address.music());
    let recorder = Recorder::start(address, fixture.path("heard"));
    fixture.start();
    (fixture, address, recorder)
}

/// Asks until there is an answer.
fn ask(follower: &mut Follower, clock: &RawClock) {
    let deadline = Instant::now() + LIMIT;
    loop {
        assert!(Instant::now() < deadline, "no answer about the time");
        follower.ask(|| clock.now()).unwrap();
        // Long enough for an answer on a busy machine. Only the latest one counts.
        let patience = Instant::now() + Duration::from_millis(500);
        while Instant::now() < patience {
            match follower.hear(|| clock.now()).unwrap() {
                Heard::Answer { .. } => return,
                Heard::Nothing => std::thread::sleep(Duration::from_millis(1)),
                Heard::Dropped => {}
            }
        }
    }
}

#[test]
fn every_sample_is_sent_once_in_one_stream_whatever_is_played() {
    let (mut fixture, address, recorder) = with_speakers();
    // Nothing is sent before anything is played, but the time is known.
    let clock = RawClock::new().unwrap();
    let mut follower = Follower::connect(address.time()).unwrap();
    ask(&mut follower, &clock);
    assert!(recorder.assert_one_stream().is_empty());

    fixture.track("album/1.flac", "30001");
    fixture.track("album/2.flac", "20000");
    let before = clock.now().unwrap();
    fixture.accept(&["play", "album"]);
    fixture.wait("the end", |fixture| fixture.status() == stopped());
    fixture.wait("all samples", |fixture| {
        fixture.runs(0).last().is_some_and(|run| run.end == 20_000)
    });
    assert_eq!(fixture.runs(0), [0..30_001, 0..20_000]);
    let headers = recorder.assert_one_stream();
    let (_, timestamp, ssrc) = headers[0];
    assert_eq!(follower.ssrc(), Some(ssrc));
    // Whenever the first packet was sent, it was half a second early.
    let due = follower.due(ssrc, timestamp, clock.now().unwrap()).unwrap();
    assert!(due.ns + due.error_ns as i64 > before as i64 + 500 * MS);

    // Later, after a while without any packet, it is still the same stream.
    fixture.wait("the stream to pause", |_| {
        let count = recorder.headers.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(200));
        recorder.headers.lock().unwrap().len() == count
    });
    let from = fixture.heard_frames();
    fixture.play_long_track();
    fixture.accept(&["pause"]);
    fixture.wait_for_silence();
    let paused = fixture.position();
    fixture.accept(&["resume"]);
    fixture.wait_for_signal();
    let runs = fixture.runs(from);
    assert_eq!((runs.len(), runs[0].start), (1, 0), "{runs:?}");
    assert!(runs[0].end >= paused * 48);
    fixture.accept(&["seek", "60000"]);
    fixture.wait("the new position", |fixture| fixture.runs(from).len() == 2);
    assert_eq!(fixture.runs(from)[1].start, 60_000 * 48);
    recorder.assert_one_stream();

    // There is no output program, and the decoder gets none of the sockets.
    assert_eq!(fixture.lines("aplay.log"), [""; 0]);
    assert!(fixture.lines("sockets").iter().all(String::is_empty));
    let (status, stderr) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success(), "{stderr}");
    assert!(fixture.children_gone());
}

#[test]
fn a_flood_of_questions_neither_stops_nor_alters_the_music() {
    let (fixture, address, recorder) = with_speakers();
    // Before any packet, or none could count as late.
    let began = Instant::now();
    let clock = RawClock::new().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flood: Vec<_> = [0, 56, 1_400]
        .map(|length| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
                let mut bytes = vec![0; length];
                if length == 56 {
                    // A true question, so that each one could cost an answer.
                    bytes[..6].copy_from_slice(b"CsTm\x01\x01");
                }
                let mut sent = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    // Also to the port of the music, which nobody reads.
                    let to: SocketAddr = [address.time(), address.music()][sent as usize % 2];
                    let _ = socket.send_to(&bytes, to);
                    sent += 1;
                }
                sent
            })
        })
        .into();
    fixture.track("track.flac", "96000");
    fixture.accept(&["play", "track.flac"]);
    fixture.wait("the end", |fixture| fixture.status() == stopped());
    fixture.wait("all samples", |fixture| {
        fixture.runs(0).last().is_some_and(|run| run.end == 96_000)
    });
    stop.store(true, Ordering::Relaxed);
    for thread in flood {
        assert!(thread.join().unwrap() > 1_000);
    }
    let runs = fixture.runs(0);
    assert_eq!((runs.len(), &runs[0]), (1, &(0..96_000)));
    recorder.assert_one_stream();
    // Whoever asks after that gets an answer again.
    let mut follower = Follower::connect(address.time()).unwrap();
    ask(&mut follower, &clock);
    // The music came in time too, not only in order. A few packets may be late
    // because this machine was busy.
    let now = clock.now().unwrap();
    let arrived = recorder.arrived.lock().unwrap().clone();
    let headers = recorder.headers.lock().unwrap().clone();
    let in_time = headers
        .iter()
        .zip(&arrived)
        .filter(|((_, timestamp, ssrc), at)| {
            let due = follower.due(*ssrc, *timestamp, now).unwrap();
            // Both clocks are the same one, read from different beginnings.
            let at = at.saturating_duration_since(began).as_nanos() as i64;
            at < due.ns + due.error_ns as i64
        });
    assert!(in_time.count() * 10 >= headers.len() * 9);
}

#[test]
fn stop_next_and_previous_discard_what_waits_and_keep_the_stream() {
    let (fixture, _, recorder) = with_speakers();
    for name in ["album/1.flac", "album/2.flac"] {
        fixture.track(name, LONG);
    }
    fixture.accept(&["play", "album"]);
    fixture.wait_for_signal();
    for (command, position) in [("next", 2), ("previous", 1)] {
        // Later than three seconds into a track, `previous` would stay there.
        fixture.accept(&["pause"]);
        let before = fixture.runs(0).len();
        fixture.accept(&[command]);
        fixture.accept(&["resume"]);
        assert_eq!(fixture.status()["queuePosition"], position);
        fixture.wait("the other track", |fixture| fixture.runs(0).len() > before);
        assert_eq!(fixture.runs(0).last().unwrap().start, 0);
    }
    // Only two seconds of silence follow, so count from before the command.
    let before = fixture.heard_frames();
    fixture.accept(&["stop"]);
    fixture.wait("silence", |fixture| {
        let heard = fixture.heard(before);
        heard
            .iter()
            .rev()
            .take_while(|frame| frame.is_none())
            .count()
            >= 48_000
    });
    assert_eq!(fixture.status(), stopped());
    recorder.assert_one_stream();
}

/// Whatever arrives there until nothing has come for a while.
fn drain(socket: &UdpSocket) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut bytes = [0; MAX_DATAGRAM + 1];
    while let Ok(length) = socket.recv(&mut bytes) {
        packets.push(bytes[..length].to_vec());
    }
    packets
}

#[test]
fn lost_music_is_sent_again_to_a_speaker_within_limits() {
    let (fixture, address, recorder) = with_speakers();
    fixture.play_long_track();
    let clock = RawClock::new().unwrap();
    let mut follower = Follower::connect(address.time()).unwrap();
    ask(&mut follower, &clock);
    let speaker = |ip: Ipv4Addr| {
        let socket = UdpSocket::bind((ip, 0)).unwrap();
        let _ = socket2::SockRef::from(&socket).set_recv_buffer_size(4 << 20);
        socket.connect(address.time()).unwrap();
        let limit = Some(Duration::from_millis(300));
        socket.set_read_timeout(limit).unwrap();
        socket
    };
    let latest = || *recorder.headers.lock().unwrap().last().unwrap();

    // Three of the last ones, twice in case this machine was held up.
    let near = speaker(Ipv4Addr::LOCALHOST);
    let deadline = Instant::now() + LIMIT;
    loop {
        assert!(Instant::now() < deadline, "nothing was sent again");
        let (sequence, timestamp, ssrc) = latest();
        let first = sequence.wrapping_sub(20);
        let wanted = Wanted {
            ssrc,
            first,
            missing: 0b1011,
        };
        near.send(&wanted.write()).unwrap();
        let packets = drain(&near);
        if packets.len() < 3 {
            // Also after a while without any question about the time.
            ask(&mut follower, &clock);
            continue;
        }
        assert_eq!(packets.len(), 3);
        for (bytes, place) in packets.iter().zip([0_u16, 1, 3]) {
            let packet = Packet::parse(bytes).unwrap();
            assert_eq!(
                (packet.sequence, packet.ssrc),
                (first.wrapping_add(place), ssrc)
            );
            let back = u32::from(20 - place) * PACKET_FRAMES as u32;
            assert_eq!(packet.timestamp, timestamp.wrapping_sub(back));
            assert_eq!(packet.payload.len(), PACKET_FRAMES * 4);
        }
        break;
    }

    // Another computer, which never asked for the time, gets nothing.
    let stranger = speaker(Ipv4Addr::new(127, 0, 0, 2));
    let (sequence, _, ssrc) = latest();
    let all = Wanted {
        ssrc,
        first: sequence.wrapping_sub(63),
        missing: u64::MAX,
    };
    stranger.send(&all.write()).unwrap();
    assert!(drain(&stranger).is_empty());

    // However much is asked for, it stays below the music itself. The music goes on.
    // Counted all the time, or a full buffer of the kernel would look like a limit.
    let from = fixture.heard_frames();
    ask(&mut follower, &clock);
    let began = Instant::now();
    let mut count = 0;
    let mut bytes = [0; MAX_DATAGRAM + 1];
    near.set_nonblocking(true).unwrap();
    while began.elapsed() < Duration::from_secs(2) {
        let (sequence, _, ssrc) = latest();
        let all = Wanted {
            ssrc,
            first: sequence.wrapping_sub(63),
            missing: u64::MAX,
        };
        let _ = near.send(&all.write());
        std::thread::sleep(Duration::from_millis(1));
        while near.recv(&mut bytes).is_ok() {
            count += 1;
        }
    }
    near.set_nonblocking(false).unwrap();
    let count = (count + drain(&near).len()) as f64;
    let most = 64.0 + 200.0 * began.elapsed().as_secs_f64();
    assert!(count > 100.0 && count <= most, "{count} of {most}");
    assert_eq!(fixture.runs(from).len(), 1);
    recorder.assert_one_stream();
}

#[test]
fn an_address_in_use_or_of_another_computer_is_refused_at_the_start() {
    let mut fixture = Fixture::idle();
    let address = free_address();
    for taken in [address.music(), address.time()] {
        let _taken = UdpSocket::bind(taken).unwrap();
        fixture.speakers = Some(address.music());
        let (status, stderr) = finish(fixture.spawn_server("default-children", DEVICE));
        assert!(!status.success());
        assert_eq!(stderr, "speakers_unavailable\n");
    }
    // This one is for documentation, so no computer has it. It is not private.
    fixture.speakers = Some("192.0.2.1:5004".parse().unwrap());
    let (status, stderr) = finish(fixture.spawn_server("default-children", DEVICE));
    assert!(!status.success());
    assert_eq!(stderr, "speakers_address_refused\n");
}

/// Real files and a real decoder, up to the network. Only the speaker is missing.
#[test]
#[ignore = "needs /usr/bin/ffmpeg with a FLAC encoder"]
fn real_ffmpeg_reaches_the_network_unchanged() {
    const REAL: &str = "/usr/bin/ffmpeg";
    let mut fixture = Fixture::idle();
    fs::remove_file(fixture.path("ffmpeg")).unwrap();
    symlink(REAL, fixture.path("ffmpeg")).unwrap();
    let address = free_address();
    fixture.speakers = Some(address.music());
    let recorder = Recorder::start(address, fixture.path("heard"));
    fixture.start();
    let run = |args: &[&str], file: &Path| {
        let mut command = Command::new(REAL);
        command.args(["-nostdin", "-loglevel", "error"]).args(args);
        let output = command.arg(file).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    let album = fixture.path("library/album");
    fs::create_dir(&album).unwrap();
    let mut expected = Vec::new();
    for seed in ["1", "2"] {
        // Two different channels, so that exchanged ones would show.
        let one = |seed: &str| {
            format!("anoisesrc=seed={seed}:amplitude=0.5:sample_rate=48000:duration=2")
        };
        let noise = format!("{}[a];{}[b];[a][b]amerge", one(seed), one("9"));
        let track = album.join(format!("{seed}.flac"));
        let format = ["-sample_fmt", "s16"];
        run(
            &[&["-f", "lavfi", "-i", &noise][..], &format].concat(),
            &track,
        );
        let plain = fixture.path("plain");
        let input = track.to_str().unwrap();
        run(&["-y", "-i", input, "-f", "s16le"], &plain);
        expected.extend(fs::read(&plain).unwrap());
    }
    fixture.accept(&["play", "album"]);
    fixture.wait("the end", |fixture| fixture.status() == stopped());
    // Silence can stand between any two samples if the decoder was late.
    let audible = |bytes: &[u8]| -> Vec<[u8; 4]> {
        let frames = bytes.as_chunks::<4>().0.iter().copied();
        frames.filter(|frame| *frame != [0; 4]).collect()
    };
    let expected = audible(&expected);
    assert!(expected.len() > 4 * 47_000);
    fixture.wait("all samples", |fixture| {
        let heard = fs::read(fixture.path("heard")).unwrap_or_default();
        audible(&heard).len() >= expected.len()
    });
    let heard = audible(&fs::read(fixture.path("heard")).unwrap());
    assert!(heard == expected, "the samples differ");
    recorder.assert_one_stream();
}
