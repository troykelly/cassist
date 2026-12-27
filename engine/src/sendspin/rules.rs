// SPDX-License-Identifier: Apache-2.0
//! What a server may do on a connection, which connection a client keeps, and when a server
//! comes back. Only decisions: no network, clock or memory of its own.

mod admission;
#[cfg(test)]
mod tests;

pub use admission::{Admission, Verdict};

use super::wire::{
    client::{Farewell, Hello},
    pair::{Choice, Method, Methods},
    server::{Activate, KeyKind},
    Activity, Role, Set,
};

/// The table of §10.7: whether these activities are allowed with this key. `is_open` says
/// whether the client lets servers in that are not paired.
pub fn is_allowed(key: KeyKind, is_open: bool, activities: Set<Activity>) -> bool {
    let plays = activities.has(Activity::Playback);
    let pairs = activities.has(Activity::Pairing);
    match key {
        KeyKind::LongTerm => !pairs,
        KeyKind::Pairing | KeyKind::Sentinel => is_open || !plays,
    }
}

/// Whether a connection could also play. Only then it may have roles.
pub fn can_play(key: KeyKind, is_open: bool, mut activities: Set<Activity>) -> bool {
    activities.add(Activity::Playback);
    is_allowed(key, is_open, activities)
}

/// Why a client refuses an activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Goodbye, with `pairing_required`.
    PairingRequired,
    /// Goodbye, with `unauthorized`.
    Unauthorized,
    /// `pair/abort` with `method_not_supported`. The connection goes on as it was, but a pairing
    /// that an earlier activation began is over.
    MethodNotSupported,
}

/// What a client has offered on a connection, and the key that fitted.
#[derive(Clone, Copy, Debug)]
pub struct Offer<'a> {
    pub key: KeyKind,
    pub is_open: bool,
    pub roles: Set<Role>,
    pub methods: &'a Methods,
}

/// The state of a connection after an activation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Active {
    pub activities: Set<Activity>,
    pub roles: Set<Role>,
}

impl Offer<'_> {
    /// Looks at an activation, in the order of §10.7. Roles that it does not name stay, unless
    /// the connection cannot play any more.
    pub fn judge(&self, before: Active, activate: &Activate) -> Result<Active, Refused> {
        let open = Self {
            is_open: true,
            ..*self
        };
        match self.check(activate) {
            Ok(()) => {}
            Err(_) if !self.is_open && self.is_unpaired() && open.check(activate).is_ok() => {
                return Err(Refused::PairingRequired);
            }
            Err(refused) => return Err(refused),
        }
        let activities = activate.activities;
        let roles = match activate.active_roles {
            Some(roles) => roles.known,
            None if can_play(self.key, self.is_open, activities) => before.roles,
            None => Set::default(),
        };
        Ok(Active { activities, roles })
    }

    fn is_unpaired(&self) -> bool {
        self.key != KeyKind::LongTerm
    }

    fn check(&self, activate: &Activate) -> Result<(), Refused> {
        let activities = activate.activities;
        if !is_allowed(self.key, self.is_open, activities) {
            return Err(Refused::Unauthorized);
        }
        if let Some(roles) = activate.active_roles {
            let is_empty = roles.known.is_empty() && roles.others == 0;
            // Whatever is not known here was not offered either.
            let is_offered = roles.others == 0 && roles.known.without(self.roles).is_empty();
            if !is_offered || !is_empty && !can_play(self.key, self.is_open, activities) {
                return Err(Refused::Unauthorized);
            }
        }
        if activities.has(Activity::Pairing) && !activate.pairing.is_some_and(|c| self.takes(c)) {
            return Err(Refused::MethodNotSupported);
        }
        Ok(())
    }

    fn takes(&self, choice: Choice) -> bool {
        let is_shown = match (choice.method, &self.methods.dynamic_pairing_code) {
            (Method::DynamicCode, Some(way)) => {
                choice.format.is_some_and(|format| way.formats.has(format))
            }
            _ => true,
        };
        // The pairing PSK goes with its own key, and with no other way.
        (choice.method == Method::Psk) == (self.key == KeyKind::Pairing)
            && self.methods.has(choice.method)
            && is_shown
    }
}

/// How far the owner of a server trusts a client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trust {
    #[default]
    Unknown,
    /// Allowed without pairing. An input needs a yes of its own: that somebody plays music on a
    /// device says nothing about its microphone.
    Approved { source: bool },
    /// There is a record of a pairing.
    Paired,
}

/// The roles that a server may use on a connection (§7.5, §11.4, §15). With none, it may not
/// declare playback either.
pub fn roles_for(
    trust: Trust,
    key: KeyKind,
    hello: &Hello,
    plays: impl Fn(&Hello) -> bool,
) -> Set<Role> {
    let mut roles = hello.supported_roles.known;
    match (trust, key) {
        (Trust::Paired, KeyKind::LongTerm) => {}
        // The client has lost its record, or it is another one. Going on quietly without the
        // pairing is what somebody in between would want.
        (Trust::Paired, _) => return Set::default(),
        (Trust::Approved { source }, KeyKind::Pairing | KeyKind::Sentinel)
            if hello.unpaired_access.enabled =>
        {
            if !source {
                roles.remove(Role::Source);
            }
        }
        _ => return Set::default(),
    }
    // Without what belongs to them, or without a format that we can make (§10.6, §12.1).
    if hello.player.is_none() || !plays(hello) {
        roles.remove(Role::Player);
    }
    if hello.visualizer.is_none() {
        roles.remove(Role::Visualizer);
    }
    roles
}

/// Whether a server connects again by itself (§10.23).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Return {
    /// Yes, with growing pauses if it fails.
    Yes,
    /// Yes, but not soon: another server has the client.
    Later,
    /// Only once somebody wants something from the client.
    No,
    /// Only for pairing.
    ToPair,
}

/// How a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// `None` for a reason that is not known here.
    Goodbye(Option<Farewell>),
    /// Without a word, with these activities.
    Lost(Set<Activity>),
}

pub fn comes_back(end: End) -> Return {
    match end {
        End::Goodbye(Some(Farewell::Restart | Farewell::Shutdown)) => Return::Yes,
        End::Goodbye(Some(Farewell::ConcurrentAttempt)) => Return::Later,
        End::Goodbye(Some(Farewell::PairingRequired)) => Return::ToPair,
        End::Goodbye(_) => Return::No,
        End::Lost(activities) if activities.is_empty() || activities.has(Activity::Playback) => {
            Return::Yes
        }
        End::Lost(_) => Return::No,
    }
}
