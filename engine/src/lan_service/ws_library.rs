// SPDX-License-Identifier: Apache-2.0
//! Map registered app bodies directly to typed local library reads, not HTTP.
use super::{
    http::Problem,
    library::{self, Browse},
    State,
};
use crate::lan::{ControllerId, Secret};
use serde::{Deserialize, Deserializer};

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
) -> Result<serde_json::Value, Problem> {
    library::dispatch_scoped(state, bearer, Ok(request), Some(binding), Some(deadline)).await
}
