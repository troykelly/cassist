// SPDX-License-Identifier: Apache-2.0

use cassist_engine::cast_discovery::{Change, Discovery, Error, Event, Interface, Kind, SERVICE};
use std::{net::IpAddr, num::NonZeroU32, time::Duration};

const ADDR: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1));
const OTHER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 2));

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn open(cache: &mut Discovery, i: u32) -> Interface {
    cache.open_interface(NonZeroU32::new(i).unwrap()).unwrap()
}

fn record<'a>(instance: &'a str, addresses: &'a [IpAddr], kind: Kind) -> Change<'a> {
    Change::Resolved {
        instance,
        addresses,
        port: 8009,
        kind,
        ttl: secs(10),
    }
}

fn apply(
    cache: &mut Discovery,
    interface: Interface,
    sequence: u64,
    now: u64,
    change: Change<'_>,
) -> Result<(), Error> {
    cache.apply(
        secs(now),
        Event {
            interface,
            sequence,
            observed_at: secs(now),
            service: SERVICE,
            change,
        },
    )
}

#[test]
fn a_lease_refreshes_and_replaces_in_place_then_rejoins_with_a_new_presence() {
    let mut cache = Discovery::default();
    let lan = open(&mut cache, 2);
    apply(
        &mut cache,
        lan,
        1,
        0,
        record("Synthetic", &[ADDR], Kind::Unknown),
    )
    .unwrap();
    let presence = cache.paths(secs(0)).unwrap().next().unwrap().presence();
    apply(
        &mut cache,
        lan,
        2,
        5,
        record("synthetic", &[OTHER, ADDR, OTHER], Kind::Receiver),
    )
    .unwrap();
    {
        let mut paths = cache.paths(secs(10)).unwrap();
        let path = paths.next().unwrap();
        assert_eq!(path.presence(), presence);
        assert_eq!(path.addresses(), &[ADDR, OTHER]);
        assert_eq!(path.instance(), "synthetic");
        assert_eq!(path.kind(), Kind::Receiver);
        assert_eq!(path.expires_at(), secs(15));
        assert!(paths.next().is_none());
    }
    assert!(cache.paths(secs(15)).unwrap().next().is_none());
    assert_eq!(
        apply(
            &mut cache,
            lan,
            1,
            15,
            record("Synthetic", &[ADDR], Kind::Unknown)
        ),
        Err(Error::StaleEvent)
    );
    apply(
        &mut cache,
        lan,
        3,
        15,
        record("Synthetic", &[ADDR], Kind::Unknown),
    )
    .unwrap();
    assert_ne!(
        cache.paths(secs(15)).unwrap().next().unwrap().presence(),
        presence
    );
}

#[test]
fn links_are_independent_and_a_closed_generation_cannot_touch_reopened_link() {
    let mut cache = Discovery::default();
    let wifi = open(&mut cache, 2);
    let ethernet = open(&mut cache, 3);
    let addr: IpAddr = "fe80::42".parse().unwrap();
    for (interface, kind) in [(wifi, Kind::Receiver), (ethernet, Kind::SpeakerGroup)] {
        apply(
            &mut cache,
            interface,
            1,
            0,
            record("Same label", &[addr], kind),
        )
        .unwrap();
    }
    let paths: Vec<_> = cache.paths(secs(0)).unwrap().collect();
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().any(|p| p.kind() == Kind::Receiver
        && p.endpoints().next().unwrap().to_string() == "[fe80::42%2]:8009"));
    assert!(paths.iter().any(|p| p.kind() == Kind::SpeakerGroup
        && p.endpoints().next().unwrap().to_string() == "[fe80::42%3]:8009"));
    cache.close_interface(wifi).unwrap();
    let reopened = open(&mut cache, 2);
    assert_ne!(wifi, reopened);
    assert_eq!(
        apply(
            &mut cache,
            wifi,
            2,
            0,
            record("Ghost", &[ADDR], Kind::Receiver)
        ),
        Err(Error::StaleInterface)
    );
    assert_eq!(cache.close_interface(wifi), Err(Error::StaleInterface));
    apply(
        &mut cache,
        reopened,
        1,
        0,
        record("New", &[ADDR], Kind::Unknown),
    )
    .unwrap();
    apply(
        &mut cache,
        ethernet,
        2,
        0,
        Change::Withdraw {
            instance: "sAME LABEL",
        },
    )
    .unwrap();
    assert_eq!(
        cache.paths(secs(0)).unwrap().next().unwrap().interface(),
        reopened
    );
    assert_eq!(cache.paths(secs(0)).unwrap().count(), 1);
}

#[test]
fn delayed_resolution_does_not_extend_the_ttl_or_restore_a_withdrawn_path() {
    let mut cache = Discovery::default();
    let lan = open(&mut cache, 2);
    let event = |sequence| Event {
        interface: lan,
        sequence,
        observed_at: secs(1),
        service: "_GOOGLECAST._TCP.LOCAL.",
        change: record("Synthetic", &[ADDR], Kind::Unknown),
    };
    cache.apply(secs(8), event(1)).unwrap();
    assert_eq!(
        cache.paths(secs(8)).unwrap().next().unwrap().expires_at(),
        secs(11)
    );
    apply(
        &mut cache,
        lan,
        2,
        8,
        Change::Withdraw {
            instance: "Synthetic",
        },
    )
    .unwrap();
    assert_eq!(cache.apply(secs(8), event(1)), Err(Error::StaleEvent));
    cache
        .apply(
            secs(18),
            Event {
                observed_at: secs(8),
                ..event(3)
            },
        )
        .unwrap();
    assert_eq!(cache.paths(secs(18)).unwrap().count(), 0);
    assert!(matches!(cache.paths(secs(17)), Err(Error::ClockRegression)));
}

#[test]
fn invalid_records_do_not_replace_a_live_path() {
    let mut cache = Discovery::default();
    let lan = open(&mut cache, 2);
    apply(
        &mut cache,
        lan,
        1,
        0,
        record("Synthetic", &[ADDR], Kind::Unknown),
    )
    .unwrap();
    for change in [
        record("", &[ADDR], Kind::Receiver),
        record("Synthetic", &[], Kind::Receiver),
        record(
            "Synthetic",
            &[IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)],
            Kind::Receiver,
        ),
        Change::Resolved {
            instance: "Synthetic",
            addresses: &[ADDR],
            port: 0,
            kind: Kind::Receiver,
            ttl: secs(10),
        },
        Change::Resolved {
            instance: "Synthetic",
            addresses: &[ADDR],
            port: 8009,
            kind: Kind::Receiver,
            ttl: Duration::ZERO,
        },
    ] {
        assert_eq!(
            apply(&mut cache, lan, 2, 0, change),
            Err(Error::InvalidRecord)
        );
    }
    let bad = Event {
        interface: lan,
        sequence: 2,
        observed_at: secs(0),
        service: "_googlecast._tcp.example.",
        change: Change::Withdraw {
            instance: "Synthetic",
        },
    };
    assert_eq!(cache.apply(secs(0), bad), Err(Error::UnsupportedService));
    assert_eq!(
        cache.paths(secs(0)).unwrap().next().unwrap().kind(),
        Kind::Unknown
    );
}

#[test]
fn capacity_rejects_new_paths_but_never_blocks_updates_withdrawals_or_expiry() {
    let mut cache = Discovery::default();
    let lan = open(&mut cache, 2);
    for n in 0..Discovery::MAX_PATHS as u64 {
        apply(
            &mut cache,
            lan,
            n + 1,
            0,
            record(&format!("Target {n}"), &[ADDR], Kind::Unknown),
        )
        .unwrap();
    }
    let full = Discovery::MAX_PATHS as u64;
    assert_eq!(
        apply(
            &mut cache,
            lan,
            full + 1,
            0,
            record("Extra", &[ADDR], Kind::Unknown)
        ),
        Err(Error::Capacity)
    );
    apply(
        &mut cache,
        lan,
        full + 2,
        1,
        record("Target 0", &[OTHER], Kind::Receiver),
    )
    .unwrap();
    apply(
        &mut cache,
        lan,
        full + 3,
        1,
        Change::Withdraw {
            instance: "Target 1",
        },
    )
    .unwrap();
    assert_eq!(
        apply(
            &mut cache,
            lan,
            full + 1,
            1,
            record("Extra", &[ADDR], Kind::Unknown)
        ),
        Err(Error::StaleEvent)
    );
    apply(
        &mut cache,
        lan,
        full + 4,
        1,
        record("Extra", &[ADDR], Kind::Unknown),
    )
    .unwrap();
    assert_eq!(cache.paths(secs(10)).unwrap().count(), 2);
    assert_eq!(cache.paths(secs(11)).unwrap().count(), 0);
}

#[test]
fn rejects_time_inversion_and_limits_overlarge_leases() {
    let mut cache = Discovery::default();
    let lan = open(&mut cache, 2);
    let event = |sequence, observed_at, change| Event {
        interface: lan,
        sequence,
        observed_at,
        service: SERVICE,
        change,
    };
    cache
        .apply(
            secs(2),
            event(
                1,
                secs(2),
                Change::Resolved {
                    instance: "Synthetic",
                    addresses: &[ADDR],
                    port: 1234,
                    kind: Kind::SpeakerGroup,
                    ttl: Duration::MAX,
                },
            ),
        )
        .unwrap();
    assert_eq!(
        cache.apply(
            secs(2),
            event(
                2,
                secs(1),
                Change::Withdraw {
                    instance: "Synthetic"
                }
            )
        ),
        Err(Error::StaleEvent)
    );
    assert_eq!(
        cache.apply(
            secs(2),
            event(
                2,
                secs(3),
                Change::Withdraw {
                    instance: "Synthetic"
                }
            )
        ),
        Err(Error::InvalidRecord)
    );
    let deadline = secs(2) + Discovery::MAX_TTL;
    let path = cache
        .paths(deadline - Duration::from_nanos(1))
        .unwrap()
        .next()
        .unwrap();
    assert_eq!(path.expires_at(), deadline);
    assert_eq!(path.endpoints().next().unwrap().port(), 1234);
    assert_eq!(cache.paths(deadline).unwrap().count(), 0);
}

#[test]
fn bounds_open_interfaces_and_rejects_tokens_from_another_cache() {
    let mut cache = Discovery::default();
    let mut other = Discovery::default();
    let foreign = open(&mut other, 1);
    let first = open(&mut cache, 1);
    assert_ne!(first, foreign);
    assert_eq!(
        apply(
            &mut cache,
            foreign,
            1,
            0,
            record("Foreign", &[ADDR], Kind::Unknown)
        ),
        Err(Error::StaleInterface)
    );
    for i in 2..=Discovery::MAX_INTERFACES as u32 {
        open(&mut cache, i);
    }
    let extra = NonZeroU32::new(99).unwrap();
    assert_eq!(
        cache.open_interface(NonZeroU32::MIN),
        Err(Error::AlreadyOpen)
    );
    assert_eq!(cache.open_interface(extra), Err(Error::Capacity));
    cache.close_interface(first).unwrap();
    assert!(cache.open_interface(extra).is_ok());
}

#[test]
#[ignore = "explicit synthetic ARM workload"]
fn discovery_cost_probe() {
    use std::{hint::black_box, time::Instant};

    let mut cache = Discovery::default();
    let lan = open(&mut cache, 2);
    let labels: Vec<_> = (0..Discovery::MAX_PATHS)
        .map(|i| format!("Synthetic {i}"))
        .collect();
    const ROUNDS: u64 = 2_000;
    let start = Instant::now();
    let mut sequence = 0;
    for t in 0..ROUNDS {
        for label in &labels {
            sequence += 1;
            apply(
                &mut cache,
                lan,
                sequence,
                t,
                record(label, &[OTHER, ADDR, OTHER], Kind::Unknown),
            )
            .unwrap();
        }
        assert_eq!(
            black_box(cache.paths(secs(t)).unwrap().count()),
            labels.len()
        );
    }
    assert_eq!(cache.paths(secs(ROUNDS + 9)).unwrap().count(), 0);
    println!(
        "{sequence} updates at {} paths: {:.1} ns/update, including scan and final expiry",
        labels.len(),
        start.elapsed().as_nanos() as f64 / sequence as f64
    );
}
