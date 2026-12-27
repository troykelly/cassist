// SPDX-License-Identifier: Apache-2.0
#[cfg(target_os = "linux")]
use cassist_engine::lan_service::LocalWaveMetadata;
use cassist_engine::{
    lan::{AccessList, ControllerId, GrantId, Permission},
    lan_service::LocalService,
};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
#[cfg(target_os = "linux")]
use std::{
    fs::File,
    os::unix::fs::{FileTypeExt, MetadataExt},
};
use std::{io, net::SocketAddr, os::fd::AsFd, time::Duration};
#[cfg(target_os = "linux")]
use tokio::{io::Interest, net::unix::pipe};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    time::timeout,
};
use zeroize::Zeroizing;

#[cfg(any(target_os = "macos", test))]
#[path = "foreground/socket.rs"]
pub(crate) mod socket;

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn run_socket_fixture(fd: std::os::fd::OwnedFd) -> io::Result<()> {
    socket::run(fd)
}

const VERSION: u8 = 1;
#[cfg(target_os = "linux")]
const LOCAL_WAVE_VERSION: u8 = 3;
const MAX_BOOTSTRAP: usize = 17 * 1024;
#[cfg(target_os = "linux")]
#[path = "foreground/browse.rs"]
mod browse;
const MAX_COMMAND: usize = 23;
const MAX_REPLY: usize = 1047;
const DEADLINE: Duration = Duration::from_secs(2);

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn expired() -> io::Error {
    io::ErrorKind::TimedOut.into()
}

pub(super) fn run() -> io::Result<()> {
    if std::env::args_os().nth(1).is_some() {
        return Err(invalid());
    }
    #[cfg(target_os = "linux")]
    return run_pipes(false);
    #[cfg(target_os = "macos")]
    socket::run(io::stdin().as_fd().try_clone_to_owned()?)
}

#[cfg(target_os = "linux")]
pub(super) fn run_local_wave() -> io::Result<()> {
    run_pipes(true)
}

#[cfg(target_os = "linux")]
fn run_pipes(local_wave: bool) -> io::Result<()> {
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let (a, b) = (input.metadata()?, output.metadata()?);
    if !a.file_type().is_fifo()
        || !b.file_type().is_fifo()
        || !std::fs::read_link("/proc/self/fd/0")?
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"pipe:[")
        || !std::fs::read_link("/proc/self/fd/1")?
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"pipe:[")
        || (a.dev(), a.ino()) == (b.dev(), b.ino())
    {
        return Err(invalid());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?
        .block_on(async move {
            let closed = pipe::Sender::from_file(output.try_clone()?)?;
            serve_pipes(
                pipe::Receiver::from_file(input)?,
                pipe::Sender::from_file(output)?,
                closed,
                local_wave,
            )
            .await
        })
}

#[cfg(target_os = "linux")]
async fn reader_gone(watcher: &pipe::Sender) -> io::Result<()> {
    // Linux pipes signal EPOLLERR on the write end once the last reader
    // closes. Await only error readiness on the separate registration so its
    // waker cannot replace the actual response writer's waker.
    let ready = watcher.ready(Interest::ERROR).await?;
    if !ready.is_error() {
        return Err(invalid());
    }
    Ok(())
}

async fn frame(
    input: &mut (impl AsyncRead + Unpin),
    first: u8,
    dst: &mut [u8],
) -> io::Result<usize> {
    let mut header = [first, 0];
    input.read_exact(&mut header[1..]).await?;
    let len = usize::from(u16::from_be_bytes(header));
    if len == 0 || len > dst.len() {
        return Err(invalid());
    }
    input.read_exact(&mut dst[..len]).await?;
    Ok(len)
}

struct Foreground {
    service: LocalService,
    read_scope: Option<AccessList>,
}

#[cfg(any(target_os = "macos", test))]
async fn bootstrap<const PIPE: bool>(
    input: &mut (impl AsyncRead + Unpin),
) -> io::Result<Foreground> {
    bootstrap_profile::<PIPE>(input, false).await
}

async fn bootstrap_profile<const PIPE: bool>(
    input: &mut (impl AsyncRead + Unpin),
    local_wave: bool,
) -> io::Result<Foreground> {
    let max = MAX_BOOTSTRAP;
    #[cfg(target_os = "linux")]
    let max = if PIPE { browse::MAX_BOOTSTRAP } else { max };
    let mut bytes = Zeroizing::new(vec![0; max]);
    let first = input.read_u8().await?;
    let len = frame(input, first, &mut bytes).await?;
    let Some((&version, mut fields)) = bytes[..len].split_first() else {
        return Err(invalid());
    };
    let address = text(field(&mut fields, 128)?)?
        .parse::<SocketAddr>()
        .map_err(|_| invalid())?;
    let origin = text(field(&mut fields, 267)?)?;
    let leaf = field(&mut fields, 8192)?;
    let key = field(&mut fields, 8192)?;
    if address.port() == 0 {
        return Err(invalid());
    }
    let read_scope = AccessList::new(&[], &[], &[], &[]).map_err(|_| invalid())?;
    let (service, read_scope) = match version {
        VERSION if !local_wave && len <= MAX_BOOTSTRAP && fields.is_empty() => (
            LocalService::bind(
                address,
                origin,
                CertificateDer::from(leaf.to_vec()),
                PrivatePkcs8KeyDer::from(key.to_vec()).into(),
            )?,
            Some(read_scope),
        ),
        #[cfg(target_os = "linux")]
        browse::VERSION if PIPE && !local_wave => {
            let library = browse::catalog(fields)?;
            let read_scope = read_scope
                .with_library_accounts(&[browse::ACCOUNT])
                .map_err(|_| invalid())?;
            let service = LocalService::bind_with_library(
                address,
                origin,
                CertificateDer::from(leaf.to_vec()),
                PrivatePkcs8KeyDer::from(key.to_vec()).into(),
                library,
            )?;
            (service, Some(read_scope))
        }
        #[cfg(target_os = "linux")]
        LOCAL_WAVE_VERSION if PIPE && local_wave && len <= MAX_BOOTSTRAP => {
            let &[a, b, c, d, e, f, g, h, i, j, k, l, m, n] = fields else {
                return Err(invalid());
            };
            let metadata = LocalWaveMetadata::new(
                u16::from_be_bytes([a, b]),
                u32::from_be_bytes([c, d, e, f]),
                u64::from_be_bytes([g, h, i, j, k, l, m, n]),
            )
            .ok_or_else(invalid)?;
            let service = LocalService::bind_with_local_wave(
                address,
                origin,
                CertificateDer::from(leaf.to_vec()),
                PrivatePkcs8KeyDer::from(key.to_vec()).into(),
                metadata,
            )?;
            (service, None)
        }
        _ => return Err(invalid()),
    };
    Ok(Foreground {
        service,
        read_scope,
    })
}

fn field<'a>(fields: &mut &'a [u8], max: usize) -> io::Result<&'a [u8]> {
    let (len, rest) = fields.split_first_chunk::<2>().ok_or_else(invalid)?;
    let len = usize::from(u16::from_be_bytes(*len));
    if len == 0 || len > max {
        return Err(invalid());
    }
    let (item, rest) = rest.split_at_checked(len).ok_or_else(invalid)?;
    *fields = rest;
    Ok(item)
}

fn text(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| invalid())
}

async fn reply<const ATOMIC: bool>(
    output: &mut (impl AsyncWrite + Unpin),
    service: &LocalService,
    code: u8,
    parts: &[&[u8]],
) -> io::Result<()> {
    let len = 1 + parts.iter().map(|v| v.len()).sum::<usize>();
    if len > MAX_REPLY {
        return Err(invalid());
    }
    let mut frame = Zeroizing::new([0; MAX_REPLY + 2]);
    frame[..2].copy_from_slice(&(len as u16).to_be_bytes());
    frame[2] = code;
    let mut at = 3;
    for part in parts {
        frame[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    }
    timeout(DEADLINE, async {
        let mut remaining = &frame[..at];
        while !remaining.is_empty() {
            // Serialize each nonblocking write poll with terminal admission
            // closure. A pending poll releases the guard before suspension.
            let written = std::future::poll_fn(|cx| {
                service.poll_owner_write(std::pin::Pin::new(&mut *output), cx, remaining)
            })
            .await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            // One Linux pipe write, below PIPE_BUF even with the full envelope.
            if ATOMIC && written != remaining.len() {
                return Err(invalid());
            }
            remaining = &remaining[written..];
        }
        Ok(())
    })
    .await
    .map_err(|_| expired())?
}

#[cfg(target_os = "linux")]
async fn serve_pipes(
    mut input: pipe::Receiver,
    mut output: pipe::Sender,
    closed: pipe::Sender,
    local_wave: bool,
) -> io::Result<()> {
    let foreground = tokio::select! {
        biased;
        gone = reader_gone(&closed) => { gone?; return Err(invalid()); }
        ready = timeout(DEADLINE, bootstrap_profile::<true>(&mut input, local_wave)) => ready.map_err(|_| expired())??,
    };
    supervise_commands::<true>(&mut input, &mut output, foreground, reader_gone(&closed)).await
}

// Common to private pipes and the socket transport. Monitor the whole command
// future, including ready/reply writes and partial requests, not just idle reads.
async fn supervise_commands<const ATOMIC: bool>(
    input: &mut (impl AsyncRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    foreground: Foreground,
    parent_lost: impl std::future::Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let outcome = command_lifetime(
        foreground.service.terminated(),
        parent_lost,
        commands::<ATOMIC>(input, output, &foreground),
    )
    .await;
    // Cancellation drops the command future (including any pending secret
    // reply). Always close authority/listener and join the exact worker;
    // owner stop can only succeed if this cleanup also succeeded.
    outcome.and(foreground.service.shutdown())
}

async fn command_lifetime(
    worker_ended: impl std::future::Future<Output = ()>,
    parent_lost: impl std::future::Future<Output = io::Result<()>>,
    commands: impl std::future::Future<Output = io::Result<()>>,
) -> io::Result<()> {
    tokio::select! {
        biased;
        () = worker_ended => Err(invalid()),
        gone = parent_lost => gone,
        done = commands => done,
    }
}

async fn commands<const ATOMIC: bool>(
    input: &mut (impl AsyncRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    foreground: &Foreground,
) -> io::Result<()> {
    let service = &foreground.service;
    let local_wave = foreground.read_scope.is_none();
    if service.is_terminated() {
        return Err(invalid());
    }
    reply::<ATOMIC>(output, service, if local_wave { 0x90 } else { 0x80 }, &[]).await?;
    #[cfg(target_os = "linux")]
    let mut local_wave_issued = false;
    let mut bytes = [0; MAX_COMMAND];
    loop {
        // No idle timer in the healthy case.
        let mut first = [0];
        if input.read(&mut first).await? == 0 {
            return Ok(());
        }
        let len = timeout(DEADLINE, frame(input, first[0], &mut bytes))
            .await
            .map_err(|_| expired())??;
        if service.is_terminated() {
            return Err(invalid());
        }
        match &bytes[..len] {
            [1] if !local_wave => {
                let scope = foreground.read_scope.as_ref().ok_or_else(invalid)?;
                if let Ok(handoff) = service.issue_grant(Permission::Read, scope.clone()) {
                    let id = handoff.id.wire();
                    reply::<ATOMIC>(output, service, 0x81, &[id.as_bytes(), &handoff.envelope])
                        .await?;
                } else {
                    reply::<ATOMIC>(output, service, 0xff, &[]).await?;
                }
            }
            #[cfg(target_os = "linux")]
            [5] if local_wave && !local_wave_issued => {
                local_wave_issued = true;
                if let Ok(handoff) = service.issue_local_wave_read() {
                    let id = handoff.id.wire();
                    reply::<ATOMIC>(output, service, 0x91, &[id.as_bytes(), &handoff.envelope])
                        .await?;
                } else {
                    reply::<ATOMIC>(output, service, 0xff, &[]).await?;
                }
            }
            [2, id @ ..] if id.len() == 22 => {
                let id = GrantId::parse(text(id)?).map_err(|_| invalid())?;
                let revoked = service.revoke_grant(id).map_err(|_| invalid())?;
                reply::<ATOMIC>(output, service, 0x82, &[&[u8::from(revoked)]]).await?;
            }
            [3, id @ ..] if !local_wave && id.len() == 22 => {
                let id = ControllerId::parse(text(id)?).map_err(|_| invalid())?;
                let revoked = service.revoke_controller(id).map_err(|_| invalid())?;
                reply::<ATOMIC>(output, service, 0x82, &[&[u8::from(revoked)]]).await?;
            }
            [4] => return Ok(()),
            _ => return Err(invalid()),
        }
    }
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};
    use tokio::{
        io::{duplex, AsyncWriteExt},
        sync::oneshot,
    };

    fn foreground() -> Foreground {
        foreground_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap())
    }

    fn foreground_on(listener: TcpListener) -> Foreground {
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let service = LocalService::start(
            listener,
            &origin,
            certificate.cert.into(),
            PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
        )
        .unwrap();
        Foreground {
            service,
            read_scope: Some(AccessList::new(&[], &[], &[], &[]).unwrap()),
        }
    }

    #[test]
    fn terminal_wins_before_ready_and_cancels_blocked_commands() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            // Inject only terminal observation at the real lifetime selector;
            // use actual ready, frame parser, grant creation and reply code.
            for stage in [0, 1, 2, 3, 4] {
                let foreground = foreground();
                let (mut manager, mut input) = duplex(8);
                let (mut output, mut replies) = duplex(if stage == 1 { 1 } else { 3 });
                let (signal, observed) = oneshot::channel::<()>();
                if stage == 0 {
                    drop(signal);
                    let result = command_lifetime(
                        async {
                            let _ = observed.await;
                        },
                        std::future::ready(Ok(())),
                        commands::<false>(&mut input, &mut output, &foreground),
                    )
                    .await;
                    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
                    drop(output);
                    assert_eq!(replies.read(&mut [0]).await.unwrap(), 0);
                } else {
                    let work = command_lifetime(
                        async {
                            let _ = observed.await;
                        },
                        std::future::pending(),
                        commands::<false>(&mut input, &mut output, &foreground),
                    );
                    let trigger = async {
                        if stage == 1 {
                            // One byte fits; ready cannot finish its write.
                            assert_eq!(replies.read_u8().await.unwrap(), 0);
                        } else {
                            let mut ready = [0; 3];
                            replies.read_exact(&mut ready).await.unwrap();
                            assert_eq!(ready, [0, 1, 0x80]);
                            if stage == 3 {
                                manager.write_all(&[0]).await.unwrap();
                                // Let the real command consume the first byte
                                // and await the rest of the frame.
                                tokio::task::yield_now().await;
                            } else if stage == 4 {
                                manager.write_all(&[0, 1, 1]).await.unwrap();
                                // Actual issue reply began but cannot finish
                                // in the deliberately tiny channel.
                                let len = replies.read_u16().await.unwrap();
                                assert!(len > 23);
                                assert_eq!(replies.read_u8().await.unwrap(), 0x81);
                            }
                        }
                        drop(signal);
                    };
                    let (result, ()) = timeout(DEADLINE, async { tokio::join!(work, trigger) })
                        .await
                        .unwrap();
                    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
                    drop(output);
                    let mut remaining = Zeroizing::new(Vec::new());
                    replies.read_to_end(&mut remaining).await.unwrap();
                    match stage {
                        1 => assert!(remaining.len() < 2),
                        4 => assert!(remaining.len() < 10),
                        _ => assert!(remaining.is_empty()),
                    }
                }
                // This synthetic terminal notification is not a real worker
                // death; exercise the same consuming join explicitly.
                foreground.service.shutdown().unwrap();
            }
        });
    }

    // Linux only: shutting down a duplicate makes the listener itself fail,
    // so the real worker exits. That is not portable to macOS.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_worker_exit_ends_idle_supervised_commands() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let duplicate = listener.try_clone().unwrap();
            // The manager stays connected and silent: only the service's own
            // terminal notification can end this exchange.
            let (_manager, mut input) = duplex(8);
            let (mut output, mut replies) = duplex(8);
            let work = supervise_commands::<false>(
                &mut input,
                &mut output,
                foreground_on(listener),
                std::future::pending(),
            );
            let fail = async {
                let mut ready = [0; 3];
                replies.read_exact(&mut ready).await.unwrap();
                assert_eq!(ready, [0, 1, 0x80]);
                socket2::SockRef::from(&duplicate)
                    .shutdown(std::net::Shutdown::Both)
                    .unwrap();
            };
            let (result, ()) = timeout(DEADLINE, async { tokio::join!(work, fail) })
                .await
                .expect("worker exit was not observed");
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        });
    }

    #[test]
    fn owner_stop_through_supervised_commands_is_successful() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (mut manager, mut input) = duplex(8);
            let (mut output, mut replies) = duplex(8);
            let work = supervise_commands::<false>(
                &mut input,
                &mut output,
                foreground(),
                std::future::pending(),
            );
            let stop = async {
                let mut ready = [0; 3];
                replies.read_exact(&mut ready).await.unwrap();
                assert_eq!(ready, [0, 1, 0x80]);
                manager.write_all(&[0, 1, 4]).await.unwrap();
            };
            let (result, ()) = timeout(DEADLINE, async { tokio::join!(work, stop) })
                .await
                .unwrap();
            result.unwrap();
        });
    }
}
