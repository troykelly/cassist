//! Internal start/terminal commit only. No LAN dispatcher calls this module.
use super::*;
use crate::session::reservation::HandoffFence;
use std::sync::Arc;

#[must_use]
pub(super) struct Pending<'a> {
    registry: &'a Registered<'a>,
    key: [u8; 16],
    digest: [u8; 32],
    basis: Basis,
    intent_generation: u64,
    next_revision: u64,
    active: core::Active,
}

/// On the authority→Sessions path. Only a scoped request can consume a key.
pub(super) fn begin<'a>(
    registry: &'a Registered<'a>,
    sessions: &mut Sessions,
    user: &Authenticated<'_>,
    request: Capture<'_>,
    key: &str,
) -> Result<(Pending<'a>, Selected<'a>, Cancel<'a>), Problem> {
    let expires = request.deadline;
    begin_with_fence(
        registry,
        sessions,
        user,
        request,
        key,
        Arc::default(),
        expires,
    )
}

pub(super) fn begin_with_fence<'a>(
    registry: &'a Registered<'a>,
    sessions: &mut Sessions,
    user: &Authenticated<'_>,
    mut request: Capture<'_>,
    key: &str,
    fence: Arc<HandoffFence>,
    resource_deadline: Instant,
) -> Result<(Pending<'a>, Selected<'a>, Cancel<'a>), Problem> {
    let key = uuid(key).ok_or(Problem::Invalid)?;
    request.deadline = request.deadline.min(
        request
            .now
            .checked_add(MAX_AGE)
            .ok_or(Problem::Unavailable)?,
    );
    if !valid_revision(request.if_match) || !core::valid_id(request.entry) {
        return Err(Problem::Invalid);
    }
    let index = sessions.index(request.session).ok_or(Problem::NotFound)?;
    let session = &sessions.control.sessions[index];
    let refs = Sessions::refs(session);
    sessions.authorize(user, refs, Some(&session.authority), true)?;
    let controller = user.authorize(Operation::ReadEngine)?.controller_id;
    let source = session
        .queue
        .iter()
        .find(|e| e.id == request.entry)
        .ok_or(Problem::InvalidState)?
        .source
        .scope();
    registry.authorize_selection(source, session.target, sessions, user)?;
    while sessions
        .receipts
        .front()
        .is_some_and(|r| request.now.saturating_duration_since(r.at) >= MAX_AGE)
    {
        sessions.receipts.pop_front();
    }
    if let Some(old) = sessions.receipt(controller, key) {
        sessions.authorize_existing(user, controller, &old.id, None, true)?;
        sessions.authorize_receipt_refs(user, old)?;
        return Err(Problem::IdempotencyConflict);
    }
    if sessions.receipts.len() >= 1024
        || sessions
            .receipts
            .iter()
            .filter(|r| r.controller == controller)
            .count()
            >= 64
    {
        return Err(Problem::ReplayCapacity);
    }
    let digest = Sha256::digest(
        serde_json::to_vec(&(
            "private-start",
            request.session,
            request.entry,
            request.if_match,
        ))
        .map_err(|_| Problem::Unavailable)?,
    )
    .into();
    sessions
        .receipts
        .try_reserve(1)
        .map_err(|_| Problem::Unavailable)?;
    sessions.receipts.push_back(Receipt {
        at: request.now,
        controller,
        key,
        binding: digest,
        id: request.session.to_owned(),
        refs,
        kind: Committed::Rejected,
        view: user.binding_revision(),
        socket: Some(request.binding.socket),
        graph: Some(registry.graph_alias.into()),
    });
    if session.active.is_some() {
        return Err(Problem::InvalidState);
    }
    let next_revision = session
        .revision
        .checked_add(1)
        .filter(|n| *n < u64::MAX)
        .ok_or(Problem::Unavailable)?;
    let (selected, cancel) = registry.capture(sessions, user, request)?;
    let basis = selected.work.lease.basis;
    let intent_generation = selected.work.lease.token.generation;
    let active = core::Active {
        fence,
        entry: request.entry.to_owned(),
        generation: format!("g{next_revision}"),
        revision: next_revision,
    };
    let session = &mut sessions.control.sessions[index];
    // Two bounded history inserts: start, and exactly one terminal transition.
    session
        .changes
        .try_reserve((core::MAX_CHANGES - session.changes.len()).min(2))
        .map_err(|_| Problem::Unavailable)?;
    user.register_output(&active.fence, basis.deadline, resource_deadline)?;
    Ok((
        Pending {
            registry,
            key,
            digest,
            basis,
            intent_generation,
            next_revision,
            active,
        },
        selected,
        cancel,
    ))
}

#[must_use]
pub(super) struct Release<'a> {
    registry: &'a Registered<'a>,
    basis: Basis,
    key: [u8; 16],
    digest: [u8; 32],
    revision: u64,
}

pub(super) struct PrivateReceipt {
    pub(super) revision: u64,
}

impl<'a> Pending<'a> {
    pub(super) fn fence(&self) -> Arc<HandoffFence> {
        Arc::clone(&self.active.fence)
    }

    /// Authority→try_sessions already held. The isolated stream owner is
    /// serialized across the clock sample, revalidation and final move. No
    /// owner callbacks, I/O or fallible allocations after the claim CAS.
    #[allow(clippy::too_many_arguments)] // two owner guards and two clock domains are explicit
    pub(super) fn commit<'o, Sink: FnMut(Datagram<'_>) -> io::Result<()>>(
        self,
        staged: &mut Staged<'a, 'o, Sink>,
        live: &'a Registered<'a>,
        sessions: &mut Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        clock: &mut BroadcastClock,
        now: (Instant, u64),
    ) -> Result<(Published<'a, 'o, Sink>, Release<'a>), Problem> {
        if binding != self.basis.binding {
            return Err(Problem::Unauthenticated);
        }
        if !std::ptr::eq(self.registry, live)
            || !std::ptr::eq(staged.registry, live)
            || !std::ptr::eq(staged.fence, Arc::as_ptr(&self.active.fence))
        {
            return Err(Problem::InvalidState);
        }
        let receipt = sessions
            .receipts
            .iter()
            .position(|r| {
                r.controller == self.basis.controller
                    && r.key == self.key
                    && r.binding == self.digest
                    && r.socket == Some(binding.socket)
                    && r.view == self.basis.authority_revision
                    && self.basis.session.matches(&r.id)
                    && matches!(r.kind, Committed::Rejected)
            })
            .ok_or(Problem::Unavailable)?;
        let index = sessions
            .control
            .sessions
            .iter()
            .position(|s| self.basis.session.matches(&s.id))
            .ok_or(Problem::NotFound)?;
        let session = &sessions.control.sessions[index];
        if session.active.is_some() || session.revision != self.basis.revision {
            return Err(Problem::StaleRevision);
        }
        live.authorize(&self.basis, sessions, user)?;
        if !staged
            .stream
            .as_ref()
            .is_some_and(|s| s.can_publish(clock, now.1))
        {
            return Err(Problem::Unavailable);
        }
        let ready = staged.ready.take().ok_or(Problem::Unavailable)?;
        if ready.lease.basis != self.basis || ready.lease.token.generation != self.intent_generation
        {
            return Err(Problem::InvalidState);
        }
        let lease = ready
            .claim(sessions, user, binding, live.generations, now.0)?
            ._lease;
        // The slot CAS excludes precommit cancellation. Authority transfer
        // checks the fence against physical revocation before removing the
        // credential deadline. From there on, acceptance is infallible.
        user.commit_output(&self.active.fence, now.0)?;
        let fence = Arc::clone(&self.active.fence);
        let session = &mut sessions.control.sessions[index];
        session.active = Some(self.active);
        session.record(self.next_revision, now.0);
        sessions.receipts[receipt].kind = Committed::Started(self.next_revision);
        let refs = Sessions::refs(session);
        sessions.watches.changed(
            &session.id,
            &session.authority,
            None,
            Some(refs),
            Some(refs),
        );
        Ok((
            Published {
                stream: staged.stream.take().expect("checked isolated stream"),
                fence,
                _lease: lease,
            },
            Release {
                registry: live,
                basis: self.basis,
                key: self.key,
                digest: self.digest,
                revision: self.next_revision,
            },
        ))
    }
}

impl<'a> Release<'a> {
    /// One-shot under freshly authenticated authority→try_sessions. Historical
    /// source/graph and current full session must both remain in scope.
    pub(super) fn receipt(
        self,
        live: &Registered<'_>,
        sessions: &Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
    ) -> Result<PrivateReceipt, Problem> {
        if now >= self.basis.deadline || now >= user.deadline() {
            return Err(Problem::Unavailable);
        }
        if binding != self.basis.binding
            || user.binding_revision() != self.basis.authority_revision
            || user.authorize(Operation::ReadEngine)?.controller_id != self.basis.controller
        {
            return Err(Problem::Unauthenticated);
        }
        if !std::ptr::eq(self.registry, live) {
            return Err(Problem::Unavailable);
        }
        live.authorize(&self.basis, sessions, user)?;
        let old = sessions
            .receipt(self.basis.controller, self.key)
            .filter(|r| {
                r.binding == self.digest
                    && matches!(r.kind, Committed::Started(v) if v == self.revision)
            })
            .ok_or(Problem::Unavailable)?;
        let session =
            &sessions.control.sessions[sessions.index(&old.id).ok_or(Problem::NotFound)?];
        sessions.authorize(user, old.refs, Some(&session.authority), true)?;
        sessions.authorize(
            user,
            Sessions::refs(session),
            Some(&session.authority),
            true,
        )?;
        Ok(PrivateReceipt {
            revision: self.revision,
        })
    }
}

/// Owner path for explicit route/rebind/ACL loss. Close admission now; do
/// not acknowledge a terminal transition while an admitted send is in flight.
/// Normal EOF/error/drop already revokes the same fence via stream teardown.
pub(super) fn terminal(
    sessions: &mut Sessions,
    id: &str,
    generation: u64,
    fence: &Arc<HandoffFence>,
    now: Instant,
    revoke: bool,
) -> bool {
    let Some(index) = sessions.index(id) else {
        return false;
    };
    let session = &mut sessions.control.sessions[index];
    let Some(active) = session
        .active
        .as_ref()
        .filter(|a| a.revision == generation && Arc::ptr_eq(&a.fence, fence))
    else {
        return false;
    };
    if (!revoke && !active.fence.revoked()) || !active.fence.revoke() {
        return false;
    }
    session.active = None;
    session.record(generation + 1, now);
    let refs = Sessions::refs(session);
    sessions.watches.changed(
        &session.id,
        &session.authority,
        None,
        Some(refs),
        Some(refs),
    );
    true
}

/// One bounded reconciliation tick. The private owner runs this after a
/// terminal event, including exceptional drop, before admitting replacement.
/// No external progress is inferred from this command-state transition.
pub(super) fn reconcile(sessions: &mut Sessions, now: Instant) {
    for s in &mut sessions.control.sessions {
        let Some(a) = s.active.as_ref() else {
            continue;
        };
        if !a.fence.revoked() || !a.fence.revoke() {
            continue;
        }
        let revision = a.revision + 1;
        s.active = None;
        s.record(revision, now);
        let refs = Sessions::refs(s);
        sessions
            .watches
            .changed(&s.id, &s.authority, None, Some(refs), Some(refs));
    }
}
