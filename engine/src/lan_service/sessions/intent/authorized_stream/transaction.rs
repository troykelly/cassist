//! Internal start, seek, source switch and terminal commits. No LAN dispatcher.
use super::*;
use crate::session::reservation::HandoffFence;
use std::sync::Arc;
use std::time::Duration;

const MAX_SEEK_AGE: Duration = Duration::from_secs(5);

#[must_use]
pub(super) struct Pending<'a> {
    registry: &'a Registered<'a>,
    key: [u8; 16],
    digest: [u8; 32],
    basis: Basis,
    intent_generation: u64,
    next_revision: u64,
    active: core::Active,
    resource_deadline: Instant,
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
        start_revision: next_revision,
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
            resource_deadline,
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
                resource_deadline: self.resource_deadline,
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
        if let (Some(active), Some(url)) = (&session.active, &live.url) {
            // A start receipt never changes its historical refs or revision.
            // But releasing it cannot bypass the currently selected URL graph
            // scope (including the exact instance-local catalog identity).
            if !session
                .queue
                .iter()
                .any(|entry| entry.id == active.entry && entry.source.same(&url.local))
            {
                live.authorize_url_entry(url, session, &active.entry, sessions, user)?;
            }
        }
        Ok(PrivateReceipt {
            revision: self.revision,
        })
    }
}

/// One explicit trusted intent. Allocate the new generation before taking
/// authority or Sessions locks; a stale plan cannot be redirected or retried.
#[must_use]
pub(super) struct SeekPlan {
    expected_revision: u64,
    next_revision: u64,
    generation: String,
}

impl SeekPlan {
    pub(super) fn new(expected_revision: u64) -> Result<Self, Problem> {
        let next_revision = expected_revision
            .checked_add(1)
            .filter(|n| *n < u64::MAX) // reserve a terminal revision
            .ok_or(Problem::Unavailable)?;
        Ok(Self {
            expected_revision,
            next_revision,
            generation: format!("g{next_revision}"),
        })
    }

    /// Called with fresh Control authorization under authority→try_sessions.
    /// Only the same exact owner and source may enter this transaction.
    #[allow(clippy::too_many_arguments)] // explicit owner, guards, and deadlines
    pub(super) fn authorize<'a, Sink>(
        self,
        live: &'a Registered<'a>,
        published: &Published<'a, '_, Sink>,
        sessions: &mut Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
        deadline: Instant,
    ) -> Result<Seek<'a>, Problem> {
        let seek = self.bind(live, published, user, now, deadline)?;
        let index = seek.check(&published.fence, sessions, user, binding, now)?;
        reserve_transition_history(&mut sessions.control.sessions[index])?;
        Ok(seek)
    }

    fn bind<'a, Sink>(
        self,
        live: &'a Registered<'a>,
        published: &Published<'a, '_, Sink>,
        user: &Authenticated<'_>,
        now: Instant,
        deadline: Instant,
    ) -> Result<Seek<'a>, Problem> {
        if !std::ptr::eq(published._lease.token.slot, &live.intent) {
            return Err(Problem::InvalidState);
        }
        let basis = published._lease.basis;
        // The only constructor for Published commits exactly basis.revision+1.
        let started = basis.revision.checked_add(1).ok_or(Problem::Unavailable)?;
        Ok(Seek {
            plan: self,
            live,
            basis,
            started,
            fence: Arc::clone(&published.fence),
            admitted: now,
            deadline: now
                .checked_add(MAX_SEEK_AGE)
                .ok_or(Problem::Unavailable)?
                .min(deadline)
                .min(user.deadline()),
        })
    }
}

fn reserve_transition_history(session: &mut core::Session) -> Result<(), Problem> {
    let changes = &mut session.changes;
    // The content transition and terminal both fit without allocation after claim.
    changes
        .try_reserve((core::MAX_CHANGES - changes.len()).min(2))
        .map_err(|_| Problem::Unavailable)
}

#[must_use]
pub(super) struct Seek<'a> {
    plan: SeekPlan,
    live: &'a Registered<'a>,
    basis: Basis,
    started: u64,
    fence: Arc<HandoffFence>,
    admitted: Instant,
    deadline: Instant,
}

impl Seek<'_> {
    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    fn check(
        &self,
        fence: &Arc<HandoffFence>,
        sessions: &Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
    ) -> Result<usize, Problem> {
        let b = self.basis;
        if binding != b.binding
            || user.binding_revision() != b.authority_revision
            || user.authorize(Operation::ReadEngine)?.controller_id != b.controller
        {
            return Err(Problem::Unauthenticated);
        }
        if now < self.admitted || now >= self.deadline || now >= user.deadline() {
            return Err(Problem::Unavailable);
        }
        let index = sessions
            .control
            .sessions
            .iter()
            .position(|s| b.session.matches(&s.id))
            .ok_or(Problem::NotFound)?;
        let session = &sessions.control.sessions[index];
        sessions.authorize(
            user,
            Sessions::refs(session),
            Some(&session.authority),
            true,
        )?;
        self.live.authorize(&b, sessions, user)?;
        if session.revision != self.plan.expected_revision {
            return Err(Problem::StaleRevision);
        }
        if !Arc::ptr_eq(&self.fence, fence)
            || !session.active.as_ref().is_some_and(|active| {
                active.start_revision == self.started
                    && Arc::ptr_eq(&active.fence, fence)
                    && b.entry.matches(&active.entry)
            })
            || session.target != b.target
            || self.live.generations != b.generations
            || !session.queue.iter().any(|entry| {
                b.entry.matches(&entry.id)
                    && sessions
                        .catalog
                        .source_for_scope(b.source)
                        .is_some_and(|from_catalog| from_catalog.same(&entry.source))
            })
        {
            return Err(Problem::InvalidState);
        }
        if fence.revoked() {
            return Err(Problem::Unavailable);
        }
        Ok(index)
    }

    /// Authority→try_sessions held. Apply must be the staged stream's exact
    /// fence claim: recheck the deadline, immutable lease, and owner at claim;
    /// return an error only if no state changed, or apply infallibly once won.
    /// No allocation, I/O, waits, or external callback in the claim.
    pub(super) fn commit(
        self,
        fence: &Arc<HandoffFence>,
        sessions: &mut Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
        apply: impl FnOnce(Instant) -> Result<(), Problem>,
    ) -> Result<u64, Problem> {
        let index = self.check(fence, sessions, user, binding, now)?;
        let session = &mut sessions.control.sessions[index];
        let capacity = session.changes.len() + (core::MAX_CHANGES - session.changes.len()).min(2);
        if session.changes.capacity() < capacity {
            return Err(Problem::Unavailable);
        }
        apply(self.deadline)?;
        session.active.as_mut().expect("checked active").generation = self.plan.generation;
        session.record(self.plan.next_revision, now);
        let refs = Sessions::refs(session);
        sessions.watches.changed(
            &session.id,
            &session.authority,
            None,
            Some(refs),
            Some(refs),
        );
        Ok(self.plan.next_revision)
    }
}

/// A single trusted local→URL selection, not an edit of the active queue.
/// Strings required for canonical publication are allocated off-lock.
#[must_use]
pub(super) struct SwitchPlan {
    revision: SeekPlan,
    old_generation: String,
    to_entry: String,
}

impl SwitchPlan {
    pub(super) fn new(expected_revision: u64, to_entry: &str) -> Result<Self, Problem> {
        if !core::valid_id(to_entry) {
            return Err(Problem::Invalid);
        }
        Ok(Self {
            revision: SeekPlan::new(expected_revision)?,
            old_generation: format!("g{expected_revision}"),
            to_entry: to_entry.to_owned(),
        })
    }

    /// Consume the exact policy only for the live owner and session named by
    /// the grant. No HTTP work or independent source authority is minted here.
    #[allow(clippy::too_many_arguments)] // exact grant, owner, guards and clocks
    pub(super) fn authorize<'a, Sink>(
        self,
        grant: UrlGrant,
        live: &'a Registered<'a>,
        published: &Published<'a, '_, Sink>,
        sessions: &mut Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
        deadline: Instant,
    ) -> Result<(Switch<'a>, FixedHttpsWave), Problem> {
        if grant.session != published._lease.basis.session
            || now >= published.resource_deadline
            || grant.valid_through < published.resource_deadline
        {
            return Err(Problem::Unavailable);
        }
        let seek = self.revision.bind(
            live,
            published,
            user,
            now,
            deadline.min(published.resource_deadline),
        )?;
        let switch = Switch {
            seek,
            old_generation: self.old_generation,
            to_entry: self.to_entry,
            registration: grant.registration,
        };
        let index = switch.check(&published.fence, sessions, user, binding, now)?;
        reserve_transition_history(&mut sessions.control.sessions[index])?;
        Ok((switch, grant.policy))
    }
}

#[must_use]
pub(super) struct Switch<'a> {
    // Reuse the original start-basis check: this vertical only permits a
    // transition from the starting local entry, never another URL switch.
    seek: Seek<'a>,
    old_generation: String,
    to_entry: String,
    registration: Arc<UrlRegistration>,
}

impl Switch<'_> {
    pub(super) fn deadline(&self) -> Instant {
        self.seek.deadline()
    }

    fn check(
        &self,
        fence: &Arc<HandoffFence>,
        sessions: &Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
    ) -> Result<usize, Problem> {
        let index = self.seek.check(fence, sessions, user, binding, now)?;
        let session = &sessions.control.sessions[index];
        if self.seek.basis.entry.matches(&self.to_entry)
            || session
                .active
                .as_ref()
                .is_none_or(|a| a.generation != self.old_generation)
        {
            return Err(Problem::InvalidState);
        }
        self.seek.live.authorize_url_entry(
            &self.registration,
            session,
            &self.to_entry,
            sessions,
            user,
        )?;
        Ok(index)
    }

    /// Authority→try_sessions held, paired with the same launch's physically
    /// staged switch result. The stream claim rechecks time, cancellation,
    /// old mapping and fence; on error nothing may have been applied. Once
    /// the claim wins all remaining canonical mutations are infallible.
    pub(super) fn commit(
        self,
        fence: &Arc<HandoffFence>,
        sessions: &mut Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
        apply: impl FnOnce(Instant) -> Result<(), Problem>,
    ) -> Result<u64, Problem> {
        let index = self.check(fence, sessions, user, binding, now)?;
        let session = &mut sessions.control.sessions[index];
        let capacity = session.changes.len() + (core::MAX_CHANGES - session.changes.len()).min(2);
        if session.changes.capacity() < capacity {
            return Err(Problem::Unavailable);
        }
        apply(self.deadline())?;
        let active = session.active.as_mut().expect("checked active");
        active.entry = self.to_entry;
        active.generation = self.seek.plan.generation;
        let revision = self.seek.plan.next_revision;
        session.record(revision, now);
        let refs = Sessions::refs(session);
        sessions.watches.changed(
            &session.id,
            &session.authority,
            None,
            Some(refs),
            Some(refs),
        );
        Ok(revision)
    }
}

/// Owner path for explicit route/rebind/ACL loss. Close admission now; do
/// not acknowledge a terminal transition while an admitted send is in flight.
/// Normal EOF/error/drop already revokes the same fence via stream teardown.
pub(super) fn terminal(
    sessions: &mut Sessions,
    id: &str,
    start_revision: u64,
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
        .filter(|a| a.start_revision == start_revision && Arc::ptr_eq(&a.fence, fence))
    else {
        return false;
    };
    if (!revoke && !active.fence.revoked()) || !active.fence.revoke() {
        return false;
    }
    session.active = None;
    let revision = session
        .revision
        .checked_add(1)
        .expect("active publication reserves a terminal revision");
    session.record(revision, now);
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
        let revision = s
            .revision
            .checked_add(1)
            .expect("active publication reserves a terminal revision");
        s.active = None;
        s.record(revision, now);
        let refs = Sessions::refs(s);
        sessions
            .watches
            .changed(&s.id, &s.authority, None, Some(refs), Some(refs));
    }
}
