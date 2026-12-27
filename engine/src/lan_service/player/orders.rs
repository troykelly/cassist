//! What one player controller still has open, across its connections: calls that
//! wait for storage, commands that the player has not answered, and the last
//! `stop`. A new connection must see all of it, or a command could run twice or
//! a `play` could overtake a `stop`.
//!
//! Lock order: the authority, then an order book. The table of controllers and
//! an order book are never locked together, and nothing else is locked, awaited
//! or called while one of them is.

use crate::lan::ControllerId;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use tokio::sync::Notify;

#[cfg(test)]
mod tests;

/// The order book of each controller, for as long as a connection or a call
/// that has not ended keeps it. A revocation does not end a command that the
/// player already has, so it does not end the book either.
#[derive(Default)]
pub(in crate::lan_service) struct Controllers(Mutex<Vec<(ControllerId, Weak<Orders>)>>);

impl Controllers {
    pub(in crate::lan_service) fn get(&self, controller: ControllerId) -> Arc<Orders> {
        let mut table = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        table.retain(|(_, orders)| orders.strong_count() > 0);
        let known = table.iter().find(|(id, _)| *id == controller);
        if let Some(orders) = known.and_then(|(_, orders)| orders.upgrade()) {
            return orders;
        }
        let orders = Arc::new(Orders::default());
        table.push((controller, Arc::downgrade(&orders)));
        orders
    }

    /// How many controllers have something open.
    #[cfg(test)]
    pub(in crate::lan_service) fn live(&self) -> usize {
        let table = self.0.lock().unwrap();
        let live = table.iter().filter(|(_, orders)| orders.strong_count() > 0);
        live.count()
    }
}

/// Why a call may not begin.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(in crate::lan_service) enum Denied {
    /// A newer `stop` has dropped this command.
    Stopped,
    /// An earlier call has not ended.
    Busy,
}

/// Of each, a controller has at most one.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(in crate::lan_service) enum Slot {
    /// A browse that waits for storage, also after its request has ended.
    Browse,
    /// A `play` that waits for storage, also after its request has ended.
    Play,
    /// A command other than `stop` that the player has not answered.
    Command,
    /// A `stop` that the player has not answered.
    Stop,
}

#[derive(Default)]
struct Book {
    /// Numbers rise in the order in which the engine admits requests.
    last: u64,
    /// The number of the last `stop`. No earlier `play` may be handed over.
    stopped: u64,
    open: [bool; 4],
}

#[derive(Default)]
pub(in crate::lan_service) struct Orders {
    book: Mutex<Book>,
    answered: Notify,
}

impl Orders {
    fn lock(&self) -> MutexGuard<'_, Book> {
        // Every change is a single store, so a panic leaves nothing half done.
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of a new request.
    pub(in crate::lan_service) fn number(&self) -> u64 {
        let mut book = self.lock();
        book.last += 1;
        book.last
    }

    /// The number of a new `stop`. From now on no earlier `play` is handed over.
    pub(in crate::lan_service) fn stop(&self) -> u64 {
        let mut book = self.lock();
        book.last += 1;
        book.stopped = book.last;
        book.last
    }

    pub(in crate::lan_service) fn is_open(&self, slot: Slot) -> bool {
        self.lock().open[slot as usize]
    }

    /// Takes the only place in `slot`. For a command, call this in the step that
    /// hands it over.
    pub(in crate::lan_service) fn open(
        self: &Arc<Self>,
        slot: Slot,
        number: u64,
    ) -> Result<Held, Denied> {
        let mut book = self.lock();
        let taken = |slot: Slot| book.open[slot as usize];
        if slot == Slot::Command {
            if number < book.stopped {
                return Err(Denied::Stopped);
            }
            if taken(Slot::Stop) {
                return Err(Denied::Busy);
            }
        }
        if taken(slot) {
            return Err(Denied::Busy);
        }
        book.open[slot as usize] = true;
        drop(book);
        Ok(Held {
            orders: Arc::clone(self),
            slot,
        })
    }

    fn close(&self, slot: Slot) {
        let mut book = self.lock();
        book.open[slot as usize] = false;
        drop(book);
        if slot == Slot::Stop {
            // Kept for the connection if it does not wait at this moment.
            self.answered.notify_one();
        }
    }

    /// The player may have answered a `stop`. Only one connection waits.
    pub(in crate::lan_service) async fn stop_answered(&self) {
        self.answered.notified().await;
    }
}

/// Belongs to one call to storage or to the player. Whoever makes the call keeps
/// this until the call has really ended, no matter whether anyone still waits
/// for the result. It keeps no service, connection or authority alive.
#[must_use]
pub(in crate::lan_service) struct Held {
    orders: Arc<Orders>,
    slot: Slot,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.orders.close(self.slot);
    }
}
