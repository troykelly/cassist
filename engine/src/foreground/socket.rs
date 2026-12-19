// SPDX-License-Identifier: Apache-2.0
use super::{bootstrap, commands, expired, invalid, DEADLINE};
use socket2::{Socket, Type};
use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
};
use tokio::time::timeout;

fn endpoint(fd: OwnedFd) -> io::Result<UnixStream> {
    let socket = Socket::from(fd);
    if socket.r#type()? != Type::STREAM
        || !socket.local_addr()?.is_unix()
        || !socket.peer_addr()?.is_unix()
    {
        return Err(invalid());
    }
    let socket = UnixStream::from(OwnedFd::from(socket));
    // Shape and connectedness are not authentication. The launcher owns the
    // delegation and must keep both ends private.
    if !socket.local_addr()?.is_unnamed() || !socket.peer_addr()?.is_unnamed() {
        return Err(invalid());
    }
    socket.set_nonblocking(true)?;
    Ok(socket)
}

pub(super) fn run(fd: OwnedFd) -> io::Result<()> {
    let socket = endpoint(fd)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?
        .block_on(async move {
            let mut stream = tokio::net::UnixStream::from_std(socket)?;
            let (mut input, mut output) = stream.split();
            let foreground = timeout(DEADLINE, bootstrap::<false>(&mut input))
                .await
                .map_err(|_| expired())??;
            let outcome = commands::<false>(&mut input, &mut output, &foreground).await;
            outcome.and(foreground.service.shutdown())
        })
}
