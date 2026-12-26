// SPDX-License-Identifier: Apache-2.0
use crate::io::{Reason, SECRET};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const INVALID: Reason = Reason::new("settings_invalid");
const NOT_LOCAL: Reason = Reason::new("address_not_local");
/// The token would travel over plain HTTP. Until these endpoints are behind the TLS of the
/// engine, they are only for this computer.
const NO_TLS: Reason = Reason::new("tls_needed");
const TOKEN: Reason = Reason::new("token_invalid");

#[derive(Clone)]
pub(super) struct Settings {
    pub address: SocketAddr,
    token: Zeroizing<String>,
    /// Bits per second. An input asks its sender for it.
    pub bitrate: u32,
    /// How long before its time a packet leaves. Only for an output.
    pub delay_ms: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    /// Of one network card.
    listen: IpAddr,
    #[serde(default)]
    port: u16,
    token: Option<String>,
    #[serde(default = "bitrate")]
    bitrate: u32,
    #[serde(default = "delay")]
    delay: u32,
}

fn bitrate() -> u32 {
    192
}

fn delay() -> u32 {
    200
}

/// Of this computer or its local network. An IPv4 address in the form of an IPv6 one is
/// never taken: nobody needs it here, and it gets past checks elsewhere.
pub(super) fn is_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            address.is_private() || address.is_loopback() || address.is_link_local()
        }
        IpAddr::V6(address) => {
            address == Ipv6Addr::LOCALHOST
                || address.is_unique_local()
                || address.is_unicast_link_local()
        }
    }
}

/// Whether an endpoint at the address `own` may send to `peer`, or listen to it. The loopback and
/// the network never mix. When these endpoints open to the network at home, only this changes.
pub(super) fn may_reach(own: IpAddr, peer: IpAddr) -> bool {
    is_local(peer) && own.is_ipv4() == peer.is_ipv4() && own.is_loopback() == peer.is_loopback()
}

impl Settings {
    /// A token that is left out stays as it is.
    pub fn read(settings: &Value, before: Option<&Self>) -> Result<Self, Reason> {
        // serde would name the wrong value, which can be the token. So its error ends here.
        let raw = Raw::deserialize(settings).map_err(|_| INVALID)?;
        if !is_local(raw.listen) {
            return Err(NOT_LOCAL);
        }
        if !raw.listen.is_loopback() {
            return Err(NO_TLS);
        }
        if (1..1024).contains(&raw.port) || !(64..=510).contains(&raw.bitrate) || raw.delay > 2_000
        {
            return Err(INVALID);
        }
        let token = match (raw.token, before) {
            (Some(token), _) => Zeroizing::new(token),
            (None, Some(before)) => before.token.clone(),
            (None, None) => return Err(TOKEN),
        };
        // RFC 6750, section 2.1, and long enough not to be guessed.
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte);
        if !(16..=256).contains(&token.len()) || !token.bytes().all(allowed) {
            return Err(TOKEN);
        }
        Ok(Self {
            address: SocketAddr::new(raw.listen, raw.port),
            token,
            bitrate: raw.bitrate * 1_000,
            delay_ms: raw.delay,
        })
    }

    /// Without the token.
    pub fn show(&self, path: &str, output: bool) -> Value {
        let mut shown = json!({
            "listen": self.address.ip(),
            "port": self.address.port(),
            "token": SECRET,
            "bitrate": self.bitrate / 1_000,
            "url": format!("http://{}{path}", self.address),
        });
        if output {
            shown["delay"] = self.delay_ms.into();
        }
        shown
    }

    pub fn same_token(&self, other: &Self) -> bool {
        self.admits(other.token.as_bytes())
    }

    pub fn admits(&self, token: &[u8]) -> bool {
        self.token.as_bytes().ct_eq(token).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN_TEXT: &str = "abcdefghijklmnop";

    #[test]
    fn listens_only_on_this_computer_without_tls() {
        for (address, local, result) in [
            ("127.0.0.1", true, None),
            ("::1", true, None),
            ("10.1.2.3", true, Some(NO_TLS)),
            ("192.168.1.1", true, Some(NO_TLS)),
            ("169.254.1.1", true, Some(NO_TLS)),
            ("fd00::1", true, Some(NO_TLS)),
            ("::ffff:10.0.0.1", false, Some(NOT_LOCAL)),
            ("::ffff:127.0.0.1", false, Some(NOT_LOCAL)),
            ("::127.0.0.1", false, Some(NOT_LOCAL)),
            ("64:ff9b::7f00:1", false, Some(NOT_LOCAL)),
            ("2002:7f00:1::", false, Some(NOT_LOCAL)),
            ("0.0.0.0", false, Some(NOT_LOCAL)),
            ("::", false, Some(NOT_LOCAL)),
            ("192.0.2.1", false, Some(NOT_LOCAL)),
            ("::ffff:192.0.2.1", false, Some(NOT_LOCAL)),
            ("2001:db8::1", false, Some(NOT_LOCAL)),
            ("224.0.0.1", false, Some(NOT_LOCAL)),
        ] {
            assert_eq!(is_local(address.parse().unwrap()), local, "{address}");
            let settings = json!({"listen": address, "token": TOKEN_TEXT});
            assert_eq!(Settings::read(&settings, None).err(), result, "{address}");
        }
    }

    #[test]
    fn keeps_the_loopback_and_the_network_apart() {
        for (own, peer, may) in [
            ("127.0.0.1", "127.0.0.1", true),
            ("127.0.0.1", "127.9.9.9", true),
            ("127.0.0.1", "192.168.1.5", false),
            ("127.0.0.1", "169.254.1.1", false),
            ("127.0.0.1", "::1", false),
            ("::1", "::1", true),
            ("::1", "fd00::5", false),
            ("::1", "fe80::5", false),
            ("::1", "::ffff:127.0.0.1", false),
            ("::1", "127.0.0.1", false),
            ("192.168.1.1", "192.168.1.5", true),
            ("192.168.1.1", "127.0.0.1", false),
            ("192.168.1.1", "192.0.2.1", false),
            ("fd00::1", "fd00::5", true),
            ("fd00::1", "::1", false),
            ("fd00::1", "::ffff:192.168.1.5", false),
            ("fd00::1", "2001:db8::1", false),
        ] {
            let address = |text: &str| text.parse::<IpAddr>().unwrap();
            assert_eq!(may_reach(address(own), address(peer)), may, "{own} {peer}");
        }
    }

    #[test]
    fn refuses_what_is_wrong() {
        for (key, value) in [
            ("port", json!(80)),
            ("port", json!(70_000)),
            ("bitrate", json!(63)),
            ("bitrate", json!(511)),
            ("delay", json!(2_001)),
            ("token", json!("short")),
            ("token", json!("with a space in the middle")),
            ("token", json!("a".repeat(257))),
            ("other", json!(1)),
        ] {
            let mut settings = json!({"listen": "127.0.0.1", "token": TOKEN_TEXT});
            settings[key] = value;
            assert!(Settings::read(&settings, None).is_err(), "{key}");
        }
    }

    #[test]
    fn keeps_the_token_and_never_shows_it() {
        let first = json!({"listen": "127.0.0.1", "token": TOKEN_TEXT});
        let first = Settings::read(&first, None).unwrap();
        let without = json!({"listen": "127.0.0.1", "bitrate": 96});
        assert!(Settings::read(&without, None).is_err());
        let second = Settings::read(&without, Some(&first)).unwrap();
        assert!(second.admits(TOKEN_TEXT.as_bytes()));
        assert!(!second.admits(b"abcdefghijklmnoq"));
        assert!(!second.admits(b""));
        assert_eq!(second.bitrate, 96_000);
        assert!(!second.show("/whep", true).to_string().contains(TOKEN_TEXT));
    }
}
