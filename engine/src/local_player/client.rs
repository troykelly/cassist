// SPDX-License-Identifier: Apache-2.0
//! Sends one command to the running server and prints its answer.

use super::library::MAX_NAME;
use super::protocol::{
    current_user, socket_directory, Request, Response, COMMAND_LIMIT, IO_LIMIT, MAX_REQUEST,
    MAX_RESPONSE, SOCKET,
};
use std::{borrow::Cow, io::Write};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

pub(super) fn run(request: &Request) -> Result<(), Cow<'static, str>> {
    let mut line = serde_json::to_vec(request).map_err(|_| "invalid_arguments")?;
    line.push(b'\n');
    if line.len() > MAX_REQUEST {
        return Err("request_too_large".into());
    }
    let user = current_user()?;
    let socket = socket_directory(false)?.join(SOCKET);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "client_io")?;
    // Allow for the server's own limits, plus a wait for a free connection.
    let limit = COMMAND_LIMIT + IO_LIMIT * 4;
    let answer = runtime.block_on(async {
        tokio::time::timeout(limit, exchange(&socket, &line, user))
            .await
            .map_err(|_| "timed_out")?
    })?;
    let mut response: Response = serde_json::from_slice(&answer).map_err(|_| "invalid_response")?;
    if let Some(error) = response.error.take() {
        return Err(error.into());
    }
    print(request, &response).map_err(|_| "client_io".into())
}

async fn exchange(
    socket: &std::path::Path,
    line: &[u8],
    user: u32,
) -> Result<Vec<u8>, &'static str> {
    let mut stream = UnixStream::connect(socket)
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => "not_running",
            std::io::ErrorKind::WouldBlock => "busy",
            _ => "client_io",
        })?;
    if stream.peer_cred().map_err(|_| "client_io")?.uid() != user {
        return Err("wrong_user");
    }
    stream.write_all(line).await.map_err(|_| "client_io")?;
    let mut answer = Vec::new();
    BufReader::new(stream.take(MAX_RESPONSE))
        .read_until(b'\n', &mut answer)
        .await
        .map_err(|_| "client_io")?;
    if answer.pop() != Some(b'\n') {
        return Err("invalid_response");
    }
    Ok(answer)
}

fn print(request: &Request, response: &Response) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    if let Some(status) = &response.status {
        serde_json::to_writer(&mut stdout, status)?;
        writeln!(stdout)?;
    }
    if let Some(listing) = &response.listing {
        // Print paths from the library root, ready to pass to `play` or `list`.
        let prefix = match request {
            Request::List { path: Some(path) } => format!("{}/", path.trim_end_matches('/')),
            _ => String::new(),
        };
        for entry in &listing.entries {
            let suffix = if entry.directory { "/" } else { "" };
            writeln!(stdout, "{prefix}{}{suffix}", entry.name)?;
        }
        let mut stderr = std::io::stderr().lock();
        if listing.truncated {
            writeln!(stderr, "list_truncated")?;
        }
        if listing.unsupported_names > 0 {
            writeln!(
                stderr,
                "unsupported_names {}: left out, because a name is not UTF-8, is longer than \
                 {MAX_NAME} bytes, or contains control or text-direction characters",
                listing.unsupported_names
            )?;
        }
    }
    stdout.flush()
}
