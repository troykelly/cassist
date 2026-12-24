// SPDX-License-Identifier: Apache-2.0
//! Cloudflare, with its API version 4. The token needs "DNS Write" (also shown as
//! "Zone, DNS, Edit") for one zone. No narrower one exists.

use super::{Answer, Field, Found, Kind, Provider};
use crate::acme::{
    dns::parents,
    https::{Call, Https, Reply},
    problem::{Code, Failure},
    store::{self, Hidden, Record},
    times,
};
use hyper::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use std::sync::{Mutex, PoisonError};
use url::Url;

pub(super) const KIND: Kind = Kind {
    id: "cloudflare",
    name: "Cloudflare",
    warning: "Whoever has this token can change every DNS record of this domain, and so \
              take over its websites and e-mail.",
    fields: &[Field {
        key: "token",
        kind: "secret",
        label: "API token",
        help: "Make one at Cloudflare under My Profile, API Tokens, with the permission \
               Zone, DNS, Edit, only for this domain.",
        required: true,
        max_bytes: 256,
    }],
    make: |values, https, base| {
        Box::new(Cloudflare {
            https,
            base: base.unwrap_or(API).to_owned(),
            token: values.get("token").cloned().unwrap_or_default(),
            known: Mutex::default(),
        })
    },
};

const API: &str = "https://api.cloudflare.com/client/v4";
/// If it does not say how long. Its limit counts over five minutes.
const LIMITED: u64 = 5 * times::MINUTE;

struct Cloudflare {
    https: Https,
    base: String,
    token: Hidden,
    /// The last name, and the path of its records.
    known: Mutex<Option<(String, String)>>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
}

#[derive(Deserialize)]
struct Zone {
    id: String,
    name: String,
    #[serde(default)]
    status: String,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: String,
}

/// Its IDs go into a path.
fn is_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// It shows a TXT record in quotation marks, and older ones without.
fn plain(kind: store::Kind, content: &str) -> &str {
    let inner = content
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'));
    inner
        .filter(|_| kind == store::Kind::Txt)
        .unwrap_or(content)
}

impl Cloudflare {
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Result<Option<T>, Failure> {
        let mut url =
            Url::parse(&format!("{}{path}", self.base)).map_err(|_| Code::ProviderFailed)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let call = Call {
            method,
            url: url.as_str(),
            bearer: Some(self.token.show()),
            body: body.map(|body| ("application/json", body.to_string())),
        };
        let reply = self
            .https
            .send(call)
            .await
            .map_err(|failure| match failure.code {
                // Says that of an answer that is too long.
                Code::AuthorityFailed => Code::ProviderFailed.into(),
                _ => failure,
            })?;
        check(&reply, path == "/zones")?;
        let envelope: Envelope<T> =
            serde_json::from_slice(&reply.body).map_err(|_| Code::ProviderFailed)?;
        if !envelope.success {
            return Err(Code::ProviderFailed.into());
        }
        Ok(envelope.result)
    }

    /// The path of the records of the zone that `name` is in.
    async fn records(&self, name: &str) -> Result<String, Failure> {
        let known = || self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, path)) = known().as_ref().filter(|(known, _)| known == name) {
            return Ok(path.clone());
        }
        for candidate in parents(name).filter(|name| !name.starts_with('_')) {
            let found: Option<Vec<Zone>> = self
                .call(Method::GET, "/zones", &[("name", candidate)], None)
                .await?;
            let found = found.unwrap_or_default();
            let mut zones = found
                .into_iter()
                .filter(|zone| zone.name == candidate && is_id(&zone.id))
                .collect::<Vec<_>>();
            // Two accounts can have the same one, but only one is in use.
            zones.sort_by_key(|zone| zone.status != "active");
            if let Some(zone) = zones.first() {
                let path = format!("/zones/{}/dns_records", zone.id);
                *known() = Some((name.to_owned(), path.clone()));
                return Ok(path);
            }
        }
        Err(Code::ZoneNotFound.into())
    }

    async fn entries(
        &self,
        records: &str,
        name: &str,
        kind: store::Kind,
    ) -> Result<Vec<Entry>, Failure> {
        let query = [("name", name), ("type", kind.word()), ("per_page", "100")];
        let found: Option<Vec<Entry>> = self.call(Method::GET, records, &query, None).await?;
        // Never trust its filter with what gets removed.
        let mut found = found.unwrap_or_default();
        found.retain(|entry| {
            entry.kind == kind.word() && entry.name.eq_ignore_ascii_case(name) && is_id(&entry.id)
        });
        Ok(found)
    }
}

/// `is_first`: the call that shows whether the token works at all.
fn check(reply: &Reply, is_first: bool) -> Result<(), Failure> {
    let code = match reply.status {
        status if status.is_success() => return Ok(()),
        StatusCode::TOO_MANY_REQUESTS => {
            // What the clock says does not matter for seconds, and a date is not used.
            return Err(Failure {
                code: Code::RateLimited,
                wait: Some(reply.wait(u64::MAX).unwrap_or(LIMITED).max(times::MINUTE)),
            });
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Code::TokenRefused,
        // Its answer to a token that does not even look like one.
        StatusCode::BAD_REQUEST if is_first => Code::TokenRefused,
        status if status.is_client_error() => Code::ProviderRefused,
        _ => Code::ProviderFailed,
    };
    Err(code.into())
}

impl Provider for Cloudflare {
    fn list<'a>(&'a self, name: &'a str, kind: store::Kind) -> Answer<'a, Vec<Found>> {
        Box::pin(async move {
            let records = self.records(name).await?;
            let entries = self.entries(&records, name, kind).await?;
            let found = entries.into_iter().map(|entry| Found {
                value: plain(kind, &entry.content).to_owned(),
                number: entry.id,
            });
            Ok(found.collect())
        })
    }

    fn add<'a>(&'a self, record: &'a Record) -> Answer<'a, Option<String>> {
        Box::pin(async move {
            let records = self.records(&record.name).await?;
            let there = self.entries(&records, &record.name, record.kind).await?;
            let mut there = there.into_iter();
            let there = there.find(|entry| plain(record.kind, &entry.content) == record.value);
            if let Some(there) = there {
                return Ok(Some(there.id));
            }
            let is_proof = record.kind == store::Kind::Txt;
            let content = match is_proof {
                true => format!("\"{}\"", record.value),
                false => record.value.clone(),
            };
            let mut body = json!({
                "type": record.kind.word(), "name": record.name, "content": content,
                "ttl": if is_proof { 60 } else { 300 },
            });
            if !is_proof {
                // Its proxy could never reach an address at home.
                body["proxied"] = json!(false);
            }
            let added: Option<Entry> = self.call(Method::POST, &records, &[], Some(body)).await?;
            Ok(added.map(|entry| entry.id).filter(|id| is_id(id)))
        })
    }

    fn remove<'a>(&'a self, record: &'a Record, number: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async move {
            let records = self.records(&record.name).await?;
            for entry in self.entries(&records, &record.name, record.kind).await? {
                let is_it = plain(record.kind, &entry.content) == record.value
                    && number.is_none_or(|number| number == entry.id);
                if !is_it {
                    continue;
                }
                let path = format!("{records}/{}", entry.id);
                let gone = self
                    .call::<serde_json::Value>(Method::DELETE, &path, &[], None)
                    .await;
                if let Err(failure) = gone {
                    // Perhaps somebody else was faster.
                    let left = self.entries(&records, &record.name, record.kind).await?;
                    if left.iter().any(|left| left.id == entry.id) {
                        return Err(failure);
                    }
                }
            }
            Ok(())
        })
    }
}
