// SPDX-License-Identifier: Apache-2.0
//! Linux-only process adapter; authorization and provisioning belong to the caller.

use crate::supervisor_boot::{activation, prepare, Running, DEADLINE};
use nix::{
    fcntl::OFlag,
    sys::signal::{SigSet, Signal as UnixSignal},
};
use socket2::{Socket, Type};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd, RawFd},
        unix::{fs::OpenOptionsExt, net::UnixStream},
    },
    path::Path,
    process::ExitStatus,
};
use tokio::{
    signal::unix::{signal, Signal, SignalKind},
    time::timeout,
};

#[path = "supervisor_entry/custody.rs"]
mod custody;

pub(crate) use custody::run as run_custody;
pub(crate) use custody::run_local_wave;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

// This entry point is single-threaded before it creates a runtime. The scan
// sees its own read_dir fd; after dropping the iterator that fd must be gone.
fn check_inherited_fds_except(owned: RawFd) -> io::Result<()> {
    if owned <= 2 {
        return Err(invalid());
    }
    let path = Path::new("/proc/self/fd");
    let mut extra = None;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let fd = entry
            .file_name()
            .to_str()
            .ok_or_else(invalid)?
            .parse::<RawFd>()
            .map_err(|_| invalid())?;
        if fd > 2 && fd != owned && extra.replace(fd).is_some() {
            return Err(invalid());
        }
    }
    let extra = extra.ok_or_else(invalid)?;
    match fs::symlink_metadata(path.join(extra.to_string())) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(invalid()),
    }
    for fd in 0..=2 {
        fs::symlink_metadata(path.join(fd.to_string()))?;
    }
    Ok(())
}

struct Input(UnixStream);

impl Drop for Input {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

fn credential() -> io::Result<Input> {
    // Atomic CLOEXEC duplicate. The original stdin is replaced by the child
    // request pipe at spawn; shutdown retires the underlying connection itself.
    let socket = Socket::from(io::stdin().as_fd().try_clone_to_owned()?);
    if socket.r#type()? != Type::STREAM
        || !socket.local_addr()?.is_unix()
        || !socket.peer_addr()?.is_unix()
    {
        return Err(invalid());
    }
    let input = Input(UnixStream::from(OwnedFd::from(socket)));
    if !input.0.local_addr()?.is_unnamed() || !input.0.peer_addr()?.is_unnamed() {
        return Err(invalid());
    }
    input.0.set_nonblocking(true)?;
    Ok(input)
}

pub(crate) fn read_public_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    // Trusted caller protects path ancestors and immutable file contents.
    if !path.is_absolute() {
        return Err(invalid());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_NOCTTY).bits())
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !(1..=limit as u64).contains(&meta.len()) {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(limit + 1);
    file.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(invalid());
    }
    Ok(bytes)
}

struct Signals {
    terminate: Signal,
    interrupt: Signal,
    child: Signal,
}

impl Signals {
    fn new() -> io::Result<Self> {
        let mask = SigSet::thread_get_mask()?;
        if [UnixSignal::SIGTERM, UnixSignal::SIGINT, UnixSignal::SIGCHLD]
            .into_iter()
            .any(|sig| mask.contains(sig))
        {
            return Err(invalid());
        }
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            child: signal(SignalKind::child())?,
        })
    }
}

async fn stop(terminate: &mut Signal, interrupt: &mut Signal) {
    tokio::select! { _ = terminate.recv() => {}, _ = interrupt.recv() => {} }
}

async fn wait(running: &mut Running, child: &mut Signal) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = running.try_wait()? {
            return Ok(status);
        }
        child.recv().await.ok_or_else(invalid)?;
    }
}

async fn stop_child(running: &mut Running, child: &mut Signal) -> io::Result<()> {
    if running.try_wait()?.is_some() {
        return Err(invalid());
    }
    running.close_request();
    match timeout(DEADLINE, wait(running, child)).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(_)) => Err(invalid()),
        Ok(Err(err)) => Err(err),
        Err(_) => {
            // Only this supervisor reaps the exact child. In a normal kernel,
            // SIGKILL makes the child waitable; no periodic wake or PID search.
            running.kill()?;
            wait(running, child).await?;
            Err(io::ErrorKind::TimedOut.into())
        }
    }
}

pub(crate) fn run(path: &Path) -> io::Result<()> {
    let input = credential()?;
    // Check before creating the runtime, with only the known CLOEXEC input
    // duplicate alive in addition to standard descriptors.
    let fd = input.0.as_fd().as_raw_fd();
    check_inherited_fds_except(fd)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?
        .block_on(run_inner(path, input))
}

async fn run_inner(path: &Path, input: Input) -> io::Result<()> {
    let Signals {
        mut terminate,
        mut interrupt,
        mut child,
    } = Signals::new()?;
    let bytes = read_public_file(path, activation::MAX_MANIFEST)?;
    let credential = tokio::net::UnixStream::from_std(input.0.try_clone()?)?;
    let auth = activation::from_trusted_context(Path::new("/proc/self/exe"), &bytes, credential)?;
    let (exe, frame) = tokio::select! {
        biased;
        _ = stop(&mut terminate, &mut interrupt) => return Ok(()),
        prepared = prepare(auth, |_| {}) => prepared?,
    };
    drop(input);
    tokio::select! {
        biased;
        _ = stop(&mut terminate, &mut interrupt) => return Ok(()),
        _ = std::future::ready(()) => {},
    }
    let mut running = Running::spawn(exe, |command| command.spawn())?;
    let started = tokio::select! {
        biased;
        _ = stop(&mut terminate, &mut interrupt) => false,
        result = running.ack(frame, std::future::ready(())) => {
            if let Err(err) = result {
                let _ = stop_child(&mut running, &mut child).await;
                return Err(err);
            }
            true
        },
    };
    if started {
        tokio::select! {
            biased;
            _ = stop(&mut terminate, &mut interrupt) => {},
            status = wait(&mut running, &mut child) => {
                status?;
                return Err(invalid());
            },
        }
    }
    stop_child(&mut running, &mut child).await
}

#[cfg(test)]
#[test]
fn duplicate_must_not_fill_a_missing_standard_descriptor() {
    for fd in 0..=2 {
        assert_eq!(
            check_inherited_fds_except(fd).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
