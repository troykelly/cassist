// SPDX-License-Identifier: Apache-2.0
//! Explicit, inherited local manager custody. This is not caller authentication.

use super::{
    activation, check_inherited_fds_except, credential, invalid, read_public_file, stop,
    stop_child, Input, Running, Signals, DEADLINE,
};
use crate::supervisor_boot::{bootstrap, bootstrap_local_wave, validate, Profile, FIELD_LIMIT};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cassist_engine::lan::{GrantId, Secret};
use nix::sys::epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout};
use serde::Deserialize;
use std::{
    future::Future,
    io,
    os::fd::{AsFd, AsRawFd},
    path::Path,
};
use tokio::{io::Interest, net::UnixStream, time::timeout};
use zeroize::Zeroizing;

const CHALLENGE: usize = 32;
const REQUEST: usize = 1 + CHALLENGE;
const MAX_ENVELOPE: usize = 1024;

#[path = "local_wave.rs"]
mod local_wave;

fn cancelled() -> io::Error {
    io::ErrorKind::Interrupted.into()
}

async fn bounded<T>(future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(DEADLINE, future)
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
}

struct Peer(UnixStream, Epoll);

impl Peer {
    fn new(stream: UnixStream) -> io::Result<Self> {
        let snapshot = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC)?;
        snapshot.add(
            &stream,
            EpollEvent::new(EpollFlags::EPOLLIN | EpollFlags::EPOLLRDHUP, 0),
        )?;
        Ok(Self(stream, snapshot))
    }
    // The kernel snapshot distinguishes buffered data + write-half closure
    // without consuming a byte or relying on Tokio's cached read readiness.
    fn pending(&self) -> io::Result<bool> {
        let mut events = [EpollEvent::empty()];
        if self.1.wait(&mut events, EpollTimeout::ZERO)? == 0 {
            return Ok(false);
        }
        let ready = events[0].events();
        if ready.intersects(EpollFlags::EPOLLRDHUP | EpollFlags::EPOLLHUP | EpollFlags::EPOLLERR) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(ready.contains(EpollFlags::EPOLLIN))
    }

    fn quiet(&self) -> io::Result<()> {
        if self.pending()? {
            return Err(invalid());
        }
        Ok(())
    }

    async fn unexpected(&self) -> io::Result<()> {
        // This observer runs only in phases forbidding input and never reads.
        self.0
            .async_io(Interest::READABLE, || {
                self.quiet()?;
                Err(io::ErrorKind::WouldBlock.into())
            })
            .await
    }

    async fn read(&self, mut bytes: &mut [u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            self.0.readable().await?;
            self.pending()?;
            match self.0.try_read(bytes) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => bytes = &mut bytes[n..],
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => (),
                Err(err) => return Err(err),
            }
        }
        // Recheck after the frame, including closure racing the read.
        self.pending()?;
        Ok(())
    }

    async fn reply(&self, payload: &[u8]) -> io::Result<()> {
        let mut frame = Zeroizing::new(Vec::with_capacity(2 + payload.len()));
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        frame.extend_from_slice(payload);
        bounded(async {
            let mut bytes = &frame[..];
            while !bytes.is_empty() {
                self.0.writable().await?;
                self.quiet()?;
                match self.0.try_write(bytes) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => bytes = &bytes[n..],
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => (),
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        })
        .await
    }

    async fn request(&self, challenge: &[u8; CHALLENGE]) -> io::Result<u8> {
        let mut header = [0; 2];
        self.read(&mut header[..1]).await?; // idle wait, no periodic work
        bounded(async {
            self.read(&mut header[1..]).await?;
            if usize::from(u16::from_be_bytes(header)) != REQUEST {
                return Err(invalid());
            }
            let mut request = Zeroizing::new([0; REQUEST]);
            self.read(&mut request[..]).await?;
            self.quiet()?;
            if &request[1..] != challenge {
                return Err(invalid());
            }
            Ok(request[0])
        })
        .await
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope<'a> {
    version: u8,
    origin: &'a str,
    spki_sha256: &'a str,
    grant: &'a str,
}

fn grant<'a>(reply: &'a [u8], profile: &Profile<'_>) -> io::Result<(&'a [u8; 22], &'a [u8])> {
    grant_profile(reply, profile, 0x81)
}

fn grant_profile<'a>(
    reply: &'a [u8],
    profile: &Profile<'_>,
    code: u8,
) -> io::Result<(&'a [u8; 22], &'a [u8])> {
    let reply = reply.strip_prefix(&[code]).ok_or_else(invalid)?;
    let (id, envelope) = reply.split_first_chunk::<22>().ok_or_else(invalid)?;
    GrantId::parse(std::str::from_utf8(id).map_err(|_| invalid())?).map_err(|_| invalid())?;
    // Closed envelope: matches the actual child serializer, with no ignored
    // fields, alternate JSON shapes or trailing bytes. Keep it unmodified.
    if envelope.len() > MAX_ENVELOPE
        || envelope.first() != Some(&b'{')
        || envelope.last() != Some(&b'}')
    {
        return Err(invalid());
    }
    let parsed: Envelope<'_> = serde_json::from_slice(envelope).map_err(|_| invalid())?;
    if parsed.version != 1
        || parsed.origin != profile.origin
        || parsed.spki_sha256 != URL_SAFE_NO_PAD.encode(profile.expected_pin)
    {
        return Err(invalid());
    }
    Secret::parse(parsed.grant).map_err(|_| invalid())?;
    Ok((id, envelope))
}

fn challenge(previous: Option<&[u8; CHALLENGE]>) -> io::Result<Zeroizing<[u8; CHALLENGE]>> {
    let mut bytes = Zeroizing::new([0; CHALLENGE]);
    getrandom::fill(&mut bytes[..]).map_err(|_| invalid())?;
    if previous == Some(&*bytes) {
        return Err(invalid());
    }
    Ok(bytes)
}

async fn phase<T>(
    signals: &mut Signals,
    peer: &Peer,
    quiet: bool,
    child: Option<u32>,
    work: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    tokio::select! {
        biased;
        _ = stop(&mut signals.terminate, &mut signals.interrupt) => Err(cancelled()),
        result = child_exit(&mut signals.child, child) => result.and(Err(invalid())),
        lost = peer.unexpected(), if quiet => { lost?; Err(invalid()) },
        result = work => result,
    }
}

// SIGCHLD can also represent SIGSTOP/SIGCONT or an unrelated child event.
// Observe exact terminal status without stealing the cleanup owner's wait.
async fn child_exit(
    signal: &mut tokio::signal::unix::Signal,
    child: Option<u32>,
) -> io::Result<()> {
    use nix::{
        sys::wait::{waitid, Id, WaitPidFlag, WaitStatus},
        unistd::Pid,
    };
    let Some(child) = child else {
        return std::future::pending().await;
    };
    let pid = Pid::from_raw(i32::try_from(child).map_err(|_| invalid())?);
    loop {
        if waitid(
            Id::Pid(pid),
            WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
        )? != WaitStatus::StillAlive
        {
            return Ok(());
        }
        signal.recv().await.ok_or_else(invalid)?;
    }
}

async fn transactions(
    peer: &Peer,
    profile: &Profile<'_>,
    signals: &mut Signals,
    running: &mut Running,
    local_wave: bool,
) -> io::Result<bool> {
    let ready = challenge(None)?;
    let mut payload = Zeroizing::new([if local_wave { 0x90 } else { 0x80 }; REQUEST]);
    payload[1..].copy_from_slice(&ready[..]);
    let child = Some(running.id());
    phase(signals, peer, true, child, peer.reply(&payload[..])).await?;
    match phase(signals, peer, false, child, peer.request(&ready)).await? {
        4 => return Ok(false),
        1 if !local_wave => (),
        5 if local_wave => (),
        _ => return Err(invalid()),
    }
    let reply = phase(signals, peer, true, child, async {
        if local_wave {
            running.issue_custody_local_wave_read().await
        } else {
            running.issue_custody_read().await
        }
    })
    .await?;
    let (id, envelope) = if local_wave {
        grant_profile(&reply, profile, 0x91)?
    } else {
        grant(&reply, profile)?
    };
    let next = challenge(Some(&ready))?;
    let mut id = Zeroizing::new(*id);
    let mut out = Zeroizing::new(Vec::with_capacity(1 + envelope.len() + CHALLENGE));
    out.push(if local_wave { 0x91 } else { 0x81 });
    out.extend_from_slice(envelope);
    out.extend_from_slice(&next[..]);
    drop(reply);
    phase(signals, peer, true, child, peer.reply(&out)).await?;
    drop(out);
    match phase(signals, peer, false, child, peer.request(&next)).await? {
        4 => Ok(false),
        2 => {
            phase(signals, peer, true, child, running.revoke_custody_read(&id)).await?;
            id.fill(0);
            Ok(true)
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn run(path: &Path) -> io::Result<()> {
    run_profile(path, false)
}

pub(crate) fn run_local_wave(path: &Path) -> io::Result<()> {
    run_profile(path, true)
}

fn run_profile(path: &Path, allow_local_wave: bool) -> io::Result<()> {
    let input = credential()?;
    check_inherited_fds_except(input.0.as_fd().as_raw_fd())?;
    let projection = if allow_local_wave {
        Some(local_wave::take_projection()?)
    } else {
        None
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?
        .block_on(run_inner(path, input, projection))
}

async fn run_inner(path: &Path, input: Input, projection: Option<[u8; 14]>) -> io::Result<()> {
    let mut signals = Signals::new()?;
    let bytes = read_public_file(path, activation::MAX_MANIFEST)?;
    let profile = activation::decode(Path::new("/proc/self/exe"), &bytes)?;
    validate(&profile)?;
    let peer = Peer::new(UnixStream::from_std(input.0.try_clone()?)?)?;
    let frame = phase(
        &mut signals,
        &peer,
        false,
        None,
        bounded(async {
            let mut header = [0; 3];
            peer.read(&mut header[..2]).await?;
            let len = usize::from(u16::from_be_bytes([header[0], header[1]]));
            if !(2..=1 + FIELD_LIMIT).contains(&len) {
                return Err(invalid());
            }
            peer.read(&mut header[2..]).await?;
            if header[2] != if projection.is_some() { 3 } else { 1 } {
                return Err(invalid());
            }
            let mut key = Zeroizing::new(vec![0; len - 1]);
            peer.read(&mut key).await?;
            peer.quiet()?;
            match &projection {
                Some(projection) => bootstrap_local_wave(&profile, &key, projection),
                None => bootstrap(&profile, &key),
            }
        }),
    )
    .await?;
    phase(&mut signals, &peer, true, None, async { peer.quiet() }).await?;
    let mut running = if projection.is_some() {
        Running::spawn_local_wave(profile.executable)?
    } else {
        Running::spawn(profile.executable, |command| command.spawn())?
    };
    let child = Some(running.id());
    let result = async {
        phase(&mut signals, &peer, true, child, async {
            if projection.is_some() {
                running.ack_local_wave(frame).await
            } else {
                running.ack(frame, std::future::ready(())).await
            }
        })
        .await?;
        transactions(
            &peer,
            &profile,
            &mut signals,
            &mut running,
            projection.is_some(),
        )
        .await
    }
    .await;
    // No manager response is required for containment, including after a
    // partial grant reply or ambiguity about what the peer already redeemed.
    let retired = stop_child(&mut running, &mut signals.child).await;
    let revoked = result?;
    retired?;
    if revoked {
        tokio::select! {
            biased;
            _ = stop(&mut signals.terminate, &mut signals.interrupt) => return Err(cancelled()),
            lost = peer.unexpected() => { lost?; return Err(invalid()); },
            result = peer.reply(&[0x82, 1]) => result?,
        }
    }
    // Input's Drop shuts down both halves even if fd 0 still exists.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_closed_v1_envelopes_for_the_exact_profile_are_accepted() {
        const ORIGIN: &str = "https://127.0.0.1:19999";
        let profile = Profile {
            executable: Path::new("/proc/self/exe"),
            address: "127.0.0.1:19999".parse().unwrap(),
            origin: ORIGIN,
            leaf: &[],
            expected_pin: [0; 32],
        };
        let id = URL_SAFE_NO_PAD.encode([0; 16]);
        let token = URL_SAFE_NO_PAD.encode([0; 32]);
        let standard = format!(
            r#"{{"version":1,"origin":"{ORIGIN}","spkiSha256":"{token}","grant":"{token}"}}"#
        );
        let reply = |envelope: &str| {
            [
                vec![0x81],
                id.as_bytes().to_vec(),
                envelope.as_bytes().to_vec(),
            ]
            .concat()
        };
        assert!(grant(&reply(&standard), &profile).is_ok());
        for malformed in [
            standard.replace("version\":1", "version\":2"),
            standard.replacen("\"version\":1,", "\"version\":1,\"version\":1,", 1),
            standard.replacen("\"version\":1,", "\"unknown\":1,\"version\":1,", 1),
            standard.replace(ORIGIN, "https://127.0.0.1:19998"),
            standard.replace(&format!("spkiSha256\":\"{token}"), "spkiSha256\":\"bogus"),
            standard.replace(&format!("grant\":\"{token}"), "grant\":\"bogus"),
            format!("{standard} "),
        ] {
            assert!(grant(&reply(&malformed), &profile).is_err());
        }
    }
}
