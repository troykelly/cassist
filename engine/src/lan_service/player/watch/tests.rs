use super::*;
use tokio::sync::watch::{Receiver, Sender};

struct Signal(Receiver<()>);

impl Changes for Signal {
    fn wait(&mut self) -> Work<'_, bool> {
        Box::pin(async move { self.0.changed().await.is_ok() })
    }
}

fn event() -> Event {
    Event {
        state: "playing",
        track: Some(Track {
            instance: 7,
            title: "synthetic".into(),
            duration_ms: Some(180_000),
        }),
        queue: Some(Queue {
            position: 2,
            length: 12,
            truncated: true,
        }),
        skipped: Some(Skipped {
            count: 1,
            last_title: "damaged".into(),
            last_error: "decoder_failed",
        }),
        error: None,
        volume: Some(40),
        modes: Some(Modes {
            repeat: "all",
            shuffle: true,
            applies: true,
        }),
        tags: None,
        jumps: 3,
        preparing: None,
    }
}

#[test]
fn a_snapshot_has_all_fields_of_the_contract_and_an_honest_age() {
    let now = std::time::Instant::now();
    let snapshot = Snapshot {
        sampled_at: now,
        position_ms: 90_000,
        event: event(),
    };
    let after = |nanos| now + Duration::from_nanos(nanos);
    assert_eq!(
        snapshot.json(true, after(2_000_001)),
        Some(json!({
            "state": "playing",
            "controlAllowed": true,
            "track": {"trackInstance": 7, "title": "synthetic", "positionMs": 90_000,
                "sampleAgeMs": 3, "durationMs": 180_000},
            "queue": {"position": 2, "length": 12, "truncated": true},
            "skipped": {"count": 1, "lastTitle": "damaged", "lastError": "decoder_failed"},
            "error": null,
            "volume": 40,
            "modes": {"repeat": "all", "shuffle": true, "applies": true},
        }))
    );
    let age = |nanos| Some(snapshot.json(true, after(nanos))?["track"]["sampleAgeMs"].clone());
    assert_eq!(age(0), Some(json!(0)));
    assert_eq!(age(5_000_000_000), Some(json!(5_000)));
    assert_eq!(age(5_000_000_001), None);
}

/// Titles of 255 bytes, each of which needs six in JSON.
#[test]
fn the_largest_event_stays_below_4_kib() {
    let title = "\u{1}".repeat(255);
    let mut event = event();
    event.track.as_mut().unwrap().title.clone_from(&title);
    event.track.as_mut().unwrap().instance = (1 << 53) - 1;
    event.skipped.as_mut().unwrap().last_title = title;
    event.error = Some("decoder_unavailable");
    event.volume = Some(100);
    let now = std::time::Instant::now();
    let snapshot = Snapshot {
        sampled_at: now,
        position_ms: 604_800_000,
        event,
    };
    let message = json!({
        "type": "watchEvent",
        "watchId": "A".repeat(22),
        "sequence": u32::MAX,
        "snapshot": snapshot.json(false, now).unwrap(),
    });
    let size = message.to_string().len();
    assert!((3_060..=4_096).contains(&size), "{size}");
}

#[test]
fn a_change_of_any_field_is_an_event() {
    let changes: [fn(&mut Event); 12] = [
        |event| event.state = "paused",
        |event| event.track = None,
        |event| event.track.as_mut().unwrap().instance += 1,
        |event| event.track.as_mut().unwrap().duration_ms = None,
        |event| event.queue.as_mut().unwrap().position += 1,
        |event| event.queue = None,
        |event| event.skipped.as_mut().unwrap().count += 1,
        |event| event.error = Some("internal"),
        |event| event.volume = Some(41),
        |event| event.modes.as_mut().unwrap().applies = false,
        |event| {
            event.tags = Some(Tags {
                title: None,
                artist: Some("synthetic".into()),
                album: None,
            });
        },
        |event| event.jumps += 1,
    ];
    for change in changes {
        let mut changed = event();
        change(&mut changed);
        assert!(changed != event());
    }
}

/// So many connections can have a watch.
const ALL: u8 = MAX_WATCHING as u8;

fn controller(n: u8) -> ControllerId {
    ControllerId::parse(&URL_SAFE_NO_PAD.encode([n; 16])).unwrap()
}

/// A watch that has sent its first snapshot.
fn started(watches: &Arc<Watches>, n: u8) -> Option<Place> {
    let mut place = watches.open(controller(n), 1)?;
    place.start();
    Some(place)
}

#[test]
fn all_but_one_connection_can_have_watches_and_each_has_one_seat() {
    let watches = Arc::<Watches>::default();
    let mut open: Vec<_> = (0..ALL).map(|n| started(&watches, n).unwrap()).collect();
    assert!(started(&watches, ALL).is_none());
    // Further watches of a connection need no further seat.
    let more: Vec<_> = std::iter::from_fn(|| started(&watches, 0)).collect();
    assert_eq!(more.len(), 3);
    drop(more);
    assert!(started(&watches, ALL).is_none());

    // One that never started keeps nothing.
    drop(open.pop());
    watches.end(|id, _| id == controller(ALL - 1));
    drop(watches.open(controller(ALL), 1).unwrap());
    assert!(started(&watches, ALL + 1).is_some());
}

#[test]
fn a_seat_is_kept_for_its_own_controller_for_a_while() {
    let watches = Arc::<Watches>::default();
    let mut open: Vec<_> = (0..ALL).map(|n| started(&watches, n).unwrap()).collect();
    drop(open.pop());
    // However often it starts again, it has one seat.
    for _ in 0..20 {
        assert!(started(&watches, ALL).is_none());
        drop(started(&watches, ALL - 1).unwrap());
    }
    assert_eq!(watches.lock().len(), MAX_WATCHING);
    assert!(
        watches.open(controller(ALL - 1), 2).is_none(),
        "another binding"
    );

    // An attempt that fails does not make it longer.
    let until = |watches: &Watches| watches.lock().iter().find_map(|seat| seat.until);
    let before = until(&watches);
    assert!(before.unwrap() <= Instant::now() + Duration::from_secs(5));
    drop(watches.open(controller(ALL - 1), 1).unwrap());
    assert_eq!(until(&watches), before);
    for seat in &mut *watches.lock() {
        seat.until = seat.until.map(|_| Instant::now());
    }
    drop(started(&watches, ALL).unwrap());
    assert!(
        started(&watches, ALL - 1).is_none(),
        "now it is kept for another"
    );
}

#[test]
fn nothing_is_kept_for_a_binding_that_has_ended() {
    let watches = Arc::<Watches>::default();
    let ended = |id, revision| (id, revision) == (controller(ALL - 1), 1);
    let mut open: Vec<_> = (0..ALL).map(|n| started(&watches, n).unwrap()).collect();
    // While its connection still has the watch, and later without one.
    watches.end(ended);
    assert!(started(&watches, ALL).is_none());
    drop(open.pop());
    drop(started(&watches, ALL - 1).unwrap());
    assert!(started(&watches, ALL).is_none());
    watches.end(ended);
    assert!(started(&watches, ALL).is_some());
}

#[test]
fn a_watch_is_ready_after_a_change_an_acknowledgement_and_a_second() {
    const SHORT: Duration = Duration::from_millis(50);
    let watches = Arc::<Watches>::default();
    let player = Sender::new(());
    let signal = Box::new(Signal(player.subscribe()));
    let place = watches.open(controller(0), 1).unwrap();
    let mut watch = Watch::new([0; 16], signal, (event(), true), place);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let before = Instant::now();
        watch.release(Duration::from_secs(10));
        player.send_replace(());
        // Seen, given up and remembered.
        assert!(time::timeout(SHORT, watch.ready()).await.is_err());
        watch.due = None;
        watch.ready().await;
        assert!(before.elapsed() >= EVENT_INTERVAL);
        assert!(!watch.gone);

        // Nothing is left of that change, and a new one is seen at once.
        watch.look();
        assert!(time::timeout(SHORT, watch.ready()).await.is_err());
        player.send_replace(());
        let soon = EVENT_INTERVAL / 2;
        time::timeout(soon, watch.ready()).await.unwrap();

        // The end needs neither an acknowledgement nor a second.
        watch.release(Duration::from_secs(10));
        drop(player);
        time::timeout(soon, watch.ready()).await.unwrap();
        assert!(watch.gone);
    });
}
