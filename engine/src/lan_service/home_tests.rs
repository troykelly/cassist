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
        let away = state.stays_away(peer, own, Duration::from_millis(600));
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
        tell.send_replace(home::tests::cards(&[("eth0", "10.0.0.2/24")]));
        assert!(!ends_within(300).await);
        // Another change that does not bring it back starts no new time.
        tell.send_replace(home::tests::cards(&[]));
        let begun = Instant::now();
        assert!(ends_within(5000).await);
        assert!(begun.elapsed() < Duration::from_millis(500));
    });
}
