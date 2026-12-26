// SPDX-License-Identifier: Apache-2.0
//! The messages of pairing, in both directions (§11.14 and §11.15).

use super::{
    json::{integer, plain, Fault, Json},
    object, words, Raw, Result, Secret, Set, Text, Word,
};

words! {
    pub enum Method {
        DynamicCode = "dynamic_pairing_code",
        Psk = "pairing_psk",
        StaticCode = "static_pairing_code",
    }
}

words! {
    /// How a device shows a code that it has just made.
    pub enum CodeFormat {
        Digits = "digits",
        QrCode = "qr_code",
    }
}

words! {
    pub enum OutChannel {
        Display = "display",
        Speaker = "speaker",
    }
}

words! {
    /// Where the owner finds a lasting secret.
    pub enum Location {
        Device = "device",
        Leaflet = "leaflet",
        Operator = "operator",
    }
}

object! {
    /// The ways of pairing that a client offers now. Others are left out without a look at them.
    #[derive(Default)]
    pub struct Methods {
        /// Every client has this one.
        need pairing_psk: Lasting = Lasting::inner,
        may static_pairing_code: Lasting = Lasting::inner,
        /// Never without a way that is known here.
        known dynamic_pairing_code: Dynamic = |way| {
            let way = Dynamic::inner(way)?;
            Ok(Some(way).filter(|way| !way.out_channels.is_empty() && !way.formats.is_empty()))
        },
    }
}

object! {
    /// A secret that stays the same.
    #[derive(Default)]
    pub struct Lasting {
        may locations: Set<Location> = Set::known,
    }
}

object! {
    /// A code for each pairing.
    pub struct Dynamic {
        need out_channels: Set<OutChannel> = Set::known,
        need formats: Set<CodeFormat> = Set::known,
    }
}

impl Methods {
    pub fn has(&self, method: Method) -> bool {
        match method {
            Method::Psk => true,
            Method::StaticCode => self.static_pairing_code.is_some(),
            Method::DynamicCode => self.dynamic_pairing_code.is_some(),
        }
    }
}

object! {
    /// `pairing` in `server/activate`: the way that the server has chosen.
    #[derive(Copy)]
    pub struct Choice {
        need method: Method = Method::read,
        may format: CodeFormat = CodeFormat::read,
    } needs {
        format: |choice| choice.method == Method::DynamicCode,
    }
}

/// How many times the server has asked for a pairing since the last handshake. Tells an answer
/// to an old one from an answer to the present one.
fn index(json: &Json) -> Result<u32> {
    integer(0..=u32::MAX.into())(json).map(|index| index as u32)
}

object! {
    /// The client waits for somebody to do something at the device.
    pub struct Pending {
        need pairing_index: u32 = index,
        /// What to do. Anybody can have written it: show it as words of the device.
        may message: Text = plain(200),
    }
}

object! {
    pub struct ClientInit {
        need pairing_index: u32 = index,
        /// Only with a dynamic code. Whoever chose the way knows whether it has to be there.
        may commit_b as "commit_B": Raw<32> = Raw::read,
    }
}

object! {
    pub struct ServerInit {
        /// Only in the first round.
        may nonce_a as "nonce_A": Raw<32> = Raw::read,
    }
}

object! {
    pub struct ServerAuth {
        need pake_msg_1: Raw<32> = Raw::read,
    }
}

object! {
    pub struct ClientAuth {
        need pake_msg_2: Raw<32> = Raw::read,
    }
}

object! {
    /// Compare it in constant time.
    pub struct ServerConfirm {
        need server_kc: Raw<64> = Raw::read,
    }
}

object! {
    /// The code was wrong, another round.
    pub struct Retry {}
}

object! {
    /// Compare it in constant time.
    pub struct ClientConfirm {
        need client_kc: Raw<64> = Raw::read,
        /// Only with a dynamic code.
        may wrapped_nonce_b as "wrapped_nonce_B": Raw<48> = Raw::read,
    }
}

object! {
    /// The new key, in one of two forms.
    pub struct ClientFinalize {
        /// Only where the connection itself is keyed by the pairing PSK.
        may long_term_psk: Secret = Secret::read,
        may wrapped_psk: Raw<48> = Raw::read,
    } check |key| key.long_term_psk.is_some() != key.wrapped_psk.is_some()
}

object! {
    /// The server has stored the key.
    pub struct ServerFinalize {}
}

words! {
    pub enum AbortReason {
        AttemptTimeout = "attempt_timeout",
        ConcurrentAttempt = "concurrent_attempt",
        MethodNotSupported = "method_not_supported",
        CodeMismatch = "pairing_code_mismatch",
        UserCancelled = "user_cancelled",
    }
}

object! {
    pub struct ClientAbort {
        need pairing_index: u32 = index,
        /// `None` for a reason that is not known here. Never sent so.
        need reason: Option<AbortReason> = AbortReason::known,
    }
}

object! {
    pub struct ServerAbort {
        /// `None` for a reason that is not known here. Never sent so.
        need reason: Option<AbortReason> = AbortReason::known,
    }
}
