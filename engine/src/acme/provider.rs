// SPDX-License-Identifier: Apache-2.0
//! DNS providers. A new one is one file beside `cloudflare.rs`, with a [`Kind`] in it,
//! its `mod` line, and one entry in [`KINDS`]. The set-up screens draw its form from that.

use super::{
    https::Https,
    problem::Failure,
    store::{self, Record, Values},
};
use serde::Serialize;
use std::{future::Future, pin::Pin};

mod cloudflare;

pub(super) const KINDS: &[Kind] = &[cloudflare::KIND];

pub(super) type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, Failure>> + Send + 'a>>;

/// What a provider has to be able to do. Each finds the zone of the name itself. A
/// failure names a code that fits, and never repeats what the provider sent.
pub(super) trait Provider: Send + Sync {
    /// All records with this name and kind. Fails with `ZoneNotFound` or `TokenRefused`
    /// if nothing could be written there.
    fn list<'a>(&'a self, name: &'a str, kind: store::Kind) -> Answer<'a, Vec<Found>>;
    /// Adds a record beside the others, and returns its number. One that is there
    /// already is a success.
    fn add<'a>(&'a self, record: &'a Record) -> Answer<'a, Option<String>>;
    /// Removes exactly this record and no other. If its number is known, that must fit
    /// too. One that is gone, or that somebody changed, is a success.
    fn remove<'a>(&'a self, record: &'a Record, number: Option<&'a str>) -> Answer<'a, ()>;
}

pub(super) struct Found {
    pub(super) number: String,
    pub(super) value: String,
}

/// Describes a provider for the set-up screens.
#[derive(Serialize)]
pub struct Kind {
    pub id: &'static str,
    pub name: &'static str,
    /// What the owner must know before he enters anything.
    pub warning: &'static str,
    pub fields: &'static [Field],
    #[serde(skip)]
    pub(super) make: fn(&Values, Https, Option<&str>) -> Box<dyn Provider>,
}

/// One field, in the form of `stream-setup-contract.md`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    pub key: &'static str,
    /// `text` or `secret`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub required: bool,
    pub max_bytes: usize,
}

impl Field {
    /// One line of visible ASCII characters, as all keys and tokens are.
    pub(super) fn accepts(&self, value: &str) -> bool {
        (1..=self.max_bytes).contains(&value.len())
            && value.bytes().all(|byte| byte.is_ascii_graphic())
    }

    pub(super) fn is_secret(&self) -> bool {
        self.kind == "secret"
    }
}

pub(super) fn find(id: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.id == id)
}
