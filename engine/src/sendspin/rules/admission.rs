// SPDX-License-Identifier: Apache-2.0
//! Which servers a client keeps, if several want it (§6.1).

use super::super::wire::{Activity, Id, Set};

/// A connection that was let in. A new one is not here before its first activation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kept {
    connection: u64,
    server: Id,
    activities: Set<Activity>,
    /// Somebody is pairing on it right now.
    is_busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The activation counts. These others have to go, with `another_server`.
    Keep { displaced: Vec<u64> },
    /// This connection has to go, with `concurrent_attempt`: in a `pair/abort` if it wanted to
    /// pair, and else in a goodbye (§6.1).
    Reject,
}

/// All connections of one client.
#[derive(Clone, Debug)]
pub struct Admission {
    kept: Vec<Kept>,
    /// How many may be there at once, at least 1.
    most: usize,
    last_playback: Option<Id>,
}

impl Admission {
    /// `last_playback` as it was stored.
    pub fn new(most: usize, last_playback: Option<Id>) -> Self {
        Self {
            kept: Vec::new(),
            most: most.max(1),
            last_playback,
        }
    }

    /// The server that played here last. Has to be stored whenever it changes.
    pub fn last_playback(&self) -> Option<Id> {
        self.last_playback
    }

    /// Decides about an activation. Ask only for one that is allowed.
    pub fn activate(&mut self, connection: u64, server: Id, activities: Set<Activity>) -> Verdict {
        let is_new = !self.kept.iter().any(|kept| kept.connection == connection);
        let others = || {
            self.kept
                .iter()
                .filter(|kept| kept.connection != connection)
        };
        let returns = |kept: &Kept| is_new && kept.server == server;
        let mut rivals: Vec<Kept> = others()
            .filter(|kept| {
                !kept.activities.both(activities).is_empty()
                    || returns(kept)
                    || is_new && self.most == 1
            })
            .copied()
            .collect();
        if is_new && rivals.is_empty() && self.kept.len() >= self.most {
            rivals.extend(others().filter(|kept| kept.activities.is_empty()));
            if rivals.is_empty() {
                return Verdict::Reject;
            }
        }
        let wins = |kept: &Kept| {
            // The same server again: its old connection is dead, whatever that was doing.
            if returns(kept) {
                return true;
            }
            if kept.is_busy {
                return false;
            }
            if activities.is_empty() && kept.activities.is_empty() {
                let played = |id: Id| self.last_playback == Some(id);
                return played(server) && !played(kept.server);
            }
            rank(activities) >= rank(kept.activities)
        };
        if !rivals.iter().all(wins) {
            self.leave(connection);
            return Verdict::Reject;
        }
        let displaced: Vec<u64> = rivals.iter().map(|kept| kept.connection).collect();
        self.kept
            .retain(|kept| !displaced.contains(&kept.connection));
        match self
            .kept
            .iter_mut()
            .find(|kept| kept.connection == connection)
        {
            Some(kept) => {
                kept.activities = activities;
                // Each activation ends a pairing that was running.
                kept.is_busy = false;
            }
            None => self.kept.push(Kept {
                connection,
                server,
                activities,
                is_busy: false,
            }),
        }
        if activities.has(Activity::Playback) {
            self.last_playback = Some(server);
        }
        Verdict::Keep { displaced }
    }

    /// A pairing has begun with `client/pair-init`, or has ended. It has also ended if a later
    /// activation was refused with [`Refused::MethodNotSupported`](super::Refused): that one never
    /// comes to [`Self::activate`], and without a word here, the connection would stay protected
    /// from every other server.
    pub fn set_busy(&mut self, connection: u64, is_busy: bool) {
        for kept in &mut self.kept {
            if kept.connection == connection {
                kept.is_busy = is_busy;
            }
        }
    }

    #[cfg(test)]
    pub fn kept_for_test(&self) -> impl Iterator<Item = (u64, Set<Activity>)> + '_ {
        self.kept
            .iter()
            .map(|kept| (kept.connection, kept.activities))
    }

    /// The connection is gone.
    pub fn leave(&mut self, connection: u64) {
        self.kept.retain(|kept| kept.connection != connection);
    }
}

fn rank(activities: Set<Activity>) -> u8 {
    if activities.has(Activity::Playback) {
        2
    } else {
        u8::from(activities.has(Activity::Pairing))
    }
}
