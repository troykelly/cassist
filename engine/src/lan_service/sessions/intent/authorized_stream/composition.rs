//! One-shot composition for a prequalified, immutable local WAV and fixed
//! route. This is downstream of manager authentication and provisioning.
use super::{transaction::Pending, worker::Schedule, *};
#[cfg(test)]
use crate::session::reservation::Decoded;
use crate::{
    broadcast_clock::ptp::{self, window::Budget},
    lan_service::ws,
    rtp::MulticastSender,
    session::reservation::{DecodeJob, HandoffFence, SwitchGate},
    url_source::FixedHttpsWave,
};
use std::{net::SocketAddr, num::NonZeroU64, sync::TryLockError};

pub(super) enum Sink {
    Fixed(MulticastSender),
    #[cfg(test)]
    Loopback(std::net::UdpSocket),
}

impl Sink {
    fn matches(&self, owner: &Owner) -> bool {
        match self {
            Self::Fixed(sender) => {
                sender.destination() == Some(SocketAddr::V4(owner.destination()))
            }
            #[cfg(test)]
            Self::Loopback(socket) => socket.peer_addr().is_ok_and(|peer| peer.ip().is_loopback()),
        }
    }

    fn send(&self, datagram: Datagram<'_>) -> io::Result<()> {
        match self {
            Self::Fixed(sender) => sender.send_packed(datagram),
            #[cfg(test)]
            Self::Loopback(socket) => {
                let mut packet = [0; 204];
                if datagram.header().len() + datagram.payload().len() != packet.len() {
                    return Err(io::Error::other("not one L16 stereo packet"));
                }
                let split = datagram.header().len();
                packet[..split].copy_from_slice(datagram.header());
                packet[split..].copy_from_slice(datagram.payload());
                if socket.send(&packet)? != packet.len() {
                    return Err(io::Error::other("incomplete UDP"));
                }
                Ok(())
            }
        }
    }
}

/// Construct before starting the service and move the returned catalog into
/// it. The owner retains the exact catalog source, not just its spelling.
pub(super) struct Route<'a> {
    registered: Registered<'a>,
    source: SourceRef,
    sink: Sink,
}

impl<'a> Route<'a> {
    pub(super) fn new(
        aliases: [&'a str; 3],
        wave: &'a LocalWave,
        owner: &'a Owner,
        nodes: (NodeId, NodeId),
        generations: Generations,
        sink: Sink,
    ) -> Result<(SessionCatalog, Self), Problem> {
        Self::new_with_sources(aliases, wave, owner, nodes, generations, sink, None)
    }

    pub(super) fn new_with_sources(
        aliases: [&'a str; 3],
        wave: &'a LocalWave,
        owner: &'a Owner,
        nodes: (NodeId, NodeId),
        generations: Generations,
        sink: Sink,
        url: Option<&str>,
    ) -> Result<(SessionCatalog, Self), Problem> {
        if !sink.matches(owner) {
            return Err(Problem::InvalidState);
        }
        let registered = Registered::new(aliases, wave, owner, nodes, generations)?;
        let sources = [aliases[0], url.unwrap_or(aliases[0])];
        let catalog =
            SessionCatalog::new(&[aliases[1]], &sources[..1 + usize::from(url.is_some())])
                .map_err(|_| Problem::Invalid)?;
        let registered = if let Some(url) = url {
            registered.with_url(&catalog, url)?
        } else {
            registered
        };
        let source = catalog.source(aliases[0]).ok_or(Problem::Invalid)?.clone();
        Ok((
            catalog,
            Self {
                registered,
                source,
                sink,
            },
        ))
    }

    fn check_catalog(&self, sessions: &Sessions) -> Result<(), Problem> {
        if !sessions
            .catalog
            .source(self.source.id())
            .is_some_and(|source| source.same(&self.source))
        {
            return Err(Problem::InvalidState);
        }
        Ok(())
    }

    pub(super) fn begin<'r>(
        &'r mut self,
        state: &'r State,
        admission: &ws::Admission<'_>,
        request: Request<'_>,
        lease: ResourceLease<'r>,
    ) -> Result<Preparing<'r>, Problem> {
        let binding = socket_binding(state, admission)?;
        let (pending, selected, _) = admission.authorized_at(state, |user, now| {
            let mut sessions = try_sessions(state)?;
            self.check_catalog(&sessions)?;
            if now.monotonic >= lease.expires
                || now.monotonic >= request.deadline
                || lease.fence.revoked()
            {
                return Err(Problem::Unavailable);
            }
            transaction::begin_with_fence(
                &self.registered,
                &mut sessions,
                user,
                Capture {
                    binding,
                    session: request.session,
                    entry: request.entry,
                    if_match: request.if_match,
                    generations: self.registered.generations,
                    now: now.monotonic,
                    deadline: request.deadline.min(lease.expires).min(user.deadline()),
                },
                request.key,
                Arc::clone(lease.fence),
                lease.expires,
            )
        })?;
        Ok(Preparing {
            route: self,
            state,
            binding,
            pending,
            selected,
            lease,
            retire: Retire(lease.fence),
        })
    }
}

pub(super) struct Request<'a> {
    pub(super) session: &'a str,
    pub(super) entry: &'a str,
    pub(super) if_match: &'a str,
    pub(super) key: &'a str,
    pub(super) deadline: Instant,
}

/// Caller must independently monitor delegation, route and expiry and revoke
/// this exact fence, including while the owner is blocked off-lock. This
/// owner also checks the expiry at begin, commit, and at every actual send.
#[derive(Clone, Copy)]
pub(super) struct ResourceLease<'a> {
    pub(super) fence: &'a Arc<HandoffFence>,
    pub(super) expires: Instant,
}

struct Retire<'a>(&'a Arc<HandoffFence>);

impl Drop for Retire<'_> {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

fn socket_binding(state: &State, admission: &ws::Admission<'_>) -> Result<Binding, Problem> {
    let mut decoded = [0; 18];
    match URL_SAFE_NO_PAD.decode_slice(&state.instance, &mut decoded) {
        Ok(16) => Ok(Binding {
            instance: decoded[..16].try_into().expect("exact instance width"),
            socket: admission.connection_id(),
        }),
        _ => Err(Problem::Unavailable),
    }
}

fn try_sessions(state: &State) -> Result<std::sync::MutexGuard<'_, Sessions>, Problem> {
    state
        .sessions
        .as_ref()
        .ok_or(Problem::CapabilityUnsupported)?
        .try_lock()
        .map_err(|e| match e {
            TryLockError::WouldBlock => Problem::RateLimited,
            TryLockError::Poisoned(_) => Problem::Unavailable,
        })
}

pub(super) struct Preparing<'a> {
    route: &'a Route<'a>,
    state: &'a State,
    binding: Binding,
    pending: Pending<'a>,
    selected: Selected<'a>,
    lease: ResourceLease<'a>,
    retire: Retire<'a>,
}

pub(super) struct Output<'a, 'o> {
    pub(super) control: &'o ProcessingControl,
    pub(super) render: &'o mut ProcessingRender,
    pub(super) output: &'o mut SessionOutput,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) scratch: &'o mut [f32; 96],
    pub(super) frame: u64,
    pub(super) budget: Budget,
    pub(super) gap: NonZeroU64,
    pub(super) ssrc: u32,
    pub(super) sequence: u16,
}

#[cfg_attr(test, derive(Debug))]
pub(super) enum StartError {
    Problem(Problem),
    Stage(Error),
}

impl<'a> Preparing<'a> {
    /// No service lock is held during preparation; the same socket is checked
    /// again on commit. A dropped/failed claim closes the exact resource fence.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn stage_and_commit<'o>(
        self,
        admission: &ws::Admission<'_>,
        output: Output<'a, 'o>,
        clock: &mut BroadcastClock,
        #[cfg(test)] schedule: &impl Schedule,
        #[cfg(test)] after_stage: impl FnOnce(),
    ) -> Result<Running<'a, 'o, impl FnMut(Datagram<'_>) -> io::Result<()> + 'a>, StartError> {
        #[cfg(not(test))]
        let schedule = worker::Monotonic::new();
        let Self {
            route,
            state,
            binding,
            pending,
            selected,
            lease,
            retire,
        } = self;
        let expires = lease.expires;
        let sink = &route.sink;
        let mut staged = selected
            .stage(
                Preflight {
                    output: output.output,
                    control: output.control,
                    render: output.render,
                    clock,
                    scratch: output.scratch,
                    frame: output.frame,
                    cancelled: output.cancelled,
                    stream: StreamStart {
                        fence: lease.fence,
                        budget: output.budget,
                        min_gap_ns: output.gap,
                        ssrc: output.ssrc,
                        sequence: output.sequence,
                    },
                },
                || schedule.sample(),
                || schedule.now(),
                Instant::now,
                move |datagram| {
                    if Instant::now() >= expires {
                        return Err(io::Error::other("resource lease expired"));
                    }
                    sink.send(datagram)
                },
            )
            .map_err(StartError::Stage)?;
        #[cfg(test)]
        after_stage();
        let (published, release) = admission
            .authorized_at(state, |user, now| {
                let mut sessions = try_sessions(state)?;
                let fresh = socket_binding(state, admission)?;
                if fresh != binding || now.monotonic >= expires {
                    return Err(Problem::Unauthenticated);
                }
                pending.commit(
                    &mut staged,
                    &route.registered,
                    &mut sessions,
                    user,
                    fresh,
                    clock,
                    (now.monotonic, schedule.now().ok_or(Problem::Unavailable)?),
                )
            })
            .map_err(StartError::Problem)?;
        Ok(Running {
            published,
            release: Some(release),
            cleanup: Cleanup { state, retire },
            binding,
            route,
            expires,
            #[cfg(all(target_os = "linux", not(test)))]
            schedule,
        })
    }
}

/// Field order is teardown order: drop the exact publication and its intent
/// lease before reconciling the canonical session. No LAN locks survive commit.
pub(super) struct Running<'a, 'o, SendPacket: FnMut(Datagram<'_>) -> io::Result<()>> {
    published: Published<'a, 'o, SendPacket>,
    release: Option<transaction::Release<'a>>,
    cleanup: Cleanup<'a>,
    binding: Binding,
    route: &'a Route<'a>,
    expires: Instant,
    #[cfg(all(target_os = "linux", not(test)))]
    schedule: worker::Monotonic,
}

/// An affirmative, one-shot decision of the trusted in-process owner.
/// This is not constructed from a read or a historic start receipt. No LAN
/// dispatcher or manager issuer is provided by this composition.
#[derive(Clone, Copy)]
pub(super) struct SeekIntent {
    pub(super) expected_revision: u64,
    pub(super) programme: u64,
    pub(super) frame: u64,
    pub(super) deadline: Instant,
}

/// Supplied by the trusted composer, not decoded from a control message.
/// The original resource lease is the only live authority after acceptance.
pub(super) struct UrlIntent<'a> {
    pub(super) at: SeekIntent,
    pub(super) session: &'a str,
    pub(super) entry: &'a str,
    pub(super) policy: FixedHttpsWave,
    pub(super) valid_through: Instant,
    pub(super) gate: std::sync::Arc<SwitchGate>,
}

enum Change<'a> {
    Seek(SeekIntent),
    Url(UrlIntent<'a>),
}

enum AuthorizedChange<'a> {
    Seek(transaction::Seek<'a>),
    Url(transaction::Switch<'a>),
}

impl AuthorizedChange<'_> {
    fn deadline(&self) -> Instant {
        match self {
            Self::Seek(seek) => seek.deadline(),
            Self::Url(switch) => switch.deadline(),
        }
    }
}

impl<'a, SendPacket: FnMut(Datagram<'_>) -> io::Result<()>> Running<'a, '_, SendPacket> {
    /// Run the same paced owner with one optional, separately authorized seek.
    /// A rejected candidate does not stop otherwise valid original playback.
    #[cfg(all(target_os = "linux", not(test)))]
    pub(super) fn run_with_seek(
        mut self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        mut captures: worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
        admission: &ws::Admission<'_>,
        intent: SeekIntent,
    ) -> (worker::End, worker::Cost) {
        self.drive_change(
            clock,
            ptp,
            &mut captures,
            runtime,
            admission,
            Change::Seek(intent),
        )
    }

    #[cfg(any(target_os = "linux", test))]
    #[allow(clippy::too_many_arguments)]
    fn drive_change(
        &mut self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        captures: &mut worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
        admission: &ws::Admission<'_>,
        change: Change<'_>,
        #[cfg(test)] schedule: &impl Schedule,
    ) -> (worker::End, worker::Cost) {
        #[cfg(not(test))]
        let schedule = &self.schedule;
        let state = self.cleanup.state;
        let route = self.route;
        let expires = self.expires;
        let fence = std::sync::Arc::clone(&self.published.fence);
        let (intent, gate) = match &change {
            Change::Seek(intent) => (intent, None),
            Change::Url(url) => (&url.at, Some(std::sync::Arc::clone(&url.gate))),
        };
        let SeekIntent {
            expected_revision,
            programme,
            frame,
            deadline,
        } = *intent;
        enum Plan<'a> {
            Seek(reservation::SeekWork<'a>, transaction::SeekPlan),
            Url(
                (reservation::SwitchWork<'a>, std::time::Duration),
                transaction::SwitchPlan,
                super::UrlGrant,
                std::sync::Arc<SwitchGate>,
            ),
        }
        let seek = (|| {
            // Prepare owned metadata before taking LAN authority or session
            // guards. No source I/O is possible until authorize returns.
            let plan = match change {
                Change::Seek(_) => Plan::Seek(
                    self.published
                        .stream
                        .seek_work(programme, frame)
                        .ok_or(Problem::InvalidState)?,
                    transaction::SeekPlan::new(expected_revision)?,
                ),
                Change::Url(url) => Plan::Url(
                    self.published
                        .stream
                        .switch_work(programme, frame, std::sync::Arc::clone(&url.gate))
                        .ok_or(Problem::InvalidState)?,
                    transaction::SwitchPlan::new(expected_revision, url.entry)?,
                    route
                        .registered
                        .url_grant(url.session, url.policy, url.valid_through)?,
                    url.gate,
                ),
            };
            let (work, authorized) = admission.try_authorized_at(
                state,
                #[cfg(test)]
                ClockSample::now,
                |user, now| {
                    let mut sessions = try_sessions(state)?;
                    route.check_catalog(&sessions)?;
                    let binding = socket_binding(state, admission)?;
                    let deadline = deadline.min(expires);
                    match plan {
                        Plan::Seek(work, plan) => {
                            let authorized = plan.authorize(
                                &route.registered,
                                &self.published,
                                &mut sessions,
                                user,
                                binding,
                                now.monotonic,
                                deadline,
                            )?;
                            Ok((
                                worker::MappingWork::Seek(work),
                                AuthorizedChange::Seek(authorized),
                            ))
                        }
                        Plan::Url((work, min_lead), plan, grant, gate) => {
                            if !gate.pending() {
                                return Err(Problem::Unavailable);
                            }
                            let (authorized, policy) = plan.authorize(
                                grant,
                                &route.registered,
                                &self.published,
                                &mut sessions,
                                user,
                                binding,
                                now.monotonic,
                                deadline,
                            )?;
                            // Do not fetch for a boundary the paced owner
                            // cannot reach before this authorization ends.
                            if now
                                .monotonic
                                .checked_add(min_lead)
                                .is_none_or(|at| at >= authorized.deadline())
                            {
                                return Err(Problem::Unavailable);
                            }
                            Ok((
                                worker::MappingWork::Url { work, policy, gate },
                                AuthorizedChange::Url(authorized),
                            ))
                        }
                    }
                },
            )?;
            Ok::<_, Problem>(worker::SeekOnce {
                programme,
                work,
                deadline: authorized.deadline().min(expires),
                commit: move |apply: &mut reservation::SeekApply<'_>| {
                    #[cfg(test)]
                    schedule.before_seek_publish();
                    let _published = admission.try_authorized_at(
                        state,
                        #[cfg(test)]
                        || schedule.seek_authority_sample(),
                        |user, now| {
                            let mut sessions = try_sessions(state)?;
                            route.check_catalog(&sessions)?;
                            let binding = socket_binding(state, admission)?;
                            let apply = |deadline: Instant| {
                                #[cfg(test)]
                                schedule.before_seek_apply();
                                #[cfg(test)]
                                let now = || schedule.seek_now();
                                #[cfg(not(test))]
                                let now = Instant::now;
                                if apply(deadline.min(expires), &now) {
                                    Ok(())
                                } else {
                                    Err(Problem::Unavailable)
                                }
                            };
                            match authorized {
                                AuthorizedChange::Seek(seek) => seek.commit(
                                    &fence,
                                    &mut sessions,
                                    user,
                                    binding,
                                    now.monotonic,
                                    apply,
                                ),
                                AuthorizedChange::Url(switch) => switch.commit(
                                    &fence,
                                    &mut sessions,
                                    user,
                                    binding,
                                    now.monotonic,
                                    apply,
                                ),
                            }
                        },
                    );
                    #[cfg(test)]
                    schedule.after_seek_publish(&_published);
                },
            })
        })();
        // Nothing is pending after a denial, so a later cancel must not
        // report that it stopped something.
        if let (Err(_), Some(gate)) = (&seek, &gate) {
            gate.cancel();
        }
        #[cfg(test)]
        schedule.seek_prepared(seek.as_ref().map(|_| ()));
        worker::run_owner(
            &mut self.published,
            clock,
            ptp,
            schedule,
            captures,
            runtime,
            DecodeJob::decode,
            seek.ok(),
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_with_seek(
        mut self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        schedule: &impl Schedule,
        mut captures: worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
        admission: &ws::Admission<'_>,
        intent: SeekIntent,
    ) -> (worker::End, worker::Cost) {
        self.drive_change(
            clock,
            ptp,
            &mut captures,
            runtime,
            admission,
            Change::Seek(intent),
            schedule,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn run_with_url(
        mut self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        #[cfg(test)] schedule: &impl Schedule,
        mut captures: worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
        admission: &ws::Admission<'_>,
        intent: UrlIntent<'_>,
    ) -> (worker::End, worker::Cost) {
        self.drive_change(
            clock,
            ptp,
            &mut captures,
            runtime,
            admission,
            Change::Url(intent),
            #[cfg(test)]
            schedule,
        )
    }
    pub(super) fn receipt(
        &mut self,
        admission: &ws::Admission<'_>,
    ) -> Result<transaction::PrivateReceipt, Problem> {
        let release = self.release.take().ok_or(Problem::Unavailable)?;
        let state = self.cleanup.state;
        admission.authorized_at(state, |user, now| {
            let sessions = try_sessions(state)?;
            let binding = socket_binding(state, admission)?;
            if binding != self.binding {
                return Err(Problem::Unauthenticated);
            }
            release.receipt(
                &self.route.registered,
                &sessions,
                user,
                binding,
                now.monotonic,
            )
        })
    }

    /// A receipt release is optional; the result of releasing it does not
    /// alter the committed resource lifetime. Run or drop only on the trusted
    /// owner thread, never inside an authority or session lock.
    #[cfg(all(target_os = "linux", not(test)))]
    pub(super) fn run(
        mut self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        mut captures: worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
    ) -> (worker::End, worker::Cost) {
        worker::run_with_decoder(
            &mut self.published,
            clock,
            ptp,
            &self.schedule,
            &mut captures,
            runtime,
            DecodeJob::decode,
        )
    }

    #[cfg(test)]
    pub(super) fn run(
        self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        schedule: &impl Schedule,
        captures: worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
    ) -> (worker::End, worker::Cost) {
        self.run_with_decoder(clock, ptp, schedule, captures, runtime, DecodeJob::decode)
    }

    // Keep the publication in self so its stream and intent lease drop before
    // Cleanup, including on unwind. Only the private test exercises a held loan.
    #[cfg(test)]
    pub(super) fn run_with_decoder(
        mut self,
        clock: &mut BroadcastClock,
        ptp: &ptp::Admission,
        schedule: &impl Schedule,
        mut captures: worker::ClockInbox,
        runtime: &tokio::runtime::Runtime,
        decode: impl Fn(DecodeJob<'a>) -> Decoded<'a> + Send,
    ) -> (worker::End, worker::Cost) {
        worker::run_with_decoder(
            &mut self.published,
            clock,
            ptp,
            schedule,
            &mut captures,
            runtime,
            decode,
        )
    }
}

struct Cleanup<'a> {
    state: &'a State,
    retire: Retire<'a>,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        self.retire.0.revoke();
        let _ = self.state.retire_output(self.retire.0);
        // Off all service guards, after the worker and decoder loan join.
        if let Some(sessions) = &self.state.sessions {
            if let Ok(mut sessions) = sessions.lock() {
                transaction::reconcile(&mut sessions, Instant::now());
            }
        }
    }
}
