// SPDX-License-Identifier: Apache-2.0
//! The service on every address, with a made-up list of cards. Only this computer itself
//! connects here, so who is refused is tested elsewhere.
use super::*;
use crate::cards::{Address, Card, Network, Seen};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};

fn cards(addresses: &[(&str, bool)]) -> Cards {
    let addresses = addresses.iter().map(|(address, temporary)| Address {
        address: address.parse().unwrap(),
        length: 24,
        temporary: *temporary,
        deprecated: false,
        up: 1,
    });
    let card = Card {
        index: 2,
        name: "eth0".into(),
        up: 1,
        addresses: addresses.collect(),
        networks: vec![Network {
            address: [192, 168, 1, 0].into(),
            length: 24,
        }],
        elsewhere: Vec::new(),
        closed_by: None,
        seen: Seen::Home,
    };
    Some([card].into())
}

/// Listens on every address, and gets the list of cards from the test.
fn everywhere(home: &Home, first: Cards) -> (Arc<Lan>, watch::Sender<Cards>) {
    let lan = home.lan(Source::Passed(home.held.try_clone().unwrap()), QUICK);
    let (tell, cards) = watch::channel(first);
    assert!(lan.cards.set(cards).is_ok());
    (lan, tell)
}

/// Some tests are about IPv6 addresses, and there are systems without it.
fn has_ipv6() -> bool {
    let has = Socket::new(Domain::IPV6, Type::STREAM, None).is_ok();
    if !has {
        eprintln!("not tested: this computer has no IPv6");
    }
    has
}

fn home() -> Arc<Home> {
    let mut home = Home::new();
    home.held = bind("[::]:0".parse().unwrap()).unwrap();
    Arc::new(home)
}

/// Accepts everything, as the tests look at the certificate themselves.
#[derive(Debug)]
struct Anything;

impl ServerCertVerifier for Anything {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![rustls::SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

/// The certificate at this address, and the status of a request with this `Host` and token.
fn visit(
    at: SocketAddr,
    name: &str,
    host: &str,
    token: &str,
) -> io::Result<(CertificateDer<'static>, u16)> {
    #[allow(deprecated, reason = "match the service's classical provider")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Anything))
        .with_no_client_auth();
    let name = ServerName::try_from(name.to_owned()).unwrap();
    let client = ClientConnection::new(Arc::new(config), name).unwrap();
    let socket = TcpStream::connect(at)?;
    socket.set_read_timeout(Some(LONG))?;
    let mut tls = StreamOwned::new(client, socket);
    let text = format!(
        "GET /v1/capabilities HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    tls.write_all(text.as_bytes())?;
    let mut response = String::new();
    tls.read_to_string(&mut response)?;
    let leaf = tls.conn.peer_certificates().unwrap()[0].clone();
    let status = response.split(' ').nth(1).unwrap().parse().unwrap();
    Ok((leaf, status))
}

fn names(leaf: &CertificateDer<'_>, address: &str) -> bool {
    let name = ServerName::try_from(address.to_owned()).unwrap();
    let leaf = webpki::EndEntityCert::try_from(leaf).unwrap();
    leaf.verify_is_valid_for_subject_name(&name).is_ok()
}

const NOBODY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const UNKNOWN_TOKEN: u16 = 401;
const WRONG_HOST: u16 = 400;

#[test]
fn every_address_has_its_own_certificate_and_follows_the_network() {
    if !has_ipv6() {
        return;
    }
    let home = home();
    let port = home.address().port();
    block_on(async {
        let first = cards(&[("192.168.1.20", false), ("2001:db8::9", true)]);
        let (lan, tell) = everywhere(&home, first);
        with_running(&lan, async {
            until_running(&lan).await;
            let origin = format!("https://192.168.1.20:{port}");
            // A browser is sent to the same address.
            let browser = seen(&lan.pair_browser(Permission::Control, false));
            assert_eq!(browser["lan"]["pairbrowser"]["address"], origin);
            let code = seen(&lan.pair(Permission::Control));
            assert_eq!(code["lan"]["pair"]["address"], origin);
            assert_eq!(decoded(&code)["origin"], origin);
            assert_eq!(lan.report().unwrap().address.unwrap(), origin);

            let v4 = SocketAddr::from(([127, 0, 0, 1], port));
            let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
            let hosts = [
                (format!("127.0.0.1:{port}"), UNKNOWN_TOKEN),
                (format!("192.168.1.20:{port}"), UNKNOWN_TOKEN),
                (format!("[2001:db8::9]:{port}"), UNKNOWN_TOKEN),
                (format!("[2001:DB8::9]:{port}"), WRONG_HOST),
                (format!("[2001:db8:0::9]:{port}"), WRONG_HOST),
                (format!("[fe80::1]:{port}"), WRONG_HOST),
                (format!("192.168.1.21:{port}"), WRONG_HOST),
                ("192.168.1.20".to_owned(), WRONG_HOST),
                (format!("[::]:{port}"), WRONG_HOST),
                (format!("[::ffff:192.168.1.20]:{port}"), WRONG_HOST),
            ];
            aside(move || {
                for (host, expected) in hosts {
                    let (leaf, status) = visit(v4, "127.0.0.1", &host, NOBODY).unwrap();
                    assert_eq!(status, expected, "{host}");
                    assert!(names(&leaf, "127.0.0.1"));
                    assert!(!names(&leaf, "::1") && !names(&leaf, "192.168.1.20"));
                }
                let (leaf, status) = visit(v6, "::1", &format!("[::1]:{port}"), NOBODY).unwrap();
                assert_eq!(status, UNKNOWN_TOKEN);
                assert!(names(&leaf, "::1") && !names(&leaf, "127.0.0.1"));
                // Any other name ends the handshake.
                let host = format!("127.0.0.1:{port}");
                assert!(visit(v4, "other.example.com", &host, NOBODY).is_err());
            })
            .await;

            let before = service(&lan);
            let leaf = |lan: &Lan, address: &str| {
                let shown = service(lan).shown();
                let address: IpAddr = address.parse().unwrap();
                shown.into_iter().find(|(own, _)| *own == address)
            };
            let kept = leaf(&lan, "192.168.1.20");
            // One address goes, another comes. The one for new devices stays.
            tell.send_replace(cards(&[("10.0.0.7", false), ("192.168.1.20", false)]));
            until("the new address", || leaf(&lan, "10.0.0.7").is_some()).await;
            assert!(leaf(&lan, "2001:db8::9").is_none());
            assert_eq!(leaf(&lan, "192.168.1.20"), kept);
            assert_eq!(lan.report().unwrap().address.unwrap(), origin);
            // Also after a short time without any network.
            tell.send_replace(cards(&[]));
            until("no address", || lan.report().unwrap().address.is_none()).await;
            tell.send_replace(cards(&[("10.0.0.7", false), ("192.168.1.20", false)]));
            until("the address from before", || {
                lan.report().unwrap().address.as_deref() == Some(&*origin)
            })
            .await;
            assert_eq!(leaf(&lan, "192.168.1.20"), kept);
            // Until it goes for good.
            tell.send_replace(cards(&[("10.0.0.7", false)]));
            let moved = format!("https://10.0.0.7:{port}");
            until("another one for new devices", || {
                lan.report().unwrap().address.as_deref() == Some(&*moved)
            })
            .await;
            assert_eq!(
                decoded(&seen(&lan.pair(Permission::Control)))["origin"],
                moved
            );
            // Without a private address, nobody new can be paired, and the rest goes on.
            tell.send_replace(cards(&[("2001:db8::9", false)]));
            until("no address for new devices", || {
                lan.report().unwrap().address.is_none()
            })
            .await;
            assert_eq!(
                seen(&lan.pair(Permission::Control)),
                json!({"error": "no_home_network"})
            );
            assert_eq!(state(&lan), "running");
            assert!(
                Arc::ptr_eq(&before, &service(&lan)),
                "it was never restarted"
            );
            // It comes back with the certificate that it had.
            tell.send_replace(cards(&[("192.168.1.20", false)]));
            until("the first address", || leaf(&lan, "192.168.1.20").is_some()).await;
            assert_eq!(leaf(&lan, "192.168.1.20"), kept);
        })
        .await;
    });
}

#[test]
fn a_restart_shows_the_same_certificates_and_forgets_temporary_ones() {
    if !has_ipv6() {
        return;
    }
    let home = home();
    block_on(async {
        let mut shown = Vec::new();
        for _ in 0..2 {
            let list = cards(&[("192.168.1.20", false), ("2001:db8::9", true)]);
            let (lan, _tell) = everywhere(&home, list);
            with_running(&lan, async {
                until_running(&lan).await;
                until("a visit", || service(&lan).shown().len() == 4).await;
                shown.push(service(&lan).shown());
            })
            .await;
        }
        let of = |shown: &[(IpAddr, CertificateDer<'static>)], address: &str| {
            let address: IpAddr = address.parse().unwrap();
            let mut shown = shown.iter();
            shown.find(|(own, _)| *own == address).unwrap().1.clone()
        };
        for address in ["127.0.0.1", "::1", "192.168.1.20"] {
            assert_eq!(of(&shown[0], address), of(&shown[1], address), "{address}");
        }
        assert_ne!(of(&shown[0], "2001:db8::9"), of(&shown[1], "2001:db8::9"));
    });
}

/// From a player that listened on one address.
#[test]
fn a_paired_device_stays_paired_when_the_service_opens_all_addresses() {
    let one = Arc::new(Home::new());
    let port = one.address().port();
    let token = block_on(async {
        let lan = one.lan(one.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            paired_device(&one, &lan, Permission::Control).await
        })
        .await
    });
    let mut one = Arc::into_inner(one).expect("nobody else has it");
    let certificate = fs::read(one.path("identity/certificate.der")).unwrap();
    // Closes the old one first.
    one.held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    one.held = bind(SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port)).unwrap();
    block_on(async {
        let (lan, tell) = everywhere(&one, cards(&[("192.168.1.20", false)]));
        with_running(&lan, async {
            until_running(&lan).await;
            let shown = service(&lan).shown();
            let old = shown.iter().find(|(address, _)| address.is_ipv4()).unwrap();
            assert_eq!(
                old.1.as_ref(),
                certificate,
                "the same certificate as before"
            );
            let at = SocketAddr::from(([127, 0, 0, 1], port));
            let host = format!("127.0.0.1:{port}");
            let visited = aside(move || visit(at, "127.0.0.1", &host, &token)).await;
            assert_eq!(visited.unwrap().1, 200);
            // The code from before named 127.0.0.1, which is only for this computer now.
            assert_eq!(health(&lan), json!(["address_changed"]));
            // It moves again while nothing can be saved. That is said once, however often the
            // save is tried again.
            let said = || {
                let lines = one.said.lines();
                lines.iter().filter(|line| *line == ADDRESS_CHANGED).count()
            };
            let before = said();
            fs::create_dir(one.path("identity/new.tmp")).unwrap();
            tell.send_replace(cards(&[("10.0.0.7", false)]));
            let moved = format!("https://10.0.0.7:{port}");
            until("the new address", || {
                lan.report().unwrap().address.as_deref() == Some(&*moved)
            })
            .await;
            sleep(QUICK.look_again * 10).await;
            assert_eq!(said(), before + 1);
            fs::remove_dir(one.path("identity/new.tmp")).unwrap();
            let is_saved = || one.path("identity/addresses.der").exists();
            until("the save", || is_saved() && !*lan.unsaved.borrow()).await;
            assert_eq!(said(), before + 1);
            assert_eq!(numbers(&lan), [1]);
        })
        .await;
    });
}

/// With the real list of cards.
#[test]
fn this_computer_gets_in_by_what_the_kernel_says() {
    let home = home();
    let port = home.address().port();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            assert!(lan.cards().borrow().is_some());
            let at = SocketAddr::from(([127, 0, 0, 1], port));
            let host = format!("127.0.0.1:{port}");
            let visited = aside(move || visit(at, "127.0.0.1", &host, NOBODY)).await;
            assert_eq!(visited.unwrap().1, UNKNOWN_TOKEN);
        })
        .await;
    });
}

/// Whenever an address is in the list, the service answers there.
#[test]
fn an_address_is_announced_only_while_it_answers() {
    if !has_ipv6() {
        return;
    }
    let home = home();
    block_on(async {
        let (lan, tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        let mut told = lan.reachable();
        assert!(told.borrow().is_empty());
        with_running(&lan, async {
            for own in [
                &[("192.168.1.20", false)][..],
                &[("192.168.1.20", false), ("10.0.0.7", false)],
                &[("10.0.0.7", false), ("2001:db8::9", true)],
                &[],
                &[("192.168.1.20", false)],
            ] {
                tell.send_replace(cards(own));
                loop {
                    let list = told.borrow_and_update().clone();
                    if !list.is_empty() {
                        let shown = service(&lan).shown();
                        let is_shown =
                            |one: &Reachable| shown.iter().any(|(at, _)| *at == one.address);
                        assert!(list.iter().all(is_shown), "{list:?}");
                    }
                    let list: Vec<_> = list.iter().map(|one| one.address.to_string()).collect();
                    if own.iter().map(|(address, _)| *address).eq(list) {
                        break;
                    }
                    timeout(LONG, told.changed()).await.unwrap().unwrap();
                }
            }
        })
        .await;
        assert!(told.borrow().is_empty(), "nothing runs any more");
    });
}

#[test]
fn added_networks_are_saved_before_they_count() {
    let home = home();
    block_on(async {
        for round in 0..2 {
            let (lan, _tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
            let add = async |range: &'static str| {
                let add = |list: &mut Networks| list.add(range, "A phone", 7, false);
                lan.change_networks(add).await
            };
            assert_eq!(add("10.8.0.0/24").await, Err(NetworkError::Unavailable));
            with_running(&lan, async {
                until_running(&lan).await;
                let changed = add("10.8.0.0/24").await.unwrap().has_changed;
                assert_eq!(changed, round == 0, "it is known after a restart");
                let public = add("203.0.113.0/24").await;
                let refused = NetworkError::Refused(networks::Error::NeverAllowed);
                assert_eq!(public, Err(refused));
                if round == 0 {
                    return;
                }
                // A folder in the way, as if the disk refused.
                fs::create_dir(home.path("identity/new.tmp")).unwrap();
                assert_eq!(add("10.9.0.0/24").await, Err(NetworkError::NotSaved));
                fs::remove_dir(home.path("identity/new.tmp")).unwrap();
                assert!(add("10.9.0.0/24").await.unwrap().has_changed);
            })
            .await;
        }
        // A damaged list lets nobody in, and keeps nothing from starting.
        fs::write(home.path("identity/networks.json"), "{}").unwrap();
        let (lan, _tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        with_running(&lan, until_running(&lan)).await;
        assert!(lock(&lan.networks).as_ref().unwrap().all().is_empty());
        // One that is only out of reach is never written over.
        let path = home.path("identity/networks.json");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let (lan, _tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        with_running(&lan, async {
            until_running(&lan).await;
            let add = |list: &mut Networks| list.add("10.8.0.0/24", "", 7, false);
            let refused = lan.change_networks(add).await;
            assert_eq!(refused, Err(NetworkError::Unavailable));
        })
        .await;
    });
    assert!(home.said.lines().contains(&NETWORKS_LOST.to_owned()));
}

/// The service itself refuses, and ends what was open. Two addresses of one computer are
/// enough: the sender is neither loopback, nor the address that it calls, nor in the made-up
/// list of cards. `bin/check-network-cards` runs it.
#[test]
#[ignore = "needs a network namespace, and the right to change it"]
fn the_service_resets_strangers_and_ends_open_connections() {
    shell("ip link set lo up; for at in 192.168.6.1 10.6.6.6; do ip addr add $at/32 dev lo; done");
    let home = home();
    let port = home.address().port();
    let connect = move || {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        socket
            .bind(&SocketAddr::from(([10, 6, 6, 6], 0)).into())
            .unwrap();
        socket
            .connect(&SocketAddr::from(([192, 168, 6, 1], port)).into())
            .unwrap();
        TcpStream::from(socket)
    };
    // Whether it has ended within this time.
    let ends_within = |mut socket: TcpStream, millis| {
        let limit = Duration::from_millis(millis);
        socket.set_read_timeout(Some(limit)).unwrap();
        let is_over = match socket.read(&mut [0]) {
            Ok(read) => read == 0,
            Err(error) => error.kind() == io::ErrorKind::ConnectionReset,
        };
        (socket, is_over)
    };
    block_on(async {
        let (lan, _tell) = everywhere(&home, cards(&[("192.168.6.1", false)]));
        with_running(&lan, async {
            until_running(&lan).await;
            let (_, is_over) = aside(move || ends_within(connect(), 2000)).await;
            assert!(is_over, "a stranger");
            assert_eq!(service(&lan).refused_senders()[0].count, 1);
            let add = |list: &mut Networks| list.add("10.6.6.0/24", "", 7, false);
            let id = lan.change_networks(add).await.unwrap().id.unwrap();
            // It says nothing, for which it has 5 seconds.
            let (open, is_over) = aside(move || ends_within(connect(), 300)).await;
            assert!(!is_over, "its network was added");
            lan.change_networks(|list| list.remove(id)).await.unwrap();
            let (_, is_over) = aside(move || ends_within(open, 1500)).await;
            assert!(is_over, "its network was removed");
        })
        .await;
    });
}

/// The clock can jump, or read as never set, between the first certificate and the others.
#[test]
fn a_renewal_goes_by_the_time_that_was_watched_and_not_by_a_new_look() {
    const DAY: u64 = 24 * 60 * 60;
    let home = home();
    let timing = Timing {
        settled: LONG * 100,
        ..QUICK
    };
    block_on(async {
        let lan = home.lan(Source::Passed(home.held.try_clone().unwrap()), timing);
        let (_tell, first) = watch::channel(cards(&[("192.168.1.20", false)]));
        assert!(lan.cards.set(first).is_ok());
        with_running(&lan, async {
            until_running(&lan).await;
            until("all addresses", || service(&lan).shown().len() >= 2).await;
            let folder = match &*lan.lock() {
                Phase::Running(running) => Arc::clone(&running.folder),
                _ => panic!("not running"),
            };
            // The clock of this test says something else.
            let watched = clock::system_clock().unwrap() + 700 * DAY;
            let running = service(&lan);
            lan.certify_all(&running, &folder, Some(watched))
                .await
                .unwrap();
            for (address, leaf) in running.shown() {
                let (_, leaf) = x509_parser::parse_x509_certificate(&leaf).unwrap();
                let from = u64::try_from(leaf.validity().not_before.timestamp()).unwrap();
                assert!(from.abs_diff(watched) <= 8 * DAY, "{address}");
            }
        })
        .await;
    });
}

/// No change of the cards comes to help, and a day later the new ones would look saved.
#[test]
fn a_renewal_that_could_not_be_saved_is_saved_later() {
    let home = home();
    block_on(async {
        let (lan, _tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        with_running(&lan, async {
            until_running(&lan).await;
            let path = home.path("identity/addresses.der");
            until("the first save", || path.exists() && !*lan.unsaved.borrow()).await;
            let folder = match &*lan.lock() {
                Phase::Running(running) => Arc::clone(&running.folder),
                _ => panic!("not running"),
            };
            fs::remove_file(&path).unwrap();
            fs::create_dir(home.path("identity/new.tmp")).unwrap();
            let running = service(&lan);
            let now = clock::system_clock();
            let renewed = lan.certify_all(&running, &folder, now).await;
            assert!(renewed.is_err());
            drop(running);
            assert!(!path.exists());
            fs::remove_dir(home.path("identity/new.tmp")).unwrap();
            until("the save", || path.exists() && !*lan.unsaved.borrow()).await;
        })
        .await;
    });
}

/// The address stays the same, and only its kind changes.
#[test]
fn an_address_that_stops_being_temporary_is_stored_and_the_other_way_round() {
    if !has_ipv6() {
        return;
    }
    let home = home();
    let path = home.path("identity/addresses.der");
    block_on(async {
        let both = |temporary| cards(&[("192.168.1.20", false), ("2001:db8::9", temporary)]);
        let (lan, tell) = everywhere(&home, both(true));
        with_running(&lan, async {
            until_running(&lan).await;
            until("the first save", || !*lan.unsaved.borrow()).await;
            let own: IpAddr = "2001:db8::9".parse().unwrap();
            let shown = service(&lan).shown();
            let leaf = shown.into_iter().find(|(at, _)| *at == own).unwrap().1;
            let is_stored = || {
                let stored = fs::read(&path).unwrap();
                stored.windows(leaf.len()).any(|part| part == leaf.as_ref())
            };
            assert!(!is_stored());
            tell.send_replace(both(false));
            until("it is stored", is_stored).await;
            // The same certificate, so nobody is asked again whether to trust it.
            assert!(service(&lan).shown().contains(&(own, leaf.clone())));
            tell.send_replace(both(true));
            until("it is no longer stored", || !is_stored()).await;
            assert!(service(&lan).shown().contains(&(own, leaf.clone())));
        })
        .await;
    });
}

/// The pauses between two tries get longer, but a new address does not wait for that.
#[test]
fn a_change_of_the_network_ends_the_long_pauses_after_a_failure() {
    let home = home();
    block_on(async {
        let (lan, tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        with_running(&lan, async {
            until_running(&lan).await;
            until("the first save", || !*lan.unsaved.borrow()).await;
            fs::create_dir(home.path("identity/new.tmp")).unwrap();
            tell.send_replace(cards(&[("192.168.1.20", false), ("10.0.0.7", false)]));
            // They double from 20 ms on, so by now one takes 5 s. On a slow computer it can still
            // be the one before: then this proves less, but does not fail.
            sleep(Duration::from_secs(6)).await;
            assert!(*lan.unsaved.borrow());
            tell.send_replace(cards(&[("192.168.1.20", false), ("10.0.0.8", false)]));
            let new: IpAddr = [10, 0, 0, 8].into();
            until("the new address", || {
                service(&lan).shown().iter().any(|(own, _)| *own == new)
            })
            .await;
            fs::remove_dir(home.path("identity/new.tmp")).unwrap();
            // Shorter than that pause, and long enough for a busy disk.
            let soon = Duration::from_secs(4);
            until_within(soon, "the save", || !*lan.unsaved.borrow()).await;
        })
        .await;
    });
}

/// The first change after a start without a network still knows the address from before.
#[test]
fn a_start_without_a_network_keeps_the_address_for_new_devices() {
    let home = home();
    block_on(async {
        let (lan, _tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        with_running(&lan, until_running(&lan)).await;
        let (lan, tell) = everywhere(&home, cards(&[]));
        with_running(&lan, async {
            until_running(&lan).await;
            assert_eq!(lan.report().unwrap().address, None);
            // Another one alone would be the first choice.
            tell.send_replace(cards(&[("10.0.0.7", false), ("192.168.1.20", false)]));
            until("an address", || lan.report().unwrap().address.is_some()).await;
            let origin = format!("https://192.168.1.20:{}", home.address().port());
            assert_eq!(lan.report().unwrap().address, Some(origin));
        })
        .await;
    });
}

/// Says why nobody else gets in, also if the owner added networks, and heals by itself.
#[test]
fn status_says_that_the_network_is_unknown_until_it_is_known_again() {
    let home = home();
    block_on(async {
        let (lan, tell) = everywhere(&home, cards(&[("192.168.1.20", false)]));
        with_running(&lan, async {
            until_running(&lan).await;
            let add = |list: &mut Networks| list.add("10.8.0.0/24", "", 7, false);
            lan.change_networks(add).await.unwrap();
            let before = service(&lan);
            assert_eq!(reason(&lan), None);
            tell.send_replace(None);
            assert_eq!(reason(&lan).as_deref(), Some("home_network_unknown"));
            assert_eq!(
                seen(&lan.pair_browser(Permission::Control, false)),
                json!({"error": "home_network_unknown"})
            );
            assert_eq!(state(&lan), "running");
            assert_eq!(
                seen(&lan.pair(Permission::Control)),
                json!({"error": "home_network_unknown"})
            );
            tell.send_replace(cards(&[("192.168.1.20", false)]));
            assert_eq!(reason(&lan), None);
            until("the address", || lan.report().unwrap().address.is_some()).await;
            assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
            // The same if the list is there, but no card in it could be judged.
            let at_home = cards(&[("192.168.1.20", false)]).unwrap()[0].clone();
            let mut unclear = at_home.clone();
            (unclear.name, unclear.seen) = ("eth1".into(), Seen::Unclear);
            tell.send_replace(Some([at_home, unclear.clone()].into()));
            // One of two: whoever comes over the other one is locked out, and the owner is told.
            assert_eq!(reason(&lan).as_deref(), Some("network_card_unclear"));
            assert_eq!(lan.report().unwrap().cards, ["eth1"]);
            assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
            let bridge = Card {
                closed_by: Some("vxlan0".into()),
                ..unclear.clone()
            };
            tell.send_replace(Some([bridge].into()));
            let closed = lan.report().unwrap().closed;
            assert_eq!(
                serde_json::to_value(closed).unwrap(),
                json!([["eth1", "vxlan0"]])
            );
            tell.send_replace(Some([unclear].into()));
            assert_eq!(lan.report().unwrap().cards, ["eth1"]);
            assert_eq!(reason(&lan).as_deref(), Some("home_network_unknown"));
            assert_eq!(
                seen(&lan.pair(Permission::Control)),
                json!({"error": "home_network_unknown"})
            );
            // The cable is out.
            tell.send_replace(cards(&[]));
            assert_eq!(reason(&lan).as_deref(), Some("no_private_address"));
            assert_eq!(lan.access().unwrap_err(), AccessTrouble::Network);
            // Everything is known, and nothing is a home.
            tell.send_replace(Some(Vec::new().into()));
            assert_eq!(reason(&lan).as_deref(), Some("no_home_network"));
            assert_eq!(state(&lan), "running");
            assert_eq!(
                seen(&lan.pair_browser(Permission::Control, false)),
                json!({"error": "no_home_network"})
            );
            tell.send_replace(cards(&[("192.168.1.20", false)]));
            assert_eq!(reason(&lan), None);
            assert!(
                Arc::ptr_eq(&before, &service(&lan)),
                "it was never restarted"
            );
        })
        .await;
    });
}

/// Without IPv6, no IPv6 address is announced or given to anybody.
#[test]
fn a_listener_for_ipv4_alone_answers_and_announces_only_that() {
    let mut home = Home::new();
    home.held = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    block_on(async {
        let own = [("fd00::20", false), ("2001:db8::9", false)];
        let (lan, tell) = everywhere(&home, cards(&own));
        with_running(&lan, async {
            until_running(&lan).await;
            assert_eq!(
                seen(&lan.pair(Permission::Control)),
                json!({"error": "no_private_address"})
            );
            assert!(lan.reachable().borrow().is_empty());
            tell.send_replace(cards(&[own[0], ("192.168.1.20", false)]));
            until("the IPv4 address", || {
                lan.report().unwrap().address.is_some()
            })
            .await;
            let told: Vec<_> = lan
                .reachable()
                .borrow()
                .iter()
                .map(|one| one.address)
                .collect();
            assert_eq!(told, [IpAddr::from([192, 168, 1, 20])]);
        })
        .await;
    });
}

fn shell(script: &str) -> String {
    let output = std::process::Command::new("sh")
        .args(["-ec", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Another computer, reached by a cable. `bin/check-network-cards` runs it.
#[test]
#[ignore = "needs a network namespace, and the right to change it"]
fn another_computer_gets_in_only_from_home() {
    let mut other = std::process::Command::new("unshare")
        .args(["-n", "sleep", "300"])
        .spawn()
        .unwrap();
    let there = format!("nsenter -t {} -n", other.id());
    std::thread::sleep(Duration::from_millis(500));
    shell(&format!(
        "ip link set lo up
         ip link add name home-a type veth peer name home-b netns {}
         {there} ip link set lo up
         for at in 192.168.7.1/24 fd07::1/64 2001:db8:7::1/64 203.0.113.1/24; do
             ip addr add $at dev home-a nodad; done
         for at in 192.168.7.2/24 fd07::2/64 2001:db8:7::2/64 203.0.113.2/24; do
             {there} ip addr add $at dev home-b nodad; done
         {there} ip addr add 10.9.9.9/32 dev lo
         ip link set home-a up
         {there} ip link set home-b up
         ip route add 10.9.9.9/32 via 192.168.7.2",
        other.id()
    ));
    std::thread::sleep(Duration::from_secs(2));

    let with = |own: &[(&str, u8)]| {
        let mut card = cards(&[]).unwrap()[0].clone();
        card.networks.clear();
        for (address, length) in own {
            let address: IpAddr = address.parse().unwrap();
            card.addresses.push(Address {
                address,
                length: *length,
                temporary: false,
                deprecated: false,
                up: 1,
            });
            // All of them end in ::1 or .1 here.
            let network = match address {
                IpAddr::V4(v4) => IpAddr::V4((u32::from(v4) - 1).into()),
                IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) - 1).into()),
            };
            card.networks.push(Network {
                address: network,
                length: *length,
            });
        }
        Some([card].into())
    };
    let private = [("192.168.7.1", 24), ("fd07::1", 64), ("2001:db8:7::1", 64)];
    let public = [&private[..], &[("203.0.113.1", 24)]].concat();

    let home = home();
    let port = home.address().port();
    // The status of an answer, or 000 without one.
    let visit = move |to: &str, from: &str| {
        shell(&format!(
            "{there} curl -gsk -m 5 -o /dev/null -w '%{{http_code}}' --interface {from} \
             -H 'Authorization: Bearer {NOBODY}' https://{to}:{port}/v1/capabilities || true"
        ))
    };
    block_on(async {
        let (lan, tell) = everywhere(&home, with(&private));
        with_running(&lan, async {
            until_running(&lan).await;
            until("all addresses", || service(&lan).shown().len() == 5).await;
            let visit = Arc::new(visit);
            let expect = async |cases: &'static [(&str, &str, &str)]| {
                let visit = Arc::clone(&visit);
                aside(move || {
                    for (to, from, status) in cases {
                        assert_eq!(visit(to, from), *status, "{from} to {to}");
                    }
                })
                .await;
            };
            expect(&[
                ("192.168.7.1", "192.168.7.2", "401"),
                ("[fd07::1]", "fd07::2", "401"),
                ("[2001:db8:7::1]", "2001:db8:7::2", "401"),
                // Behind a router, and by public IPv4.
                ("192.168.7.1", "10.9.9.9", "000"),
                ("203.0.113.1", "203.0.113.2", "000"),
            ])
            .await;
            // The owner adds the network behind the router.
            let add = |list: &mut Networks| list.add("10.9.9.0/24", "", 7, false);
            let id = lan.change_networks(add).await.unwrap().id.unwrap();
            expect(&[("192.168.7.1", "10.9.9.9", "401")]).await;
            lan.change_networks(|list| list.remove(id)).await.unwrap();
            expect(&[("192.168.7.1", "10.9.9.9", "000")]).await;
            let refused = service(&lan).refused_senders();
            let refused = refused
                .iter()
                .map(|from| from.range.map(|range| range.to_string()));
            let expected = [Some("10.9.9.0/24".to_owned()), None];
            assert_eq!(refused.collect::<Vec<_>>(), expected);
            // It is the same computer with a public address: a rented server.
            tell.send_replace(with(&public));
            expect(&[
                ("192.168.7.1", "192.168.7.2", "401"),
                ("[fd07::1]", "fd07::2", "401"),
                ("[2001:db8:7::1]", "2001:db8:7::2", "000"),
                ("203.0.113.1", "203.0.113.2", "000"),
            ])
            .await;
            // Nothing is known: nobody.
            tell.send_replace(None);
            expect(&[
                ("192.168.7.1", "192.168.7.2", "000"),
                ("[fd07::1]", "fd07::2", "000"),
            ])
            .await;
        })
        .await;
    });
    let _ = other.kill();
    let _ = other.wait();
}
