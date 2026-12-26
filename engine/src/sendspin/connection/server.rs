// SPDX-License-Identifier: Apache-2.0
//! The order of a connection, as a server.

use super::{
    super::{
        rules::Active,
        wire::{
            client::{Expect, Message, Order},
            pair::AbortReason,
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

/// What to do with sound of a source that may come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Use,
    /// We do not want it any more. It can have been on its way, so it is no fault (§15.6), but
    /// nobody may hear it. If it goes on, send `stop` once more, and close the connection if that
    /// does not help either.
    Discard,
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
    /// Whether we still want the sound of the source.
    source_is_wanted: bool,
    /// Pairings that we have asked for, and the client has not answered yet, with what each of
    /// them makes active. A client can refuse one, and then stays as it was.
    asked: Vec<(u32, Active)>,
    /// What the client had for certain before the first of these.
    before: Active,
    /// A handshake came before the answer to a pairing, and the answer is lost. So nobody knows what
    /// is active at the client, until we send an activation that it cannot refuse.
    is_unsure: bool,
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
            source_is_wanted: false,
            asked: Vec::new(),
            before: Active::default(),
            is_unsure: false,
        }
    }

    /// Look again after each message: a client that refuses a pairing takes back what that
    /// activation has changed. Roles that came with it are gone then, and the others are those of
    /// before: if the owner has changed what they allow since, ask
    /// [`roles_for`](super::super::rules::roles_for) again and send a new activation.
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
                self.is_unsure |= !self.asked.is_empty();
                self.asked.clear();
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
                // As good as a stop (§15.4).
                self.source_is_wanted &= state.available;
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
                // Without another start on its way, that was the end.
                self.source_is_wanted &= self.starts > 0;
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
            Some(Message::PairPending(pending)) => self.answered(pending.pairing_index, true),
            Some(Message::PairInit(init)) => self.answered(init.pairing_index, true),
            Some(Message::PairAbort(abort)) => {
                let is_taken = abort.reason != Some(AbortReason::MethodNotSupported);
                self.answered(abort.pairing_index, is_taken);
            }
            _ => {}
        }
        Ok(())
    }

    /// The client has taken a pairing, or refused it (§10.7). It answers each one, and in order.
    fn answered(&mut self, index: u32, is_taken: bool) {
        let Some(place) = self.asked.iter().position(|(one, _)| *one == index) else {
            return;
        };
        let (_, taken) = self.asked[place];
        self.asked.drain(..=place);
        if is_taken {
            self.before = taken;
        } else if self.asked.is_empty() {
            let active = self.before;
            self.told = self.told.both(active.roles);
            self.active = active;
            // What we began meanwhile, the client has not looked at.
            let gone = lost(self.streams, active.roles, self.plays());
            self.streams = self.streams.without(gone);
            self.source_is_wanted &= self.plays() && active.roles.has(Role::Source);
        }
    }

    /// Looks whether sound of the source may come now (§15.6), and whether we want it.
    pub fn take_audio(&self) -> Result<Sound> {
        // With the new keys, nothing may come before our activation.
        let is_time = matches!(self.phase, Phase::Active | Phase::Handshake);
        if !is_time || !self.source_is_open || !self.is_available {
            return Err(Fault::SEQUENCE);
        }
        Ok(if self.source_is_wanted {
            Sound::Use
        } else {
            Sound::Discard
        })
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
    /// has to end first. Always name the roles in it: if the client has refused the one before,
    /// "as they were" would mean something else there than here.
    ///
    /// Also `false` for a pairing that takes a role away. A client that refuses such a pairing never
    /// lost the role, so it would not tell its state again, and if we never hear the refusal, we
    /// would wait for that for ever. If a role has to go, as with new keys that allow none, first
    /// send an activation without a pairing: no key forbids that, and no client can refuse it so.
    /// The same after a handshake that came before the answer to a pairing. Send the two directly
    /// after each other: in between, the connection counts as idle, and another server could take
    /// its place.
    pub fn activate(&mut self, next: Active) -> bool {
        let may = matches!(self.phase, Phase::Greeted | Phase::Active | Phase::NewKeys);
        let pairs = next.activities.has(Activity::Pairing);
        let takes_away = !self.active.roles.without(next.roles).is_empty();
        if !may || !self.to_end(next).is_empty() || pairs && (takes_away || self.is_unsure) {
            return false;
        }
        self.phase = Phase::Active;
        if pairs {
            if self.asked.is_empty() {
                self.before = self.active;
            }
            self.pairings += 1;
            self.asked.push((self.pairings, next));
        } else {
            // This one cannot be refused, so it says alone what is active now. The client has kept
            // the state of each role that it had, and so have we, as no pairing takes one away.
            self.asked.clear();
            self.is_unsure = false;
        }
        // Whoever comes back has to tell its state again.
        self.told = self.told.both(self.active.roles).both(next.roles);
        if !next.roles.has(Role::Controller) {
            self.orders = Set::default();
        }
        self.active = next;
        self.source_is_wanted &= self.plays() && next.roles.has(Role::Source);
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

    /// `start` is sent to the source now. `false` if it must not be, or if we have asked already
    /// and nothing has ended that: each start lets the client open one stream. If it does not
    /// answer for a while, also after its stream has ended while an older start may still be on its
    /// way, stop first, and then start again.
    pub fn start_source(&mut self) -> bool {
        let may = self.may_command(Role::Source)
            && !self.source_is_wanted
            && self.plays()
            && self.is_available
            && self.told.has(Role::Source);
        self.starts += u32::from(may);
        self.source_is_wanted |= may;
        may
    }

    /// Nobody wants the source any more, from now on, whether that can be sent or not. `true` if
    /// `stop` is to be sent.
    pub fn stop_source(&mut self) -> bool {
        self.source_is_wanted = false;
        self.may_command(Role::Source)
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
