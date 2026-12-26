// SPDX-License-Identifier: Apache-2.0
//! A guest floods the listener, over real TLS. Whoever sits at this computer and a phone
//! that is paired already must both still get in.
//!
//! Every address in 127.0.0.0/8 is this computer, so each party has one of its own, and
//! only the first counts as "this computer" here.

use super::pairing::tests::{player, redeem_request, secret, Fixture, RealPlayer};
use super::{tls_provider, LocalService};
use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream},
    time::{sleep, timeout, Instant},
};
use tokio_rustls::{client::TlsStream, TlsConnector};

const HERE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
const PHONE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const TABLET: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);
const GUEST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 4);

/// The longest that anybody may have to wait for an answer.
const PATIENCE: Duration = Duration::from_secs(2);
const PROBES: usize = 10;
/// The flood runs for this long before anybody else comes.
const HEAD_START: Duration = Duration::from_secs(3);
/// More than the engine has places. Only those that it has not ended take a descriptor here:
/// these tests run together in one process, which often may have only 1024.
const HELD: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attack {
    /// Connects and says nothing, from one address.
    Silent,
    /// The same from a hundred addresses.
    ManySilent,
    /// Connects and closes at once.
    Closing,
    /// Completes the handshake, and then says nothing.
    Speaking,
}

fn connector(fixture: &Fixture) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(fixture.leaf.clone()).unwrap();
    let mut config = rustls::ClientConfig::builder_with_provider(tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    // Every connection pays for a whole handshake, as that of another client would.
    config.resumption = rustls::client::Resumption::disabled();
    Arc::new(config).into()
}

async fn connect(from: Ipv4Addr, to: SocketAddr) -> std::io::Result<TcpStream> {
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseaddr(true)?;
    socket.bind((IpAddr::V4(from), 0).into())?;
    socket.connect(to).await
}

async fn secure(
    from: Ipv4Addr,
    to: SocketAddr,
    tls: &TlsConnector,
) -> std::io::Result<TlsStream<TcpStream>> {
    let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
    tls.connect(name, connect(from, to).await?).await
}

/// The whole answer to one request on a connection of its own, or why there was none.
async fn ask(
    from: Ipv4Addr,
    to: SocketAddr,
    tls: &TlsConnector,
    request: &str,
) -> Result<(u16, String), String> {
    let exchange = async {
        let mut stream = secure(from, to, tls).await?;
        stream.write_all(request.as_bytes()).await?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await?;
        Ok::<_, std::io::Error>(answer)
    };
    let answer = timeout(PATIENCE, exchange)
        .await
        .map_err(|_| "no answer in time".to_owned())?
        .map_err(|error| error.to_string())?;
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok());
    Ok((status.ok_or("no status")?, answer))
}

fn capabilities(to: SocketAddr, token: &str) -> String {
    format!("GET /v1/capabilities HTTP/1.1\r\nHost: {to}\r\nAuthorization: Bearer {token}\r\n\r\n")
}

/// Pairs over the network, and returns the token.
async fn pair(
    service: &LocalService,
    from: Ipv4Addr,
    tls: &TlsConnector,
) -> Result<String, String> {
    let request = redeem_request(service, &secret(&player(service)), 1);
    let (status, answer) = ask(from, service.local_addr(), tls, &request).await?;
    if status != 201 {
        return Err(format!("status {status}"));
    }
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    Ok(body["accessToken"].as_str().unwrap().to_owned())
}

/// On a thread of its own, so that it costs the others here as little as possible.
/// Returns how many connections it made.
fn flood(
    attack: Attack,
    to: SocketAddr,
    tls: TlsConnector,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<usize> {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let made = Arc::new(AtomicUsize::new(0));
        runtime.block_on(async {
            let mut held = VecDeque::new();
            let pause = match attack {
                Attack::Closing => Duration::from_millis(5),
                _ => Duration::from_millis(10),
            };
            for number in 0_usize.. {
                if stop.load(Relaxed) {
                    break;
                }
                let from = match attack {
                    Attack::ManySilent => Ipv4Addr::new(127, 0, 1, 1 + (number % 100) as u8),
                    _ => GUEST,
                };
                let (tls, made) = (tls.clone(), Arc::clone(&made));
                held.push_back(tokio::spawn(async move {
                    let Ok(mut open) = connect(from, to).await else {
                        return;
                    };
                    made.fetch_add(1, Relaxed);
                    if attack == Attack::Speaking {
                        let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
                        if let Ok(mut open) = tls.connect(name, open).await {
                            // Ends when the engine ends it.
                            let _ = open.read(&mut [0]).await;
                        }
                    } else if attack != Attack::Closing {
                        let _ = open.read(&mut [0]).await;
                    }
                }));
                if held.len() > HELD {
                    if let Some(oldest) = held.pop_front() {
                        oldest.abort();
                    }
                }
                sleep(pause).await;
            }
            for task in held {
                task.abort();
            }
        });
        made.load(Relaxed)
    })
}

fn others_still_get_in(attack: Attack) {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    service.state.places().is_here = |peer, _| peer == IpAddr::V4(HERE);
    let to = service.local_addr();
    let tls = connector(&fixture);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // The phone is paired and was used once, by an ordinary request.
        let phone = pair(&service, PHONE, &tls).await.unwrap();
        let used = ask(PHONE, to, &tls, &capabilities(to, &phone)).await;
        assert_eq!(used.unwrap().0, 200);
        // Another device has an open app socket.
        let tablet = pair(&service, TABLET, &tls).await.unwrap();
        let mut open = secure(TABLET, to, &tls).await.unwrap();
        let upgrade = super::pairing::tests::upgrade_request(&service, &tablet);
        open.write_all(upgrade.as_bytes()).await.unwrap();
        let mut head = [0; 12];
        open.read_exact(&mut head).await.unwrap();
        assert_eq!(&head, b"HTTP/1.1 101");

        let stop = Arc::new(AtomicBool::new(false));
        let attacker = flood(attack, to, tls.clone(), Arc::clone(&stop));
        sleep(HEAD_START).await;
        let begun = Instant::now();
        let mut failed = Vec::new();
        let mut slowest = Duration::ZERO;
        let here = pair(&service, HERE, &tls).await;
        if let Err(error) = &here {
            failed.push(format!("pairing at this computer: {error}"));
        }
        for probe in 0..PROBES {
            let devices = [
                ("this computer", HERE, here.as_ref().ok()),
                ("phone", PHONE, Some(&phone)),
            ];
            for (who, from, token) in devices {
                let Some(token) = token else { continue };
                let asked = Instant::now();
                match ask(from, to, &tls, &capabilities(to, token)).await {
                    Ok((200, _)) => slowest = slowest.max(asked.elapsed()),
                    Ok((status, _)) => failed.push(format!("{who}, {probe}: status {status}")),
                    Err(error) => failed.push(format!("{who}, {probe}: {error}")),
                }
            }
            sleep(Duration::from_secs(1)).await;
        }
        let lasted = begun.elapsed() + HEAD_START;
        // The app socket has not been ended for anybody: reading it finds no end.
        let mut buffer = [0; 4096];
        while let Ok(read) = timeout(Duration::from_millis(100), open.read(&mut buffer)).await {
            if !matches!(read, Ok(1..)) {
                failed.push("the open app socket has ended".into());
                break;
            }
        }
        stop.store(true, Relaxed);
        let made = attacker.join().unwrap();
        println!("{attack:?}: {made} connections in {lasted:?}, slowest answer {slowest:?}");
        // Else this would not have been a flood.
        assert!(made > 500, "only {made} connections");

        // Afterwards, a new device gets in even from the same address.
        sleep(Duration::from_secs(10)).await;
        let from = match attack {
            Attack::ManySilent => Ipv4Addr::new(127, 0, 1, 1),
            _ => GUEST,
        };
        if let Err(error) = pair(&service, from, &tls).await {
            failed.push(format!("a new device afterwards: {error}"));
        }
        assert!(failed.is_empty(), "{attack:?}: {failed:#?}");
    });
    service.shutdown().unwrap();
}

#[test]
fn silent_connections_of_one_guest_keep_nobody_out() {
    others_still_get_in(Attack::Silent);
}

#[test]
fn silent_connections_from_many_addresses_keep_no_paired_device_out() {
    others_still_get_in(Attack::ManySilent);
}

#[test]
fn connections_that_close_at_once_keep_nobody_out() {
    others_still_get_in(Attack::Closing);
}

#[test]
fn handshakes_without_a_request_keep_nobody_out() {
    others_still_get_in(Attack::Speaking);
}
