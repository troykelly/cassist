// SPDX-License-Identifier: Apache-2.0
//! Private Linux activation input. This module supplies no source of authority.

use super::{invalid, AuthorizedLaunch, Credential, Profile, FIELD_LIMIT};
use std::{io, path::Path, str};
use tokio::net::UnixStream;

const V1: &[u8] = b"CASL\x01";
const MAX_ADDR: usize = 128;
const MAX_ORIGIN: usize = 267;
pub(crate) const MAX_MANIFEST: usize = V1.len() + 6 + MAX_ADDR + MAX_ORIGIN + FIELD_LIMIT + 32;

/// Called only by an independently authorized embedding context. Neither the
/// descriptor nor the manifest proves who approved this launch.
pub(crate) fn from_trusted_context<'a>(
    executable: &'a Path,
    manifest: &'a [u8],
    input: UnixStream,
) -> io::Result<AuthorizedLaunch<'a>> {
    // Own retirement before the first fallible validation, even if a copy of
    // this endpoint elsewhere survives closing the local descriptor.
    let credential = Credential(input);
    let profile = decode(executable, manifest)?;
    Ok(AuthorizedLaunch {
        profile,
        credential,
    })
}

pub(crate) fn decode<'a>(executable: &'a Path, manifest: &'a [u8]) -> io::Result<Profile<'a>> {
    if manifest.len() > MAX_MANIFEST || !executable.is_absolute() {
        return Err(invalid());
    }
    let mut bytes = manifest.strip_prefix(V1).ok_or_else(invalid)?;
    let address = str::from_utf8(take(&mut bytes, MAX_ADDR)?)
        .map_err(|_| invalid())?
        .parse::<std::net::SocketAddr>()
        .map_err(|_| invalid())?;
    if address.port() == 0 {
        return Err(invalid());
    }
    let origin = str::from_utf8(take(&mut bytes, MAX_ORIGIN)?).map_err(|_| invalid())?;
    let leaf = take(&mut bytes, FIELD_LIMIT)?;
    let expected_pin = bytes.try_into().map_err(|_| invalid())?;
    Ok(Profile {
        executable,
        address,
        origin,
        leaf,
        expected_pin,
    })
}

/// Encode the existing v1 wire representation, then check its exact decoded
/// fields. This establishes representation, not authority or key possession.
#[cfg_attr(test, allow(dead_code))] // This module is also included by the integration harness.
pub(crate) fn encode(
    address: std::net::SocketAddr,
    origin: &str,
    leaf: &[u8],
    pin: [u8; 32],
) -> io::Result<Vec<u8>> {
    let address_text = address.to_string();
    let mut bytes = Vec::with_capacity(MAX_MANIFEST);
    bytes.extend_from_slice(V1);
    for (field, limit) in [
        (address_text.as_bytes(), MAX_ADDR),
        (origin.as_bytes(), MAX_ORIGIN),
        (leaf, FIELD_LIMIT),
    ] {
        if !(1..=limit).contains(&field.len()) {
            return Err(invalid());
        }
        bytes.extend_from_slice(&(field.len() as u16).to_be_bytes());
        bytes.extend_from_slice(field);
    }
    bytes.extend_from_slice(&pin);
    let decoded = decode(Path::new("/proc/self/exe"), &bytes)?;
    if decoded.address != address
        || decoded.origin != origin
        || decoded.leaf != leaf
        || decoded.expected_pin != pin
    {
        return Err(invalid());
    }
    Ok(bytes)
}

fn take<'a>(bytes: &mut &'a [u8], limit: usize) -> io::Result<&'a [u8]> {
    let (len, data) = bytes.split_first_chunk::<2>().ok_or_else(invalid)?;
    let len = usize::from(u16::from_be_bytes(*len));
    if !(1..=limit).contains(&len) {
        return Err(invalid());
    }
    let (value, remainder) = data.split_at_checked(len).ok_or_else(invalid)?;
    *bytes = remainder;
    Ok(value)
}
