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
        jumps: 3,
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
    let changes: [fn(&mut Event); 9] = [
        |event| event.state = "paused",
        |event| event.track = None,
        |event| event.track.as_mut().unwrap().instance += 1,
        |event| event.track.as_mut().unwrap().duration_ms = None,
        |event| event.queue.as_mut().unwrap().position += 1,
        |event| event.queue = None,
        |event| event.skipped.as_mut().unwrap().count += 1,
        |event| event.error = Some("internal"),
        |event| event.jumps += 1,
    ];
    for change in changes {
        let mut changed = event();
        change(&mut changed);
        assert!(changed != event());
    }
}

#[test]
fn watches_are_limited_for_a_controller_and_for_the_engine() {
    let controller = |n: u8| ControllerId::parse(&URL_SAFE_NO_PAD.encode([n; 16])).unwrap();
    let watches = Watches::default();
    let mut open = Vec::new();
    for n in 0..2 {
        for _ in 0..4 {
            open.push(watches.open(controller(n)).unwrap());
        }
        assert!(watches.open(controller(n)).is_none());
    }
    assert_eq!(open.len(), MAX_WATCHES);
    assert!(watches.open(controller(2)).is_none());
    // The first one, which belongs to controller 0.
    drop(open.swap_remove(0));
    assert!(watches.open(controller(1)).is_none());
    let other = watches.open(controller(2)).unwrap();
    assert!(watches.open(controller(0)).is_none());
    drop(other);
    assert!(watches.open(controller(0)).is_some());
}

#[test]
fn a_watch_is_ready_after_a_change_an_acknowledgement_and_a_second() {
    const SHORT: Duration = Duration::from_millis(50);
    let watches = Watches::default();
    let controller = ControllerId::parse(&"A".repeat(22)).unwrap();
    let player = Sender::new(());
    let signal = Box::new(Signal(player.subscribe()));
    let place = watches.open(controller).unwrap();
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
