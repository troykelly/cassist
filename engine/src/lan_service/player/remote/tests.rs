//! Against a real player and real files, but without a socket.
use super::*;
use crate::{
    lan::ControllerId,
    lan_service::player::{
        orders::{Orders, Slot},
        Identifiers, Named as _, Stored as _, MAX_BYTES,
    },
    local_player::fixture::Fixture,
};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::time::{sleep, timeout, Instant};

const LIMIT: Duration = Duration::from_secs(20);

/// The fixture is made first, outside the runtime that the test runs in.
fn run<T: Future<Output = ()>>(test: impl FnOnce(Fixture, Connected, Arc<Orders>) -> T) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let fixture = Fixture::new();
    let player = Connected {
        player: fixture.player(),
        runtime: runtime.handle().clone(),
    };
    let test = test(fixture, player, Arc::default());
    runtime.block_on(async { timeout(LIMIT, test).await.unwrap() });
}

fn call(orders: &Arc<Orders>, slot: Slot) -> Call {
    orders.open(slot, orders.number()).ok().unwrap().into()
}

async fn until_closed(orders: &Orders, slot: Slot) {
    let deadline = Instant::now() + LIMIT / 2;
    while orders.is_open(slot) {
        assert!(Instant::now() < deadline, "{slot:?} stays open");
        sleep(Duration::from_millis(2)).await;
    }
}

async fn list(player: &dyn Player, orders: &Arc<Orders>, folder: &Entry) -> Box<dyn Listing> {
    let browsing = player.browse(folder, call(orders, Slot::Browse));
    let list = browsing.await.expect("a list");
    assert!(!orders.is_open(Slot::Browse), "closed before the result");
    list
}

/// Starts the work, but does not see it end.
async fn begin<T>(work: &mut flight::Work<'static, T>) {
    let ended = timeout(Duration::from_millis(20), work).await;
    assert!(ended.is_err(), "nothing hangs");
}

fn is_rejected(outcome: &Outcome, reason: &str) -> bool {
    matches!(outcome, Outcome::Rejected(given) if *given == reason)
}

#[test]
fn a_list_and_a_play_come_from_the_real_player() {
    run(|fixture, player, orders| async move {
        fixture.file("album/2.flac");
        fixture.file("album/10.flac");
        let player: &dyn Player = &player;
        let root = list(player, &orders, &player.root()).await;
        assert_eq!((root.len(), root.truncated()), (1, false));
        assert!(root.folder().title().is_none() && root.folder().is_folder());
        let album = &root.page(0, 64)[0];
        assert!(album.title() == Some("album") && album.is_folder());

        let inside = list(player, &orders, album).await;
        assert!(inside.folder() == *album);
        assert!(inside.held_bytes() > "2.flac10.flac".len());
        let tracks = inside.page(0, 64);
        let titles: Vec<_> = tracks.iter().map(|track| track.title().unwrap()).collect();
        assert_eq!(titles, ["2", "10"]);
        assert!(tracks.iter().all(|track| !track.is_folder()));

        for entry in [&tracks[0], album] {
            let preparing = player.prepare(entry, call(&orders, Slot::Play), false);
            let prepared = preparing.await.ok().expect("something to play");
            assert!(orders.is_open(Slot::Play), "kept until the handover");
            let (given, kept) = prepared.play(call(&orders, Slot::Command));
            assert!(orders.is_open(Slot::Play), "given back, not dropped");
            drop(kept.expect("the call of `prepare`"));
            assert!(!orders.is_open(Slot::Play));
            let outcome = given.ok().expect("taken").await;
            assert!(matches!(outcome, Outcome::Accepted));
            assert!(!orders.is_open(Slot::Command), "closed before the reply");
        }
    });
}

#[test]
fn an_error_of_storage_or_the_player_gets_the_name_of_the_contract() {
    run(|fixture, player, orders| async move {
        fixture.file("1.flac");
        let player: &dyn Player = &player;
        let track = list(player, &orders, &player.root()).await.page(0, 1);
        let pause = player.hand_over(Control::Pause, call(&orders, Slot::Command));
        assert!(is_rejected(&pause.ok().expect("taken").await, "not_active"));

        fixture.remove("1.flac");
        let play = player
            .prepare(&track[0], call(&orders, Slot::Play), false)
            .await;
        assert!(matches!(play, Err(Refusal::Rejected("not_found"))));
        assert!(!orders.is_open(Slot::Play), "closed before the result");

        fixture.end();
        let play = player
            .prepare(&track[0], call(&orders, Slot::Play), false)
            .await;
        assert!(matches!(play, Err(Refusal::Error("unavailable"))));
        let browse = player.browse(&player.root(), call(&orders, Slot::Browse));
        assert_eq!(browse.await.err(), Some("unavailable"));
        let stop = player.hand_over(Control::Stop, call(&orders, Slot::Stop));
        let Err((flight::NotTaken::Gone, call)) = stop else {
            panic!("no player takes it")
        };
        assert!(orders.is_open(Slot::Stop));
        drop(call);
        assert!(!orders.is_open(Slot::Stop));
    });
}

#[test]
fn a_watch_sees_what_the_real_player_does_and_its_end() {
    run(|fixture, player, orders| async move {
        fixture.file("synthetic.flac");
        let player: &dyn Player = &player;
        let mut changes = player.changes().unwrap();
        let first = player.snapshot().unwrap();
        assert_eq!(first.event.state, "stopped");
        assert!(player.snapshot().unwrap().event == first.event);

        let track = list(player, &orders, &player.root()).await.page(0, 1);
        let preparing = player.prepare(&track[0], call(&orders, Slot::Play), false);
        let prepared = preparing.await.ok().expect("something to play");
        let (given, _kept) = prepared.play(call(&orders, Slot::Command));
        assert!(matches!(
            given.ok().expect("taken").await,
            Outcome::Accepted
        ));
        let failed = loop {
            assert!(changes.wait().await);
            let now = player.snapshot().unwrap().event;
            if now.state == "failed" {
                break now;
            }
        };
        assert!(failed != first.event);
        assert!(failed.error.is_some());
        let track = failed.track.expect("the track that failed");
        assert_eq!(track.title, "synthetic");
        assert!(track.instance > 0 && failed.queue.is_none());

        fixture.end();
        while changes.wait().await {}
        assert!(player.snapshot().is_none() && player.changes().is_none());
    });
}

/// The list is that of `playbackError` in the schema.
#[test]
fn an_error_that_the_contract_does_not_know_is_an_internal_one() {
    let shows = |name: &'static str| {
        let event = shown(remote::Snapshot {
            sampled_at: std::time::Instant::now(),
            state: RemoteState::Failed,
            track: None,
            queue: None,
            skipped: Some(remote::SkippedView {
                count: 1,
                last_title: "synthetic".into(),
                last_error: name,
            }),
            error: Some(name),
            volume: 100,
            modes: remote::ModesView {
                repeat: "off",
                shuffle: false,
                applies: true,
            },
            tags: None,
            jumps: 0,
            preparing: None,
        })
        .event;
        (event.error.unwrap(), event.skipped.unwrap().last_error)
    };
    for name in [
        "decoder_failed",
        "decoder_unavailable",
        "output_failed",
        "output_unavailable",
        "library_io",
        "not_found",
        "path_refused",
        "permission_denied",
        "not_a_regular_file",
        "unsupported_type",
        "unsupported_kernel",
        "internal",
    ] {
        assert_eq!(shows(name), (name, name));
    }
    let unavailable = "output_unavailable";
    assert_eq!(shows("output_limits"), (unavailable, unavailable));
    for name in [
        "identity_in_use",
        "player_busy",
        "nothing_playable",
        "unheard",
    ] {
        assert_eq!(shows(name), ("internal", "internal"));
    }
}

/// The whole table at `LibraryError`, and that of the outcomes.
#[test]
fn every_error_has_its_code() {
    use LibraryError as E;
    for (error, play, browse) in [
        (E::Busy, "library_busy", "rate_limited"),
        (E::NotFound, "not_found", "not_found"),
        (E::PermissionDenied, "permission_denied", "not_found"),
        (E::NothingPlayable, "nothing_playable", "unavailable"),
        (E::NotARegularFile, "not_a_regular_file", "not_found"),
        (E::UnsupportedType, "unsupported_type", "not_found"),
        (E::UnsupportedKernel, "unsupported_kernel", "unavailable"),
        (E::Io, "library_io", "unavailable"),
    ] {
        assert!(matches!(play_refusal(error), Refusal::Rejected(name) if name == play));
        assert_eq!(browse_code(error), browse);
    }
    assert!(matches!(
        play_refusal(E::Gone),
        Refusal::Error("unavailable")
    ));
    assert_eq!(browse_code(E::Gone), "unavailable");
    for (given, reason) in [
        (remote::Outcome::NotActive, "not_active"),
        (remote::Outcome::InvalidPosition, "invalid_position"),
        (remote::Outcome::TrackChanged, "stale_track"),
    ] {
        assert!(is_rejected(&outcome(given), reason));
    }
    assert!(matches!(outcome(remote::Outcome::Done), Outcome::Accepted));
    assert!(matches!(
        outcome(remote::Outcome::Unknown),
        Outcome::Unknown
    ));
}

#[test]
fn a_command_keeps_its_place_until_the_player_answers() {
    run(|fixture, player, orders| async move {
        let player: &dyn Player = &player;
        let busy = fixture.hold();
        let pause = player.hand_over(Control::Pause, call(&orders, Slot::Command));
        let mut answer = pause.ok().expect("taken");
        begin(&mut answer).await;
        // As after `unknown`, or when the connection ends.
        drop(answer);
        sleep(Duration::from_millis(20)).await;
        assert!(orders.is_open(Slot::Command), "it could be overtaken");
        drop(busy);
        until_closed(&orders, Slot::Command).await;
    });
}

#[test]
fn a_call_that_was_given_up_keeps_its_place_until_storage_answers() {
    run(|fixture, player, orders| async move {
        fixture.file("1.flac");
        let player: &dyn Player = &player;
        let track = list(player, &orders, &player.root()).await.page(0, 1);
        let hang = fixture.hang_storage();
        let mut browsing = player.browse(&player.root(), call(&orders, Slot::Browse));
        begin(&mut browsing).await;
        let mut preparing = player.prepare(&track[0], call(&orders, Slot::Play), false);
        begin(&mut preparing).await;
        drop(browsing);
        drop(preparing);
        assert!(orders.is_open(Slot::Browse) && orders.is_open(Slot::Play));
        drop(hang);
        until_closed(&orders, Slot::Browse).await;
        until_closed(&orders, Slot::Play).await;
    });
}

/// So whoever drops it must hold no lock that dropping a `Call` takes.
#[test]
fn a_call_that_never_began_ends_where_it_is_dropped() {
    run(|fixture, player, orders| async move {
        let player: &dyn Player = &player;
        let _hang = fixture.hang_storage();
        drop(player.browse(&player.root(), call(&orders, Slot::Browse)));
        assert!(!orders.is_open(Slot::Browse));
        drop(player.prepare(&player.root(), call(&orders, Slot::Play), false));
        assert!(!orders.is_open(Slot::Play));
    });
}

#[test]
fn a_refused_play_drops_no_call() {
    run(|fixture, player, orders| async move {
        fixture.file("1.flac");
        let player: &dyn Player = &player;
        let track = list(player, &orders, &player.root()).await.page(0, 1);
        let preparing = player.prepare(&track[0], call(&orders, Slot::Play), false);
        let prepared = preparing.await.ok().expect("something to play");
        let busy = fixture.hold();
        let others: Vec<Arc<Orders>> = (0..4).map(|_| Arc::default()).collect();
        for orders in &others {
            let pause = player.hand_over(Control::Pause, call(orders, Slot::Command));
            assert!(pause.is_ok());
        }
        let (given, kept) = prepared.play(call(&orders, Slot::Command));
        assert!(orders.is_open(Slot::Play) && orders.is_open(Slot::Command));
        let Err((flight::NotTaken::Full, call)) = given else {
            panic!("the queue is full")
        };
        drop((call, kept));
        assert!(!orders.is_open(Slot::Play) && !orders.is_open(Slot::Command));
        drop(busy);
        for orders in &others {
            until_closed(orders, Slot::Command).await;
        }
    });
}

#[test]
fn entries_of_one_list_share_the_memory_of_their_path() {
    run(|fixture, player, orders| async move {
        // Four names of 200 bytes, so a path of about 800.
        let folder = ["a", "b", "c", "d"].map(|name| name.repeat(200)).join("/");
        for index in 0..64 {
            fixture.file(&format!("{folder}/{index}.flac"));
        }
        let player: &dyn Player = &player;
        let mut entry = player.root();
        for _ in 0..4 {
            entry = list(player, &orders, &entry).await.page(0, 1).remove(0);
        }
        let read = list(player, &orders, &entry).await;
        let page = read.page(0, 64);
        let ids: Vec<_> = page.iter().map(|e| e.memory().shared.unwrap().id).collect();
        assert!(ids.iter().all(|id| *id == ids[0]));
        let again = list(player, &orders, &entry).await.page(0, 1);
        assert!(again[0] == page[0]);
        assert_ne!(again[0].memory().shared.unwrap().id, ids[0]);

        // Counted for each entry, the paths alone would exceed the limit.
        let path = page[0].memory().shared.unwrap().bytes;
        let times = MAX_BYTES / (path * page.len()) + 1;
        assert!(path > 800 && times * page.len() <= 4096);
        let many: Vec<_> = (0..times).flat_map(|_| read.page(0, 64)).collect();
        let identifiers = Identifiers::default();
        let controller = ControllerId::parse(&"A".repeat(22)).unwrap();
        let (issued, _discarded) = identifiers.issue(controller, 1, many);
        let issued = issued.expect("within the limit");
        assert!(
            issued[0] == issued[64],
            "an equal entry keeps its identifier"
        );
    });
}
