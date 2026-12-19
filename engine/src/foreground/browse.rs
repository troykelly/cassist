// SPDX-License-Identifier: Apache-2.0
use super::{field, invalid, text, DEADLINE};
use cassist_engine::{
    audiobookshelf::{Client, Id},
    lan_service::{LibraryAccount, LibraryAdapter, LibraryCatalog},
    url_source::{HttpsTrust, OriginRule},
};
use std::{io, net::IpAddr, sync::Arc};
use url::Url;

pub(super) const VERSION: u8 = 2;
pub(super) const MAX_BOOTSTRAP: usize = 27 * 1024;
pub(super) const ACCOUNT: &str = "foregroundBooks";

pub(super) fn catalog(mut fields: &[u8]) -> io::Result<LibraryCatalog> {
    let origin = text(field(&mut fields, 267)?)?;
    let ip: IpAddr = text(field(&mut fields, 45)?)?
        .parse()
        .map_err(|_| invalid())?;
    let trust = field(&mut fields, 8192)?;
    let bearer = text(field(&mut fields, 2041)?)?;
    let root = text(field(&mut fields, 128)?)?;
    if !fields.is_empty() {
        return Err(invalid());
    }
    // This is one provisioned HTTPS ABS origin, not a general URL source. No
    // prefix, API path, query, credentials in the authority, or alternate form.
    let parsed = Url::parse(origin).map_err(|_| invalid())?;
    if parsed.scheme() != "https" || parsed.origin().ascii_serialization() != origin {
        return Err(invalid());
    }
    let rule = OriginRule::new(origin, ip).map_err(|_| invalid())?;
    let trust = HttpsTrust::from_der(&[trust]).map_err(|_| invalid())?;
    let root = Id::new(root).map_err(|_| invalid())?;
    let client = Client::authorize(origin, rule, trust, bearer, DEADLINE).map_err(|_| invalid())?;
    let account = LibraryAccount::new(
        ACCOUNT,
        "Books",
        LibraryAdapter::Audiobookshelf {
            client: Arc::new(client),
            roots: vec![root],
        },
    )
    .map_err(|_| invalid())?;
    LibraryCatalog::new(vec![account]).map_err(|_| invalid())
}
