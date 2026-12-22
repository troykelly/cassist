//! The requests in progress on one player connection, and what they may keep in
//! memory. Nothing here reads, writes, locks the authority or starts a task: the
//! socket loop polls it, so dropping the connection drops all of it.

use super::orders::{Held, Orders, Slot};
use serde::Deserialize;
use std::{
    future::{poll_fn, Future},
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::Instant;

#[cfg(test)]
mod tests;

/// What must be left of the deadline when the player gets a command.
pub(in crate::lan_service) const HANDOVER_TIME: Duration = Duration::from_millis(500);
/// If the player has not answered this long before the deadline, the outcome is
/// unknown.
const ANSWER_TIME: Duration = Duration::from_millis(250);

const KIB: usize = 1024;
/// All payloads of one connection.
const BUDGET: usize = 512 * KIB;
/// The message being read, in the codec and as text, and the codec's buffer for
/// the message being written.
const TRANSPORT: usize = (8 + 8 + 69) * KIB;
/// The body of a command and its reply.
const COMMAND: usize = 5 * KIB;
/// A `stop` reserves nothing, because room for two is always kept.
const STOPS: usize = 2 * COMMAND;
/// The list of a folder that a browse makes. It belongs to the call.
const LIST: usize = 320 * KIB;
/// The body of a browse, and one page. The page becomes the message in place.
const PAGE: usize = (4 + 69) * KIB;
/// Any other request. The largest reply is a snapshot of the player.
const OTHER: usize = 9 * KIB;
// One request in each place always fits, and a `play` that storage still has.
const _: () = assert!(TRANSPORT + STOPS + LIST + PAGE + 2 * COMMAND + OTHER <= BUDGET);

/// Spare capacity that a body needs to become a message without a copy.
pub(in crate::lan_service) const ENVELOPE: usize = 64;

pub(in crate::lan_service) type Work<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// The JSON body of a result, with `ENVELOPE` bytes of spare capacity, or the
/// code of an error.
pub(in crate::lan_service) type Reading = Work<'static, Result<String, &'static str>>;
pub(in crate::lan_service) type Preparing = Work<'static, Result<Box<dyn Command>, Refusal>>;
pub(in crate::lan_service) type Answer = Work<'static, Outcome>;

/// The player, as the socket needs it. No method may wait, nor call the service.
///
/// Whoever does the work keeps the `Call` until the work has really ended, also
/// if the returned future is dropped before. Then drop the `Call` first, and only
/// then give the result, so that the client's next command is not refused. Work that can hang needs a thread or a runtime of the
/// player, never the runtime of the local service.
pub(in crate::lan_service) trait Player: Send + Sync {
    fn watch(&self) -> Reading;
    fn browse(&self, body: Box<str>, call: Call) -> Reading;
    /// Reads from storage what a `play` needs.
    fn prepare(&self, body: Box<str>, call: Call) -> Preparing;
    /// Any command but `play`, which needs nothing from storage.
    fn command(&self, kind: Kind, body: Box<str>) -> Box<dyn Command>;
}

/// A command that is ready for the player.
pub(in crate::lan_service) trait Command: Send {
    /// Puts it into the player's queue at once, or refuses at once. The authority
    /// is locked, so this must not wait or drop anything that is slow to release.
    fn hand_over(self: Box<Self>, call: Call) -> Result<Answer, NotTaken>;
}

/// The command never runs. Drop this only after every lock is released.
pub(in crate::lan_service) struct NotTaken {
    pub(in crate::lan_service) code: &'static str,
    pub(in crate::lan_service) _command: Box<dyn Command>,
    pub(in crate::lan_service) _call: Call,
}

pub(in crate::lan_service) enum Refusal {
    /// A reason of the contract. The command had no effect.
    Rejected(&'static str),
    /// The code of a base error.
    Error(&'static str),
}

pub(in crate::lan_service) enum Outcome {
    Accepted,
    Rejected(&'static str),
    Unknown,
}

/// One call to storage or to the player. See `Player`.
#[must_use]
pub(in crate::lan_service) struct Call {
    _held: Held,
    /// What the call may keep, also when nobody waits for it any more.
    _memory: Option<Reservation>,
}

impl From<Held> for Call {
    fn from(held: Held) -> Self {
        Self {
            _held: held,
            _memory: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(Debug))]
#[serde(rename_all = "lowercase")]
pub(in crate::lan_service) enum Kind {
    Play,
    Pause,
    Resume,
    Next,
    Previous,
    Stop,
    Seek,
}

/// A negotiated `localplayer` request.
pub(in crate::lan_service) enum Operation {
    Watch,
    Browse(Box<str>),
    Command(Kind, Box<str>),
}

impl Operation {
    /// Tells only the class of the request. The closed bodies come with the
    /// operations.
    pub(in crate::lan_service) fn parse(op: &str, body: &str) -> Option<Self> {
        #[derive(Deserialize)]
        struct Class {
            kind: Kind,
        }
        match op {
            "localplayer.watch" => Some(Self::Watch),
            "localplayer.browse" => Some(Self::Browse(body.into())),
            "localplayer.command" => serde_json::from_str::<Class>(body)
                .ok()
                .map(|class| Self::Command(class.kind, body.into())),
            _ => None,
        }
    }
}

/// Counts what requests and abandoned calls of one connection may keep.
#[derive(Clone, Default)]
struct Budget(Arc<AtomicUsize>);

impl Budget {
    /// Only the socket loop reserves. Calls on other threads can only give back,
    /// so the sum cannot rise between the check and the addition.
    fn reserve(&self, bytes: usize) -> Option<Reservation> {
        const FREE: usize = BUDGET - TRANSPORT - STOPS;
        if self.0.load(Ordering::Relaxed) + bytes > FREE {
            return None;
        }
        self.0.fetch_add(bytes, Ordering::Relaxed);
        Some(Reservation {
            budget: self.clone(),
            bytes,
        })
    }
}

#[must_use]
pub(in crate::lan_service) struct Reservation {
    budget: Budget,
    bytes: usize,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Where a request is while it is in progress. Nothing else may take the place
/// for a `stop`.
#[derive(Clone, Copy)]
pub(in crate::lan_service) enum Place {
    Browse,
    Command,
    Stop,
    Other,
}

pub(in crate::lan_service) enum Stage<'a> {
    /// An operation of the base protocol. `None` ends the connection.
    Base(Work<'a, Option<String>>),
    Reading(Reading),
    /// A `play` that waits for storage.
    Preparing(Preparing),
    /// A `stop` that waits until the player has answered an earlier one.
    Waiting(Box<dyn Command>),
    /// The player has it. Nothing can undo that.
    Handed(Answer),
}

pub(in crate::lan_service) struct Job<'a> {
    pub(in crate::lan_service) id: u32,
    pub(in crate::lan_service) deadline: Instant,
    /// The order among all requests of the controller. Zero if it has none.
    pub(in crate::lan_service) number: u64,
    pub(in crate::lan_service) stage: Stage<'a>,
    /// Kept as long as the request is in progress.
    pub(in crate::lan_service) _memory: Option<Reservation>,
}

impl Job<'_> {
    /// When the request ends without a result. A command is admitted only with
    /// `HANDOVER_TIME` left, so this is not before its start.
    fn due(&self) -> Instant {
        match self.stage {
            Stage::Base(_) | Stage::Reading(_) => self.deadline,
            Stage::Preparing(_) | Stage::Waiting(_) => self.deadline - HANDOVER_TIME,
            Stage::Handed(_) => self.deadline - ANSWER_TIME,
        }
    }

    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Done> {
        match &mut self.stage {
            Stage::Base(work) => work.as_mut().poll(cx).map(Done::Base),
            Stage::Reading(work) => work.as_mut().poll(cx).map(Done::Read),
            Stage::Preparing(work) => work.as_mut().poll(cx).map(Done::Prepared),
            Stage::Handed(work) => work.as_mut().poll(cx).map(Done::Answered),
            Stage::Waiting(_) => Poll::Pending,
        }
    }
}

/// How a stage ended.
pub(in crate::lan_service) enum Done {
    Base(Option<String>),
    Read(Result<String, &'static str>),
    Prepared(Result<Box<dyn Command>, Refusal>),
    Answered(Outcome),
}

pub(in crate::lan_service) struct Flight<'a> {
    orders: Arc<Orders>,
    budget: Budget,
    jobs: [Option<Job<'a>>; 4],
}

impl<'a> Flight<'a> {
    pub(in crate::lan_service) fn new(orders: Arc<Orders>) -> Self {
        Self {
            orders,
            budget: Budget::default(),
            jobs: [None, None, None, None],
        }
    }

    pub(in crate::lan_service) fn orders(&self) -> &Arc<Orders> {
        &self.orders
    }

    pub(in crate::lan_service) fn is_free(&self, place: Place) -> bool {
        self.jobs[place as usize].is_none()
    }

    /// A second `stop` may take the place for other requests.
    pub(in crate::lan_service) fn place_for_stop(&self) -> Option<Place> {
        [Place::Stop, Place::Other]
            .into_iter()
            .find(|&place| self.is_free(place))
    }

    /// Room for a request that makes no call of its own.
    pub(in crate::lan_service) fn reserve(&self, place: Place) -> Option<Reservation> {
        self.budget.reserve(match place {
            Place::Browse => PAGE,
            Place::Command | Place::Stop => COMMAND,
            Place::Other => OTHER,
        })
    }

    /// Room for a call to storage. `None` also if storage still has an earlier
    /// one, even of an earlier connection.
    pub(in crate::lan_service) fn call(&self, slot: Slot, number: u64) -> Option<Call> {
        let memory = self.budget.reserve(match slot {
            Slot::Browse => LIST,
            Slot::Play | Slot::Command | Slot::Stop => COMMAND,
        })?;
        Some(Call {
            _held: self.orders.open(slot, number).ok()?,
            _memory: Some(memory),
        })
    }

    /// Whether a command other than `stop` has to be refused, because an earlier
    /// command waits or has no answer from the player.
    pub(in crate::lan_service) fn command_waits(&self) -> bool {
        !self.is_free(Place::Command)
            || self.stop_waits()
            || self.orders.is_open(Slot::Command)
            || self.orders.is_open(Slot::Stop)
    }

    /// The caller has found the place free.
    pub(in crate::lan_service) fn put(&mut self, place: Place, job: Job<'a>) {
        let old = self.jobs[place as usize].replace(job);
        debug_assert!(old.is_none());
    }

    /// Ends a `play` that the player does not have yet, and gives its ID.
    pub(in crate::lan_service) fn drop_play(&mut self) -> Option<u32> {
        self.jobs[Place::Command as usize]
            .take_if(|job| matches!(job.stage, Stage::Preparing(_)))
            .map(|job| job.id)
    }

    /// Whether the request was in progress and has ended without effect.
    pub(in crate::lan_service) fn cancel(&mut self, id: u32) -> bool {
        self.jobs.iter_mut().any(|slot| {
            slot.take_if(|job| job.id == id && !matches!(job.stage, Stage::Handed(_)))
                .is_some()
        })
    }

    pub(in crate::lan_service) fn stop_waits(&self) -> bool {
        self.jobs
            .iter()
            .flatten()
            .any(|job| matches!(job.stage, Stage::Waiting(_)))
    }

    /// Takes out the earliest `stop` that waits.
    pub(in crate::lan_service) fn take_stop(&mut self) -> Option<(Place, Job<'a>)> {
        let number = |flight: &Self, place: Place| {
            flight.jobs[place as usize]
                .as_ref()
                .filter(|job| matches!(job.stage, Stage::Waiting(_)))
                .map(|job| job.number)
        };
        let (_, place) = [Place::Stop, Place::Other]
            .into_iter()
            .filter_map(|place| Some((number(self, place)?, place)))
            .min_by_key(|&(number, _)| number)?;
        Some((place, self.jobs[place as usize].take()?))
    }

    /// When the next request ends without a result.
    pub(in crate::lan_service) fn due(&self) -> Option<Instant> {
        self.jobs.iter().flatten().map(Job::due).min()
    }

    /// Takes out one request whose time is over. A command that the player has
    /// answered in the meantime still gets that answer.
    pub(in crate::lan_service) async fn expire(&mut self, now: Instant) -> Option<(u32, Done)> {
        let late = |job: &Job<'_>| job.due() <= now;
        let slot = self
            .jobs
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(late))?;
        let mut job = slot.take()?;
        if !matches!(job.stage, Stage::Handed(_)) {
            return Some((job.id, Done::Read(Err("deadline_exceeded"))));
        }
        let done = poll_fn(|cx| {
            Poll::Ready(match job.poll(cx) {
                Poll::Ready(done) => done,
                Poll::Pending => Done::Answered(Outcome::Unknown),
            })
        })
        .await;
        Some((job.id, done))
    }

    /// Waits until a stage of some request ends, and takes that request out.
    pub(in crate::lan_service) async fn done(&mut self) -> (Job<'a>, Done) {
        poll_fn(|cx| {
            for slot in &mut self.jobs {
                let Some(job) = slot else { continue };
                if let Poll::Ready(done) = job.poll(cx) {
                    let job = slot.take().expect("polled request");
                    return Poll::Ready((job, done));
                }
            }
            Poll::Pending
        })
        .await
    }
}
