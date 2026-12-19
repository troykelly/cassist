// SPDX-License-Identifier: Apache-2.0
//! Map registered app bodies directly to typed local library reads, not HTTP.
use super::{
    http::Problem,
    library::{self, Browse, LibraryReply, Locator},
    State,
};
use crate::lan::{ControllerId, Secret};
use serde::{Deserialize, Deserializer};
use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Locators(VecDeque<(Instant, Locator)>);
impl Locators {
    const CAPACITY: usize = 128;
    const AGE: Duration = Duration::from_secs(300);

    fn expire(&mut self, now: Instant) {
        while self.0.front().is_some_and(|(expires, _)| *expires <= now) {
            self.0.pop_front();
        }
    }
    pub(super) fn get(&mut self, id: &str, now: Instant) -> Option<(Locator, Instant)> {
        self.expire(now);
        self.0
            .iter()
            .find(|(_, v)| v.id == id)
            .map(|(expires, v)| (v.clone(), *expires))
    }
    pub(super) fn publish(&mut self, page: Vec<Locator>, now: Instant) {
        self.expire(now);
        for item in page {
            if let Some(index) = self.0.iter().position(|(_, v)| v.id == item.id) {
                self.0.remove(index);
            }
            if self.0.len() == Self::CAPACITY {
                self.0.pop_front();
            }
            self.0.push_back((now + Self::AGE, item));
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Roots {
    provider_id: String,
    #[serde(default, deserialize_with = "present_string")]
    after: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Children {
    item_id: String,
    #[serde(default, deserialize_with = "present_string")]
    after: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Detail {
    item_id: String,
}

pub(super) fn parse_detail(body: &str) -> Result<String, &'static str> {
    let detail: Detail = serde_json::from_str(body).map_err(|_| "invalid_request")?;
    token(&detail.item_id, 22..=43)
        .then_some(detail.item_id)
        .ok_or("invalid_request")
}
fn present_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
fn token(s: &str, range: std::ops::RangeInclusive<usize>) -> bool {
    range.contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn parse(op: &str, body: &str) -> Result<Browse, &'static str> {
    let invalid = |_| "invalid_request";
    let (id, after, ctor): (_, _, fn(String, Option<String>) -> Browse) = match op {
        "library.providers" => {
            return serde_json::from_str::<Empty>(body)
                .map(|_| Browse::Providers)
                .map_err(invalid)
        }
        "library.roots" => {
            let r: Roots = serde_json::from_str(body).map_err(invalid)?;
            (r.provider_id, r.after, Browse::Roots)
        }
        "library.children" => {
            let r: Children = serde_json::from_str(body).map_err(invalid)?;
            (r.item_id, r.after, Browse::Children)
        }
        "library.detail"
        | "library.continue"
        | "library.versions"
        | "library.versiontracks"
        | "library.chapters"
        | "library.tracks"
        | "library.search"
        | "library.browseoptions"
        | "library.browse"
        | "library.facetvalues" => return Err("capability_unsupported"),
        _ => return Err("unsupported_operation"),
    };
    if !token(&id, 22..=43) || after.as_deref().is_some_and(|a| !token(a, 1..=128)) {
        return Err("invalid_request");
    }
    Ok(ctor(id, after))
}

pub(super) async fn dispatch(
    state: &State,
    bearer: &Secret,
    binding: (ControllerId, u64, [u8; 16]),
    request: Browse,
    deadline: tokio::time::Instant,
    detail: bool,
    locator: Option<(Locator, Instant)>,
) -> Result<LibraryReply, Problem> {
    if let (Browse::Children(_, after), Some((locator, expires))) = (&request, locator) {
        return library::nested_children(
            state,
            bearer,
            binding,
            locator,
            after.as_deref(),
            deadline.min(expires),
            detail,
        )
        .await;
    }
    library::dispatch_scoped(
        state,
        bearer,
        Ok(request),
        Some(binding),
        Some(deadline),
        detail,
    )
    .await
}
