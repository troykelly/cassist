// SPDX-License-Identifier: Apache-2.0
//! What can go wrong, in fixed sentences. Nothing that a server sent is ever in them.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Code {
    ClockWrong,
    NoInternet,
    TokenRefused,
    ZoneNotFound,
    NameInUse,
    NoPrivateAddress,
    ProviderRefused,
    ProviderFailed,
    DnsSlow,
    CheckFailed,
    NotReachable,
    RateLimited,
    NameRefused,
    CaaRefused,
    AuthorityRefused,
    AuthorityFailed,
    NotSaved,
    SettingsLost,
}

/// For the set-up screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: &'static str,
    pub message: &'static str,
    pub next: &'static str,
}

const ALL: [Code; 18] = [
    Code::ClockWrong,
    Code::NoInternet,
    Code::TokenRefused,
    Code::ZoneNotFound,
    Code::NameInUse,
    Code::NoPrivateAddress,
    Code::ProviderRefused,
    Code::ProviderFailed,
    Code::DnsSlow,
    Code::CheckFailed,
    Code::NotReachable,
    Code::RateLimited,
    Code::NameRefused,
    Code::CaaRefused,
    Code::AuthorityRefused,
    Code::AuthorityFailed,
    Code::NotSaved,
    Code::SettingsLost,
];

impl Code {
    /// Whether the provider said clearly that nothing was done.
    pub(super) fn is_refusal(self) -> bool {
        matches!(
            self,
            Self::TokenRefused | Self::ZoneNotFound | Self::ProviderRefused
        )
    }

    pub(super) fn named(word: &str) -> Option<Self> {
        ALL.into_iter().find(|code| code.problem().code == word)
    }

    pub(super) fn problem(self) -> Problem {
        let (code, message, next) = match self {
            Self::ClockWrong => (
                "clock_wrong",
                "The clock of the computer that plays is wrong.",
                "Correct the date and time there. Cassist then goes on by itself.",
            ),
            Self::NoInternet => (
                "no_internet",
                "Cassist could not reach a server that it needs on the internet.",
                "Check the internet connection of the computer that plays. Cassist tries again by itself.",
            ),
            Self::TokenRefused => (
                "token_refused",
                "The DNS provider refused the token.",
                "Make a new token that may edit the DNS of this domain, and enter it.",
            ),
            Self::ZoneNotFound => (
                "zone_not_found",
                "This token does not give access to a domain that fits this name.",
                "Check the name, and that the token is for its domain.",
            ),
            Self::NameInUse => (
                "name_in_use",
                "This name already leads to another address, which Cassist did not set.",
                "Choose another name, or delete that entry at the DNS provider.",
            ),
            Self::NoPrivateAddress => (
                "no_private_address",
                "This computer has no private address, so none was written into the DNS.",
                "Enter the address for this name yourself, in your router or at the DNS provider.",
            ),
            Self::ProviderRefused => (
                "provider_refused",
                "The DNS provider refused this entry.",
                "Look at the provider's website whether something else uses this name.",
            ),
            Self::ProviderFailed => (
                "provider_failed",
                "The DNS provider did not do what Cassist asked.",
                "Cassist tries again by itself. If this stays, check the provider's website.",
            ),
            Self::DnsSlow => (
                "dns_slow",
                "The new DNS entry did not appear in time.",
                "Cassist tries again by itself.",
            ),
            Self::CheckFailed => (
                "check_failed",
                "The certificate authority did not find the proof for this name.",
                "Check that the DNS of this name is at the chosen provider. Cassist tries again by itself.",
            ),
            Self::NotReachable => (
                "not_reachable",
                "The certificate authority cannot reach Cassist on port 80.",
                "Choose the proof by DNS, which needs no open port.",
            ),
            Self::RateLimited => (
                "asked_to_wait",
                "The certificate authority or the DNS provider asks to wait.",
                "Nothing to do. Cassist tries again at the time shown.",
            ),
            Self::NameRefused => (
                "name_refused",
                "The certificate authority gives no certificate for this name.",
                "Check the spelling, or choose another name.",
            ),
            Self::CaaRefused => (
                "caa_refused",
                "The DNS of this domain does not allow this certificate authority.",
                "Change the CAA entry at the DNS provider, or choose another authority.",
            ),
            Self::AuthorityRefused => (
                "authority_refused",
                "The certificate authority refused this request.",
                "Check the address of the authority and the settings for it.",
            ),
            Self::AuthorityFailed => (
                "authority_failed",
                "The certificate authority gave an answer that Cassist cannot use.",
                "Cassist tries again by itself.",
            ),
            Self::NotSaved => (
                "not_saved",
                "The computer that plays could not save this.",
                "Check that its disk is not full.",
            ),
            Self::SettingsLost => (
                "settings_lost",
                "The saved settings for the certificate cannot be read.",
                "Enter them again.",
            ),
        };
        Problem {
            code,
            message,
            next,
        }
    }
}

/// Why an attempt ended, and for how many seconds a server asked to be left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub(super) code: Code,
    pub(super) wait: Option<u64>,
}

impl From<Code> for Failure {
    fn from(code: Code) -> Self {
        Self { code, wait: None }
    }
}

#[test]
fn every_problem_has_its_own_word() {
    for code in ALL {
        assert_eq!(Code::named(code.problem().code), Some(code));
    }
}
