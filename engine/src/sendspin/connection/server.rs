// SPDX-License-Identifier: Apache-2.0
//! The order of a connection, as a server.

use super::{
    super::{
        rules::Active,
        wire::{
            client::{Expect, Message, Order},
            Activity, Fault, Role, Set, Stream,
        },
    },
    lost, role_of,
};

type Result<T> = std::result::Result<T, Fault>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// For `client/hello`.
    Hello,
    /// The hello is here, and our first `server/activate` is not sent yet.
    Greeted,
    Active,
    /// We have begun a new handshake. What the client sent before still counts.
    Handshake,
    /// The new keys are there, and our next `server/activate` is not sent yet.
    NewKeys,
}

/// One connection, from the end of the first handshake on.
#[derive(Clone, Debug)]
pub struct Server {
    phase: Phase,
    active: Active,
    /// The last word of the client. Nothing may start before it has said that it is there.
    is_available: bool,
    has_state: bool,
    /// Roles whose state has come since they became active.
    told: Set<Role>,
    streams: Set<Stream>,
    orders: Set<Order>,
    /// Pairings asked for since the last handshake.
    pairings: u32,
    /// How often we have asked the source to start, less what it has answered. An answer can
    /// cross our next wish, so this may be too high, but never too low.
    starts: u32,
    source_is_open: bool,
}

impl Server {
    /// Right after `server/hello` was sent.
    pub fn new() -> Self {
        Self {
            phase: Phase::Hello,
            active: Active::default(),
            is_available: false,
            has_state: false,
            told: Set::default(),
            streams: Set::default(),
            orders: Set::default(),
            pairings: 0,
            starts: 0,
            source_is_open: false,
        }
    }

    pub fn active(&self) -> Active {
        self.active
    }

    pub fn pairing_index(&self) -> u32 {
        self.pairings
    }

    fn plays(&self) -> bool {
        self.active.activities.has(Activity::Playback)
    }

    /// For reading the next message.
    pub fn expect(&self) -> Expect {
        let is_over = self.pairings > 0 && !self.active.activities.has(Activity::Pairing);
        Expect {
            roles: self.active.roles,
            orders: self.orders,
            is_pairing: !is_over && self.phase != Phase::Handshake,
        }
    }

    /// Looks whether a message may come now. `None` is one that has to be ignored, which is only
    /// so after the first activation.
    pub fn take(&mut self, message: Option<&Message>) -> Result<()> {
        if let Some(Message::Goodbye(_)) = message {
            return Ok(());
        }
        match (self.phase, message) {
            (Phase::Hello, Some(Message::Hello(_))) => {
                self.phase = Phase::Greeted;
                return Ok(());
            }
            (Phase::Handshake, Some(Message::Handshake(_))) => {
                self.phase = Phase::NewKeys;
                self.pairings = 0;
                return Ok(());
            }
            (Phase::Hello | Phase::Greeted | Phase::NewKeys, _)
            | (_, Some(Message::Hello(_) | Message::Handshake(_))) => return Err(Fault::SEQUENCE),
            (Phase::Active | Phase::Handshake, _) => {}
        }
        match message {
            Some(Message::State(state)) => {
                self.has_state = true;
                self.is_available = state.available;
                for (role, is_there) in [
                    (Role::Player, state.player.is_some()),
                    (Role::Source, state.source.is_some()),
                    (Role::Artwork, state.artwork.is_some()),
                    (Role::Visualizer, state.visualizer.is_some()),
                ] {
                    if is_there {
                        self.told.add(role);
                    }
                }
            }
            Some(Message::StreamStart(start)) if start.source.is_some() => {
                if !self.source_is_open {
                    // Nobody asked for it (§15.3).
                    self.starts = self.starts.checked_sub(1).ok_or(Fault::SEQUENCE)?;
                    self.source_is_open = true;
                }
            }
            Some(Message::StreamEnd(end)) if end.roles.is_none_or(|roles| !roles.is_empty()) => {
                if !std::mem::take(&mut self.source_is_open) {
                    // It does not want to.
                    self.starts = self.starts.saturating_sub(1);
                }
            }
            // Pairing has an order of its own, but must have been asked for.
            Some(
                Message::PairPending(_)
                | Message::PairInit(_)
                | Message::PairAuth(_)
                | Message::PairRetry(_)
                | Message::PairConfirm(_)
                | Message::PairFinalize(_)
                | Message::PairAbort(_),
            ) if self.pairings == 0 => return Err(Fault::SEQUENCE),
            _ => {}
        }
        Ok(())
    }

    /// Looks whether sound of the source may come now (§15.6).
    pub fn take_audio(&self) -> Result<()> {
        if self.source_is_open && self.is_available {
            Ok(())
        } else {
            Err(Fault::SEQUENCE)
        }
    }

    /// Whether the last activation of the client may be followed by other messages of ours.
    fn may_send(&self) -> bool {
        self.phase == Phase::Active
    }

    /// The streams that need a `stream/end` before an activation like this one. Before a new
    /// handshake, ask with what will follow it.
    pub fn to_end(&self, next: Active) -> Set<Stream> {
        let plays = next.activities.has(Activity::Playback);
        lost(self.streams, next.roles, plays)
    }

    /// `server/activate` is sent now. `false` if it must not be: too early, or with a stream that
    /// has to end first.
    pub fn activate(&mut self, next: Active) -> bool {
        let may = matches!(self.phase, Phase::Greeted | Phase::Active | Phase::NewKeys);
        if !may || !self.to_end(next).is_empty() {
            return false;
        }
        self.phase = Phase::Active;
        self.pairings += u32::from(next.activities.has(Activity::Pairing));
        // Whoever comes back has to tell its state again.
        self.told = self.told.both(self.active.roles).both(next.roles);
        if !next.roles.has(Role::Controller) {
            self.orders = Set::default();
        }
        self.active = next;
        true
    }

    /// Our first message of a new handshake is sent now. `false` if it must not be.
    pub fn begin_handshake(&mut self) -> bool {
        let may = self.may_send();
        if may {
            self.phase = Phase::Handshake;
        }
        may
    }

    /// Whether `server/state` may be sent for this role.
    pub fn may_tell(&self, role: Role) -> bool {
        self.may_send() && self.has_state && self.active.roles.has(role)
    }

    /// The commands of a `controller` that is sent now.
    pub fn told_orders(&mut self, orders: Set<Order>) {
        self.orders = orders;
    }

    /// Whether this role may get a command.
    pub fn may_command(&self, role: Role) -> bool {
        self.may_tell(role)
    }

    /// `stream/start` is sent now. `false` if it must not be.
    pub fn start(&mut self, stream: Stream) -> bool {
        let role = role_of(stream);
        let may = self.may_send()
            && self.is_available
            && self.active.roles.has(role)
            && self.told.has(role)
            && (self.plays() || stream == Stream::Artwork);
        if may {
            self.streams.add(stream);
        }
        may
    }

    /// Whether sound, pictures or data may be sent, or `stream/clear`.
    pub fn is_streaming(&self, stream: Stream) -> bool {
        self.may_send() && self.streams.has(stream)
    }

    /// `stream/end` is sent now. `false` if there is nothing to end.
    pub fn end(&mut self, streams: Set<Stream>) -> bool {
        let may =
            self.may_send() && !streams.is_empty() && streams.without(self.streams).is_empty();
        if may {
            self.streams = self.streams.without(streams);
        }
        may
    }

    /// All that has to end once the client is not available any more, or leaves its group.
    pub fn streams(&self) -> Set<Stream> {
        self.streams
    }

    pub fn is_available(&self) -> bool {
        self.is_available
    }

    /// `start` is sent to the source now. `false` if it must not be.
    pub fn start_source(&mut self) -> bool {
        let may = self.may_command(Role::Source)
            && self.plays()
            && self.is_available
            && self.told.has(Role::Source);
        self.starts += u32::from(may);
        may
    }

    pub fn source_is_open(&self) -> bool {
        self.source_is_open
    }
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}
