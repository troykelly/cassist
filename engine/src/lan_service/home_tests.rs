use super::{home, pairing::tests::Fixture, *};
use std::net::SocketAddr;

fn address(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

/// A service on one address asks nobody: the list of cards is not even read.
#[test]
fn a_short_loss_of_the_network_ends_nothing_and_a_long_one_does() {
    let fixture = Fixture::new();
    let mut state = fixture.state();
    let (peer, own) = (address("192.168.1.7:5000"), address("192.168.1.20:8443"));
    assert!(state.admits(peer, own));
    let at_home = || home::tests::cards(&[("eth0", "192.168.1.20/24")]);
    let (tell, cards) = watch::channel(None);
    state.cards = Some(cards);
    assert!(!state.admits(peer, own));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        tell.send_replace(at_home());
        assert!(state.admits(peer, own));
        let away = state.stays_away(By::Itself, peer, own, Duration::from_millis(600));
        let mut away = std::pin::pin!(away);
        let mut ends_within = async |millis| {
            let limit = Duration::from_millis(millis);
            time::timeout(limit, away.as_mut()).await.is_ok()
        };
        assert!(!ends_within(700).await);
        for _ in 0..2 {
            tell.send_replace(home::tests::cards(&[]));
            assert!(!state.admits(peer, own), "new ones are refused at once");
            assert!(!ends_within(100).await);
            tell.send_replace(at_home());
            assert!(!ends_within(700).await);
        }
        // The same if nobody knows the network for a moment.
        tell.send_replace(None);
        assert!(!ends_within(100).await);
        tell.send_replace(at_home());
        assert!(!ends_within(700).await);
        tell.send_replace(home::tests::cards(&[("eth0", "10.0.0.2/24")]));
        assert!(!ends_within(300).await);
        // Another change that does not bring it back starts no new time.
        tell.send_replace(home::tests::cards(&[]));
        let begun = Instant::now();
        assert!(ends_within(5000).await);
        assert!(begun.elapsed() < Duration::from_millis(500));
    });
}

/// What a person removes ends at once, and only that.
#[test]
fn a_removed_network_loses_its_connections_at_once() {
    let fixture = Fixture::new();
    let mut state = fixture.state();
    let own = address("192.168.1.20:8443");
    let (vpn, neighbour) = (address("10.8.0.7:5000"), address("192.168.1.7:5000"));
    let (_tell, cards) = watch::channel(home::tests::cards(&[("eth0", "192.168.1.20/24")]));
    state.cards = Some(cards);
    assert!(!state.admits(vpn, own));
    state.note_refused(vpn, state.judge(vpn, own).unwrap_err());
    let now = ClockSample::now().unwrap().unix_seconds;
    let refused = state.refused.lock().unwrap().list(now);
    assert_eq!(refused[0].range.unwrap().to_string(), "10.8.0.0/24");

    let mut list = networks::Networks::default();
    for range in ["10.8.0.0/24", "192.168.1.0/24"] {
        list.add(range, "A phone", 7, false).unwrap();
    }
    state.added.send_replace(list.ranges());
    assert!(state.admits(vpn, own));
    let id = places::Id::default();
    let listed = Listed::new(&state, id, (vpn, own));
    assert_eq!(state.open().get(&id), Some(&(vpn, own)));
    // Only whom nothing else lets in would lose the connection.
    assert_eq!(state.would_lose(&[]), [vpn]);
    assert!(state.would_lose(&list.ranges()).is_empty());
    drop(listed);
    let listed = Listed::new(&state, id, (neighbour, own));
    assert!(state.would_lose(&[]).is_empty());
    drop(listed);
    assert!(state.open().is_empty());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let hour = Duration::from_secs(3600);
        let mut of_vpn = std::pin::pin!(state.stays_away(By::Added, vpn, own, hour));
        let mut of_neighbour = std::pin::pin!(state.stays_away(By::Added, neighbour, own, hour));
        let short = Duration::from_millis(100);
        assert!(time::timeout(short, of_vpn.as_mut()).await.is_err());
        assert!(time::timeout(short, of_neighbour.as_mut()).await.is_err());
        for id in [1, 2] {
            list.remove(id).unwrap();
        }
        state.added.send_replace(list.ranges());
        assert!(time::timeout(short, of_vpn.as_mut()).await.is_ok());
        // Its network is one of this computer too.
        assert!(time::timeout(short, of_neighbour.as_mut()).await.is_err());
    });
}

/// It was let in, and its network goes before its task begins.
#[test]
fn a_network_removed_right_after_the_look_still_ends_the_connection_at_once() {
    let fixture = Fixture::new();
    let mut state = fixture.state();
    let (vpn, own) = (address("10.8.0.7:5000"), address("192.168.1.20:8443"));
    let (_tell, cards) = watch::channel(home::tests::cards(&[("eth0", "192.168.1.20/24")]));
    state.cards = Some(cards);
    let mut list = networks::Networks::default();
    list.add("10.8.0.0/24", "", 7, false).unwrap();
    state.added.send_replace(list.ranges());
    let by = state.judge(vpn, own).unwrap();
    assert_eq!(by, By::Added);
    state.added.send_replace(Vec::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let away = state.stays_away(by, vpn, own, AWAY);
        assert!(time::timeout(Duration::from_millis(500), away)
            .await
            .is_ok());
    });
}

/// Nobody knows any more who is at home. An open connection from an added network then has as
/// long as any other, but what the owner removes still ends at once.
#[test]
fn without_a_list_of_cards_an_added_network_has_its_time_unless_it_is_removed() {
    let fixture = Fixture::new();
    let mut state = fixture.state();
    let (vpn, own) = (address("10.8.0.7:5000"), address("192.168.1.20:8443"));
    let known = || home::tests::cards(&[("eth0", "192.168.1.20/24")]);
    let (tell, cards) = watch::channel(known());
    state.cards = Some(cards);
    let mut list = networks::Networks::default();
    list.add("10.8.0.0/24", "", 7, false).unwrap();
    state.added.send_replace(list.ranges());
    let by = state.judge(vpn, own).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let ends_within = async |limit, millis| {
            let away = state.stays_away(by, vpn, own, Duration::from_millis(limit));
            let end = Duration::from_millis(millis);
            time::timeout(end, away).await.is_ok()
        };
        tell.send_replace(None);
        assert!(!state.admits(vpn, own), "new ones are refused at once");
        assert!(!ends_within(600, 200).await, "not at once");
        assert!(ends_within(600, 5000).await, "but not never");
        // The owner removes it while nothing is known.
        let hour = Duration::from_secs(3600);
        let mut away = std::pin::pin!(state.stays_away(by, vpn, own, hour));
        let short = Duration::from_millis(100);
        assert!(time::timeout(short, away.as_mut()).await.is_err());
        state.added.send_replace(Vec::new());
        assert!(time::timeout(short, away.as_mut()).await.is_ok());
    });
}
