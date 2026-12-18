// SPDX-License-Identifier: Apache-2.0
use cassist_engine::{
    lan::{AccessList, ControllerId, GrantId, Permission},
    lan_service::LocalService,
};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use std::{
    fs::File,
    io,
    net::SocketAddr,
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, Interest},
    net::unix::pipe,
    time::timeout,
};
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const MAX_BOOTSTRAP: usize = 17 * 1024;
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
            serve(
                pipe::Receiver::from_file(input)?,
                pipe::Sender::from_file(output)?,
                closed,
            )
            .await
        })
}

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

async fn frame(input: &mut pipe::Receiver, first: u8, dst: &mut [u8]) -> io::Result<usize> {
    let mut header = [first, 0];
    input.read_exact(&mut header[1..]).await?;
    let len = usize::from(u16::from_be_bytes(header));
    if len == 0 || len > dst.len() {
        return Err(invalid());
    }
    input.read_exact(&mut dst[..len]).await?;
    Ok(len)
}

async fn bootstrap(input: &mut pipe::Receiver) -> io::Result<LocalService> {
    let mut bytes = Zeroizing::new(vec![0; MAX_BOOTSTRAP]);
    let first = input.read_u8().await?;
    let len = frame(input, first, &mut bytes).await?;
    let Some((&VERSION, mut fields)) = bytes[..len].split_first() else {
        return Err(invalid());
    };
    let address = text(field(&mut fields, 128)?)?
        .parse::<SocketAddr>()
        .map_err(|_| invalid())?;
    let origin = text(field(&mut fields, 267)?)?;
    let leaf = field(&mut fields, 8192)?;
    let key = field(&mut fields, 8192)?;
    if !fields.is_empty() || address.port() == 0 {
        return Err(invalid());
    }
    LocalService::bind(
        address,
        origin,
        CertificateDer::from(leaf.to_vec()),
        PrivatePkcs8KeyDer::from(key.to_vec()).into(),
    )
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

async fn reply(output: &mut pipe::Sender, code: u8, parts: &[&[u8]]) -> io::Result<()> {
    let len = 1 + parts.iter().map(|v| v.len()).sum::<usize>();
    if len > MAX_REPLY {
        return Err(invalid());
    }
    // One Linux pipe write, below PIPE_BUF even with the full envelope.
    let mut frame = Zeroizing::new([0; MAX_REPLY + 2]);
    frame[..2].copy_from_slice(&(len as u16).to_be_bytes());
    frame[2] = code;
    let mut at = 3;
    for part in parts {
        frame[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    }
    let written = timeout(DEADLINE, output.write(&frame[..at]))
        .await
        .map_err(|_| expired())??;
    if written != at {
        return Err(invalid());
    }
    Ok(())
}

async fn serve(
    mut input: pipe::Receiver,
    mut output: pipe::Sender,
    closed: pipe::Sender,
) -> io::Result<()> {
    let service = tokio::select! {
        biased;
        gone = reader_gone(&closed) => { gone?; return Err(invalid()); }
        ready = timeout(DEADLINE, bootstrap(&mut input)) => ready.map_err(|_| expired())??,
    };
    // All exits, including malformed frames and lost parent, cancel and join
    // the independent LAN worker before returning to main.
    let outcome = tokio::select! {
        biased;
        gone = reader_gone(&closed) => gone,
        done = commands(&mut input, &mut output, &service) => done,
    };
    outcome.and(service.shutdown())
}

async fn commands(
    input: &mut pipe::Receiver,
    output: &mut pipe::Sender,
    service: &LocalService,
) -> io::Result<()> {
    reply(output, 0x80, &[]).await?;
    let mut bytes = [0; MAX_COMMAND];
    loop {
        // No idle timer in the healthy case; the outer select notices reply
        // reader loss independently.
        let mut first = [0];
        if input.read(&mut first).await? == 0 {
            return Ok(());
        }
        let len = timeout(DEADLINE, frame(input, first[0], &mut bytes))
            .await
            .map_err(|_| expired())??;
        match &bytes[..len] {
            [1] => {
                let acl = AccessList::new(&[], &[], &[], &[]).map_err(|_| invalid())?;
                if let Ok(handoff) = service.issue_grant(Permission::Read, acl) {
                    let id = handoff.id.wire();
                    reply(output, 0x81, &[id.as_bytes(), &handoff.envelope]).await?;
                } else {
                    reply(output, 0xff, &[]).await?;
                }
            }
            [2, id @ ..] if id.len() == 22 => {
                let id = GrantId::parse(text(id)?).map_err(|_| invalid())?;
                let revoked = service.revoke_grant(id).map_err(|_| invalid())?;
                reply(output, 0x82, &[&[u8::from(revoked)]]).await?;
            }
            [3, id @ ..] if id.len() == 22 => {
                let id = ControllerId::parse(text(id)?).map_err(|_| invalid())?;
                let revoked = service.revoke_controller(id).map_err(|_| invalid())?;
                reply(output, 0x82, &[&[u8::from(revoked)]]).await?;
            }
            [4] => return Ok(()),
            _ => return Err(invalid()),
        }
    }
}
