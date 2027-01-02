//! Qualified stereo L16 handoff for an existing authorized session slot.
//! No socket ownership, pacing, admission policy or presentation inference.

use super::{Datagram, Encoding, Framing, PackedError, PackedPoll, PcmFormat};
use crate::{
    aes67_sdp::{self, Transmit},
    broadcast_clock::BroadcastClock,
    fanout::{Profile, Read, Scope},
    session::{
        output::{self, Endpoint, SessionOutput},
        SessionId,
    },
};
use std::{io, ops::Range};

#[derive(Debug)]
pub enum Error {
    Output(output::Error),
    Format,
    Clock {
        cause: aes67_sdp::Error,
        discarded: Range<u64>,
    },
    Packet(PackedError),
}

/// Supply fresh randomized SSRC and sequence per authorized RTP stream.
pub struct Binding {
    pub endpoint: Endpoint,
    pub scope: Scope,
    pub profile: Profile,
    pub route: Transmit,
    pub ssrc: u32,
    pub sequence: u16,
}

/// A unique claim. Before dropping a live adapter call `abandon` or invalidate
/// its roster. A replacement requires a new authorization and cursor generation.
#[must_use]
pub struct SessionRtp {
    owner: SessionId,
    endpoint: Endpoint,
    route: Transmit,
    framing: Framing<192>,
    closed: bool,
}

impl SessionRtp {
    pub fn bind(
        output: &mut SessionOutput,
        owner: SessionId,
        binding: Binding,
        clock: &mut BroadcastClock,
        now_ns: u64,
    ) -> Result<Self, Error> {
        Self::bind_slot(output, owner, binding, clock, now_ns, false)
    }

    /// Replace the failed RTP cursor without modifying any other adapter or
    /// resuming presentation credit. The caller must retire the old transport
    /// and authorize the replacement. Supply the failed endpoint and fresh RTP
    /// identifiers in `binding`; the replacement starts at the current head.
    pub fn rebind_failed(
        output: &mut SessionOutput,
        owner: SessionId,
        binding: Binding,
        clock: &mut BroadcastClock,
        now_ns: u64,
    ) -> Result<Self, Error> {
        Self::bind_slot(output, owner, binding, clock, now_ns, true)
    }

    pub fn endpoint(&self) -> Endpoint {
        self.endpoint
    }

    fn bind_slot(
        output: &mut SessionOutput,
        owner: SessionId,
        binding: Binding,
        clock: &mut BroadcastClock,
        now_ns: u64,
        rejoin: bool,
    ) -> Result<Self, Error> {
        let Binding {
            endpoint,
            scope,
            profile,
            route,
            ssrc,
            sequence,
        } = binding;
        let format = PcmFormat::from(route.description().pcm());
        if format.encoding() != Encoding::L16
            || profile.encoding() != Encoding::L16
            || profile.channel_map().len() != 2
        {
            return Err(Error::Format);
        }
        let frame = output.head();
        let start = route
            .rtp_start(clock, now_ns, frame, ssrc, sequence)
            .map_err(|cause| Error::Clock {
                cause,
                discarded: frame..frame,
            })?;
        let endpoint = if rejoin {
            output
                .rejoin_rtp(owner, endpoint, scope, profile)
                .map_err(Error::Output)?
        } else {
            output
                .claim_rtp(owner, endpoint, scope, profile)
                .map_err(Error::Output)?;
            endpoint
        };
        Ok(Self {
            owner,
            endpoint,
            route,
            framing: Framing::new(format, profile, frame, start),
            closed: false,
        })
    }

    /// One block at most. Sample trusted monotonic time before each handoff.
    /// Accept only into the route's bounded, nonblocking transport. The owner
    /// must also fence independently queued work immediately before egress.
    pub fn poll(
        &mut self,
        output: &mut SessionOutput,
        clock: &mut BroadcastClock,
        now_ns: impl FnMut() -> u64,
        mut emit: impl FnMut(Datagram<'_>) -> io::Result<()>,
    ) -> Result<PackedPoll, Error> {
        self.poll_fenced(output, clock, now_ns, |packet, _| emit(packet))
    }

    pub(crate) fn poll_fenced(
        &mut self,
        output: &mut SessionOutput,
        clock: &mut BroadcastClock,
        mut now_ns: impl FnMut() -> u64,
        emit: impl FnMut(Datagram<'_>, &mut BroadcastClock) -> io::Result<()>,
    ) -> Result<PackedPoll, Error> {
        self.poll_fenced_checked(output, clock, || Some(now_ns()), emit)
    }

    pub(crate) fn poll_fenced_checked(
        &mut self,
        output: &mut SessionOutput,
        clock: &mut BroadcastClock,
        mut now_ns: impl FnMut() -> Option<u64>,
        mut emit: impl FnMut(Datagram<'_>, &mut BroadcastClock) -> io::Result<()>,
    ) -> Result<PackedPoll, Error> {
        if self.closed {
            return Ok(PackedPoll::Closed);
        }
        if output.id() != self.owner {
            return Err(Error::Output(output::Error::WrongOwner));
        }
        let result = self.poll_one(output, clock, &mut now_ns, &mut emit);
        match &result {
            Ok(PackedPoll::Empty | PackedPoll::Block { .. }) => (),
            Ok(PackedPoll::Drained { discarded: None }) => self.closed = true,
            _ => {
                let _ = self.abandon(output);
            }
        }
        result
    }

    fn poll_one(
        &mut self,
        output: &mut SessionOutput,
        clock: &mut BroadcastClock,
        now_ns: &mut impl FnMut() -> Option<u64>,
        emit: &mut impl FnMut(Datagram<'_>, &mut BroadcastClock) -> io::Result<()>,
    ) -> Result<PackedPoll, Error> {
        let mut first = self.framing.head - (self.framing.filled / 4) as u64;
        let route = self.route;
        let mut qualify = |clock: &mut BroadcastClock, start, last| {
            let now = now_ns().ok_or(aes67_sdp::Error::Clock(
                crate::broadcast_clock::Error::Monotonic,
            ))?;
            route.rtp_start(clock, now, start, 0, 0)?;
            route.rtp_start(clock, now, last, 0, 0)?;
            Ok::<_, aes67_sdp::Error>(())
        };
        let payload = match output
            .next_rtp(self.owner, self.endpoint)
            .map_err(Error::Output)?
        {
            Read::Empty => {
                qualify(clock, first, self.framing.head.saturating_sub(1).max(first)).map_err(
                    |cause| Error::Clock {
                        cause,
                        discarded: first..self.framing.head,
                    },
                )?;
                return Ok(PackedPoll::Empty);
            }
            Read::Drained => {
                return Ok(PackedPoll::Drained {
                    discarded: self.framing.discard_partial(),
                })
            }
            Read::Resync { expected, live } => {
                return Ok(PackedPoll::Resync {
                    expected,
                    live,
                    discarded: self.framing.discard_partial(),
                })
            }
            Read::Block(payload) => payload,
        };
        let end = payload.frames.end;
        qualify(clock, first, end - 1).map_err(|cause| Error::Clock {
            cause,
            discarded: first..end,
        })?;
        let mut lost = None;
        let result = self.framing.block(payload, &mut |datagram| {
            if let Err(cause) = qualify(clock, first, first + 47) {
                lost = Some(Error::Clock {
                    cause,
                    discarded: first..end,
                });
                return Err(io::ErrorKind::Interrupted.into());
            }
            first += 48;
            emit(datagram, clock)
        });
        match lost {
            Some(error) => Err(error),
            None => result.map_err(Error::Packet),
        }
    }

    pub fn abandon(&mut self, output: &mut SessionOutput) -> Result<Option<Range<u64>>, Error> {
        if output.id() != self.owner {
            return Err(Error::Output(output::Error::WrongOwner));
        }
        if self.closed {
            return Ok(None);
        }
        self.closed = true;
        let discarded = self.framing.discard_partial();
        output
            .delivery_failed(self.owner, self.endpoint)
            .map_err(Error::Output)?;
        Ok(discarded)
    }
}
