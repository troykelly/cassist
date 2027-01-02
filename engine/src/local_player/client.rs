// SPDX-License-Identifier: Apache-2.0
//! Sends one command to the running server and prints its answer.
//! The answers about pairing are printed by `owner`.

use super::confirm::{confirm, Question};
use super::library::{Listing, MAX_NAME};
use super::protocol::{
    current_user, socket_directory, Request, Response, COMMAND_LIMIT, IO_LIMIT, MAX_REQUEST,
    MAX_RESPONSE, SOCKET,
};
use std::{borrow::Cow, io::Write};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use zeroize::Zeroizing;

pub(super) fn run(request: &Request) -> Result<(), Cow<'static, str>> {
    let mut response = ask(request)?;
    if let Some(error) = response.error.take() {
        if let (Request::Play { .. }, Some(listing)) = (request, &response.listing) {
            let _ = print_warnings(listing);
        }
        return Err(error.into());
    }
    print(request, &response).map_err(|_| "client_io".into())
}

/// The answer of the server, which can hold an error.
pub(crate) fn ask(request: &Request) -> Result<Response, &'static str> {
    let mut line = serde_json::to_vec(request).map_err(|_| "invalid_arguments")?;
    line.push(b'\n');
    if line.len() > MAX_REQUEST {
        return Err("request_too_large");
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
    // Say nothing about the content: it can hold a pairing code.
    serde_json::from_slice(&answer).map_err(|_| "invalid_response")
}

async fn exchange(
    socket: &std::path::Path,
    line: &[u8],
    user: u32,
) -> Result<Zeroizing<Vec<u8>>, &'static str> {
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
    let answer = read_line((&mut stream).take(MAX_RESPONSE)).await?;
    let Ok(question) = serde_json::from_slice::<Question>(&answer) else {
        return Ok(answer);
    };
    let directory = socket.parent().ok_or("client_io")?;
    confirm(directory, &question, user).map_err(|_| "owner_not_confirmed")?;
    stream.write_all(b"\n").await.map_err(|_| "client_io")?;
    read_line((&mut stream).take(MAX_RESPONSE)).await
}

/// Reads one line. It can hold a pairing code, so no unwiped copy may stay in a
/// buffer that was outgrown.
async fn read_line(
    mut source: impl tokio::io::AsyncRead + Unpin,
) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    let mut answer = Zeroizing::new(Vec::with_capacity(8 * 1024));
    loop {
        let known = answer.len();
        if known == answer.capacity() {
            let mut larger = Zeroizing::new(Vec::with_capacity(known * 2));
            larger.extend_from_slice(&answer);
            answer = larger;
        }
        let read = source.read_buf(&mut *answer).await;
        if read.map_err(|_| "client_io")? == 0 {
            return Err("invalid_response");
        }
        if let Some(end) = answer[known..].iter().position(|byte| *byte == b'\n') {
            answer.truncate(known + end);
            return Ok(answer);
        }
    }
}

const VOLUME_UNREAD: &str = "\
Cassist does not know the volume you had set, so it starts quietly.
Set the volume again: cassist-engine player volume NUMBER, from 0 to 100.
";

fn print(request: &Request, response: &Response) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    if let Some(status) = &response.status {
        serde_json::to_writer(&mut stdout, status)?;
        writeln!(stdout)?;
        if status.volume_unread == Some(true) {
            stdout.flush()?;
            // Also only for people.
            let _ = std::io::stderr().write_all(VOLUME_UNREAD.as_bytes());
        }
        if let Some(lan) = &status.lan {
            stdout.flush()?;
            // An extra for people. Programs read the line above, which is out.
            let text = super::owner::lan_status(lan);
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
    }
    if let Some(timer) = response.timer {
        writeln!(stdout, "{timer}")?;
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
        print_warnings(listing)?;
    }
    stdout.flush()
}

fn print_warnings(listing: &Listing) -> std::io::Result<()> {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(source: &[u8]) -> Result<Vec<u8>, &'static str> {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(read_line(source))
            .map(|line| line.to_vec())
    }

    #[test]
    fn reads_one_line_of_any_length() {
        for length in [0, 1, 8_191, 8_192, 8_193, 100_000] {
            let text = vec![b'x'; length];
            assert_eq!(line(&[&text[..], b"\nmore\n"].concat()), Ok(text.clone()));
            assert_eq!(line(&text), Err("invalid_response"));
        }
    }
}
