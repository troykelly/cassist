//! Private precommit claim on the canonical stopped-session queue and authority.
//! No LAN playback state, receipt, WSS operation or capability exists here.
#![allow(dead_code)] // The private owner is exercised without a public dispatcher.

mod authorized_stream;

use super::*;
use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicU64, Ordering},
};

const MASK: u64 = 7;
const WORK: u64 = 1;
const READY: u64 = 2;
const CANCELLED: u64 = 3;
const CLAIMED: u64 = 4;

/// Fresh, independently collected owner witnesses, NOT client generations.
/// Future composition must obtain these from the physical owner under its
/// reservation (including route, graph and clock revalidation).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Generations {
    pub(super) source: NonZeroU64,
    pub(super) target: NonZeroU64,
    pub(super) graph: NonZeroU64,
    pub(super) roster: NonZeroU64,
    pub(super) route: NonZeroU64,
    pub(super) clock: NonZeroU64,
}

/// Value captured from the authenticated binding, never a request selector.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Binding {
    pub(super) instance: [u8; 16],
    pub(super) socket: [u8; 16],
}

/// IDs in the canonical stopped queue have a fixed maximum length.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Id([u8; 64]);
impl Id {
    fn new(value: &str) -> Result<Self, Problem> {
        if !core::valid_id(value) {
            return Err(Problem::Invalid);
        }
        let mut bytes = [0; 64];
        bytes[..value.len()].copy_from_slice(value.as_bytes());
        Ok(Self(bytes))
    }
    fn matches(&self, value: &str) -> bool {
        Self::new(value).is_ok_and(|v| v == *self)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Basis {
    binding: Binding,
    controller: ControllerId,
    authority_revision: u64,
    session: Id,
    entry: Id,
    revision: u64,
    target: usize,
    source: SourceScope,
    generations: Generations,
    admitted: Instant,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct Slot {
    // High bits are a never-reused generation, low bits are the phase. Stale
    // cancellation tokens cannot affect a replacement reservation.
    state: AtomicU64,
}

/// One caller holds the real authority and Sessions locks in canonical order.
/// Capture only a current v1 tag; v2 proof/selection semantics are not modeled.
#[derive(Clone, Copy)]
pub(super) struct Capture<'a> {
    pub(super) binding: Binding,
    pub(super) session: &'a str,
    pub(super) entry: &'a str,
    pub(super) if_match: &'a str,
    pub(super) generations: Generations,
    pub(super) now: Instant,
    pub(super) deadline: Instant,
}

impl Slot {
    pub(super) fn admit(
        &self,
        sessions: &Sessions,
        user: &Authenticated<'_>,
        request: Capture<'_>,
    ) -> Result<(Work<'_>, Cancel<'_>), Problem> {
        let deadline = request.deadline.min(user.deadline());
        if request.now >= deadline {
            return Err(Problem::Unavailable);
        }
        let session =
            &sessions.control.sessions[sessions.index(request.session).ok_or(Problem::NotFound)?];
        sessions.authorize(
            user,
            Sessions::refs(session),
            Some(&session.authority),
            true,
        )?;
        let controller = user.authorize(Operation::ReadEngine)?.controller_id;
        if tag(
            &session.id,
            controller,
            session.revision,
            user.binding_revision(),
            true,
        ) != request.if_match
        {
            return Err(Problem::StaleRevision);
        }
        let entry = session
            .queue
            .iter()
            .find(|e| e.id == request.entry)
            .ok_or(Problem::InvalidState)?;
        let source = entry.source.scope();
        if !sessions
            .catalog
            .source_for_scope(source)
            .is_some_and(|p| p.same(&entry.source))
        {
            return Err(Problem::InvalidState);
        }
        let basis = Basis {
            binding: request.binding,
            controller,
            authority_revision: user.binding_revision(),
            session: Id::new(&session.id)?,
            entry: Id::new(&entry.id)?,
            revision: session.revision,
            target: session.target,
            source,
            generations: request.generations,
            admitted: request.now,
            deadline,
        };
        let old = self.state.load(Ordering::Acquire);
        if old & MASK != 0 {
            return Err(Problem::RateLimited);
        }
        let generation = old.checked_add(MASK + 1).ok_or(Problem::Unavailable)?;
        self.state
            .compare_exchange(old, generation | WORK, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Problem::RateLimited)?;
        let token = Cancel {
            slot: self,
            generation,
        };
        Ok((
            Work {
                lease: Lease { token, basis },
            },
            token,
        ))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Cancel<'a> {
    slot: &'a Slot,
    generation: u64,
}
impl Cancel<'_> {
    fn is_cancelled(self) -> bool {
        self.slot.state.load(Ordering::Acquire) == self.generation | CANCELLED
    }
    /// True only if this precommit cancellation won; a claimed slot requires
    /// the distinct active-owner revoke fence. No recycling on cancel alone.
    pub(super) fn cancel(self) -> bool {
        for phase in [WORK, READY] {
            if self.transition(phase, CANCELLED) {
                return true;
            }
        }
        false
    }
    fn transition(self, from: u64, to: u64) -> bool {
        self.slot
            .state
            .compare_exchange(
                self.generation | from,
                self.generation | to,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

struct Lease<'a> {
    token: Cancel<'a>,
    basis: Basis,
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        // Only the linear owner can free this generation. No new admission can
        // succeed while any nonzero phase, even cancellation, remains.
        self.token.slot.state.fetch_and(!MASK, Ordering::Release);
    }
}

#[must_use]
pub(super) struct Work<'a> {
    lease: Lease<'a>,
}
impl<'a> Work<'a> {
    /// Called only when the physical worker actually returns with prepared work.
    /// This internal witness alone cannot certify decoding or render readiness.
    pub(super) fn ready(self, now: Instant) -> Result<Ready<'a>, Problem> {
        if now < self.lease.basis.admitted
            || now >= self.lease.basis.deadline
            || !self.lease.token.transition(WORK, READY)
        {
            return Err(Problem::Unavailable);
        }
        Ok(Ready {
            lease: self.lease,
            completed: now,
        })
    }
}

#[must_use]
pub(super) struct Ready<'a> {
    lease: Lease<'a>,
    completed: Instant,
}
impl<'a> Ready<'a> {
    /// The actual current queue/ACL is inspected again under BOTH enclosing
    /// owner locks. No lock acquisition, callback, allocation or I/O here.
    pub(super) fn claim<'owner>(
        self,
        sessions: &'owner Sessions,
        user: &'owner Authenticated<'_>,
        binding: Binding,
        generations: Generations,
        now: Instant,
    ) -> Result<Claim<'a, 'owner>, Problem> {
        let b = self.lease.basis;
        if now < self.completed || now >= b.deadline || now >= user.deadline() {
            return Err(Problem::Unavailable);
        }
        let controller = user.authorize(Operation::ReadEngine)?.controller_id;
        if binding != b.binding
            || controller != b.controller
            || user.binding_revision() != b.authority_revision
        {
            return Err(Problem::Unauthenticated);
        }
        let s = sessions
            .control
            .sessions
            .iter()
            .find(|s| b.session.matches(&s.id))
            .ok_or(Problem::NotFound)?;
        sessions.authorize(user, Sessions::refs(s), Some(&s.authority), true)?;
        if s.revision != b.revision {
            return Err(Problem::StaleRevision);
        }
        if s.target != b.target
            || !s.queue.iter().any(|e| {
                b.entry.matches(&e.id)
                    && sessions
                        .catalog
                        .source_for_scope(b.source)
                        .is_some_and(|p| p.same(&e.source))
            })
            || generations != b.generations
        {
            return Err(Problem::InvalidState);
        }
        if !self.lease.token.transition(READY, CLAIMED) {
            return Err(Problem::Unavailable);
        }
        Ok(Claim {
            _lease: self.lease,
            _sessions: sessions,
            _user: user,
        })
    }
}

/// A linear precommit claim, NOT an accepted command. The shared references
/// prevent dropping the two owner guards or mutating the queue while held.
/// There is intentionally no LAN publish function: receipt capacity and
/// infallible canonical commit must be composed first.
#[must_use]
pub(super) struct Claim<'a, 'owner> {
    _lease: Lease<'a>,
    _sessions: &'owner Sessions,
    _user: &'owner Authenticated<'owner>,
}

const _: () = assert!(std::mem::size_of::<Slot>() == 8);
const _: () = assert!(std::mem::size_of::<Work<'_>>() <= 320);

#[cfg(test)]
mod tests;
