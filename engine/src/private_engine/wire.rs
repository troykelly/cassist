// SPDX-License-Identifier: Apache-2.0
//! The independent, capabilities-only engine wire codec. No authority is
//! acquired from a frame; only the installed connection binding may match it.
use crate::session_control::{MAX_QUEUE, MAX_SESSIONS};
use serde::{Deserialize, Serialize};

pub(super) const PROTOCOL: &str = "cassist.engine.capabilities.v1";
pub(super) const MAX_FRAME: usize = 512;
const MAX_TIMEOUT_MS: u16 = 5_000;
const _: () = assert!(MAX_SESSIONS > 0 && MAX_SESSIONS <= 32 && MAX_QUEUE > 0 && MAX_QUEUE <= 128);

pub(super) fn token(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) struct Binding {
    route: String,
    generation: String,
    instance: String,
    lease: String,
}

impl Binding {
    pub(super) fn new(route: &str, generation: &str, instance: &str, lease: &str) -> Option<Self> {
        (token(route, 16, 96)
            && token(generation, 16, 96)
            && token(instance, 1, 64)
            && token(lease, 16, 96))
        .then(|| Self {
            route: route.into(),
            generation: generation.into(),
            instance: instance.into(),
            lease: lease.into(),
        })
    }

    pub(super) fn read(&self, text: &str, high: u32) -> Option<(u32, u16)> {
        if text.len() > MAX_FRAME || !text.bytes().all(|b| (b' '..=b'~').contains(&b)) {
            return None;
        }
        let read: Read<'_> = serde_json::from_str(text).ok()?;
        if read.v != 1
            || read.kind != "private-read"
            || read.op != "engine.capabilities"
            || read.route != self.route
            || read.generation != self.generation
            || read.instance != self.instance
            || read.lease != self.lease
            || read.id <= high
            || !(1..=MAX_TIMEOUT_MS).contains(&read.timeout_ms)
        {
            return None;
        }
        // Exact spelling (including key order) rather than permissive JSON.
        (serde_json::to_string(&read).ok()?.as_bytes() == text.as_bytes())
            .then_some((read.id, read.timeout_ms))
    }

    pub(super) fn result(&self, id: u32) -> Option<String> {
        if id == 0 {
            return None;
        }
        let result = serde_json::to_string(&Reply {
            v: 1,
            kind: "private-result",
            route: &self.route,
            generation: &self.generation,
            instance: &self.instance,
            lease: &self.lease,
            id,
            max_sessions: MAX_SESSIONS,
            max_queue_entries: MAX_QUEUE,
        })
        .ok()?;
        (result.len() <= MAX_FRAME).then_some(result)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Read<'a> {
    v: u8,
    #[serde(rename = "type")]
    kind: &'a str,
    route: &'a str,
    generation: &'a str,
    instance: &'a str,
    lease: &'a str,
    id: u32,
    op: &'a str,
    timeout_ms: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reply<'a> {
    v: u8,
    #[serde(rename = "type")]
    kind: &'static str,
    route: &'a str,
    generation: &'a str,
    instance: &'a str,
    lease: &'a str,
    id: u32,
    max_sessions: usize,
    max_queue_entries: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: &str = r#"{"v":1,"type":"private-read","route":"synthetic_route_a","generation":"synthetic_generation_a","instance":"synthetic_node","lease":"1_synthetic_lease_a","id":4294967295,"op":"engine.capabilities","timeoutMs":5000}"#;
    const REPLY: &str = r#"{"v":1,"type":"private-result","route":"synthetic_route_a","generation":"synthetic_generation_a","instance":"synthetic_node","lease":"1_synthetic_lease_a","id":4294967295,"maxSessions":32,"maxQueueEntries":128}"#;

    #[test]
    fn interchange_and_binding() {
        let b = Binding::new(
            "synthetic_route_a",
            "synthetic_generation_a",
            "synthetic_node",
            "1_synthetic_lease_a",
        )
        .unwrap();
        assert_eq!(b.read(READ, 1), Some((u32::MAX, 5000)));
        assert_eq!(b.read(READ, u32::MAX), None);
        assert_eq!(b.result(u32::MAX).as_deref(), Some(REPLY));
        for (from, to) in [
            ("5000", "5001"),
            ("5000", "0"),
            ("4294967295", "4294967296"),
            ("4294967295", "4294967295.0"),
            ("route_a", "route_b"),
            ("generation_a", "generation_b"),
            ("lease_a", "lease_b"),
            ("synthetic_node", "synthetic_other"),
            ("synthetic_node", r"synthetic_\u006eode"),
            (r#""v":1"#, r#""v":1,"v":1"#),
            (r#""v":1"#, r#""v":1, "foo":0"#),
            ("engine.capabilities", "session.command"),
        ] {
            assert_eq!(b.read(&READ.replace(from, to), 0), None);
        }
        assert_eq!(b.read(&format!("{READ} "), 0), None);
        assert_eq!(b.read(&format!("{READ}{}", " ".repeat(MAX_FRAME)), 0), None);
        assert_eq!(b.read(REPLY, 0), None);
    }
}
