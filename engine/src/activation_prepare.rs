// SPDX-License-Identifier: Apache-2.0
//! Offline public activation profile preparation. No authority or provider.

use crate::{supervisor_boot::activation, supervisor_entry::read_public_file};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::{
    ffi::OsStr,
    io::{self, Write},
    net::SocketAddr,
    path::Path,
};

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub(crate) fn run(args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let mut args = args;
    let address = args.next().ok_or_else(invalid)?;
    let origin = args.next().ok_or_else(invalid)?;
    let leaf = args.next().ok_or_else(invalid)?;
    let pin = args.next().ok_or_else(invalid)?;
    if args.next().is_some() {
        return Err(invalid());
    }
    let address_text = text(&address, 128)?;
    let address: SocketAddr = address_text.parse().map_err(|_| invalid())?;
    if address.port() == 0 || address.to_string() != address_text {
        return Err(invalid());
    }
    let origin = text(&origin, 267)?;
    let pin_text = text(&pin, 43)?;
    let pin: [u8; 32] = URL_SAFE_NO_PAD
        .decode(pin_text)
        .map_err(|_| invalid())?
        .try_into()
        .map_err(|_| invalid())?;
    if URL_SAFE_NO_PAD.encode(pin) != pin_text {
        return Err(invalid());
    }
    let leaf = read_public_file(Path::new(&leaf), 8192)?;
    cassist_engine::lan_service::validate_public_identity(address, origin, &leaf, pin_text)?;
    let bytes = activation::encode(address, origin, &leaf, pin)?;
    let mut output = io::stdout().lock();
    output.write_all(&bytes)?;
    output.flush()
}

fn text(value: &OsStr, limit: usize) -> io::Result<&str> {
    let value = value.to_str().ok_or_else(invalid)?;
    if !(1..=limit).contains(&value.len()) {
        return Err(invalid());
    }
    Ok(value)
}
