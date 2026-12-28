// SPDX-License-Identifier: Apache-2.0
//! The order of a connection, as a client.

use super::{
    super::{
        rules::Active,
        wire::{
            client::SourceCommand,
            server::{Expect, Message},
            Activity, Fault, Role, Set, Stream,
        },
    },
    lost,
};

type Result<T> = std::result::Result<T, Fault>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// For `server/hello`.
    Hello,
    /// For the first `server/activate`, or the first one with new keys.
    Activate,
    Active,
}

/// What a client has to do after an activation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Stop these and forget what they had, also if they had ended and still played.
    pub clear: Set<Role>,
    /// These are new, or came back: tell their state again.
    pub tell: Set<Role>,
    /// Send `client-stream/end`.
    pub end_source: bool,
}

/// One connection, from the end of the first handshake on.
#[derive(Clone, Debug)]
pub struct Client {
    phase: Phase,
    active: Active,
    is_available: bool,
    has_told: bool,
    streams: Set<Stream>,
    pairings: u32,
    /// The server has asked the source to start, and nobody has answered yet.
    is_wanted: bool,
    source_is_open: bool,
}

impl Client {
    pub fn new(is_available: bool) -> Self {
        Self {
            phase: Phase::Hello,
            active: Active::default(),
            is_available,
            has_told: false,
            streams: Set::default(),
            pairings: 0,
            is_wanted: false,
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

    /// For reading the next message. What the client offers is not known here, so it is empty.
    pub fn expect(&self) -> Expect {
        let is_over = self.pairings > 0 && !self.active.activities.has(Activity::Pairing);
        Expect {
            roles: self.active.roles,
            is_playing: self.plays(),
            is_pairing: !is_over,
            ..Expect::default()
        }
    }

    /// Looks whether a message may come now. `None` is one that has to be ignored, which is only
    /// so after the first activation. An activation counts only with [`Self::apply`].
    pub fn take(&mut self, message: Option<&Message>) -> Result<()> {
        match (self.phase, message) {
            (Phase::Hello, Some(Message::Hello(_))) => {
                self.phase = Phase::Activate;
                return Ok(());
            }
            (Phase::Activate, Some(Message::Activate(activate)))
            | (Phase::Active, Some(Message::Activate(activate))) => {
                // Also one that is refused counts (§10.7).
                self.pairings += u32::from(activate.activities.has(Activity::Pairing));
                self.phase = Phase::Active;
                return Ok(());
            }
            (Phase::Active, Some(Message::Handshake(_))) => {
                self.phase = Phase::Activate;
                self.pairings = 0;
                return Ok(());
            }
            (Phase::Hello | Phase::Activate, _) | (_, Some(Message::Hello(_))) => {
                return Err(Fault::SEQUENCE)
            }
            (Phase::Active, _) => {}
        }
        match message {
            Some(Message::StreamStart(start)) => {
                for (stream, is_there) in [
                    (Stream::Player, start.player.is_some()),
                    (Stream::Artwork, start.artwork.is_some()),
                    (Stream::Visualizer, start.visualizer.is_some()),
                ] {
                    if is_there {
                        self.streams.add(stream);
                    }
                }
            }
            Some(Message::StreamEnd(end)) => {
                let ended = end.roles.unwrap_or(self.streams);
                self.streams = self.streams.without(ended);
            }
            Some(Message::Command(command)) => match command.source {
                Some(SourceCommand::Start)
                    if self.is_available && self.plays() && !self.source_is_open =>
                {
                    self.is_wanted = true;
                }
                Some(SourceCommand::Stop(_)) => self.is_wanted = false,
                _ => {}
            },
            Some(
                Message::PairInit(_)
                | Message::PairAuth(_)
                | Message::PairConfirm(_)
                | Message::PairFinalize(_)
                | Message::PairAbort(_),
            ) if self.pairings == 0 => return Err(Fault::SEQUENCE),
            _ => {}
        }
        Ok(())
    }

    /// An activation was found good, and counts from now on.
    pub fn apply(&mut self, next: Active) -> Applied {
        let before = self.active.roles;
        let removed = before.without(next.roles);
        let plays = next.activities.has(Activity::Playback);
        let mut clear = removed;
        for stream in lost(self.streams, next.roles, plays).iter() {
            clear.add(super::role_of(stream));
            self.streams.remove(stream);
        }
        let end_source = self.source_is_open && (removed.has(Role::Source) || !plays);
        if removed.has(Role::Source) || !plays {
            self.is_wanted = false;
            self.source_is_open = false;
        }
        self.active = next;
        Applied {
            clear,
            tell: next.roles.without(before),
            end_source,
        }
    }

    /// Whether anything but the answer to a handshake and a goodbye may be sent.
    pub fn may_send(&self) -> bool {
        self.phase == Phase::Active
    }

    /// `client/state` is sent now. `false` if it must not be: the clock of the server has to be
    /// known first, `measurements` being [`Filter::count`](super::super::clock::Filter::count). A
    /// source that is not available any more has to end its stream before.
    pub fn tell(&mut self, is_available: bool, measurements: u32) -> bool {
        let may = self.may_send()
            && (self.has_told || measurements > 0)
            && (is_available || !self.source_is_open);
        if may {
            self.has_told = true;
            self.is_available = is_available;
            self.is_wanted &= is_available;
        }
        may
    }

    /// Whether this stream is open.
    pub fn is_streaming(&self, stream: Stream) -> bool {
        self.streams.has(stream)
    }

    /// Looks whether data of this stream may come now. `false` if it does not count.
    pub fn take_data(&self, stream: Stream) -> Result<bool> {
        // With a new handshake, nothing may come before the next activation.
        if self.phase == Phase::Active {
            Ok(self.is_streaming(stream))
        } else {
            Err(Fault::SEQUENCE)
        }
    }

    /// Whether the server waits for the source.
    pub fn source_is_wanted(&self) -> bool {
        self.is_wanted
    }

    /// `client-stream/start` is sent now, for a new stream or for another format. `false` if it
    /// must not be.
    pub fn open_source(&mut self) -> bool {
        let may = self.may_send() && (self.source_is_open || self.is_wanted);
        if may {
            self.is_wanted = false;
            self.source_is_open = true;
        }
        may
    }

    /// Whether sound of the source may be sent.
    pub fn source_is_open(&self) -> bool {
        self.may_send() && self.source_is_open
    }

    /// `client-stream/end` is sent now, also to decline a start. `false` if there is neither a
    /// stream nor a wish.
    pub fn end_source(&mut self) -> bool {
        let may = self.may_send() && (self.source_is_open || self.is_wanted);
        if may {
            self.is_wanted = false;
            self.source_is_open = false;
        }
        may
    }
}
