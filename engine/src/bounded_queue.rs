// SPDX-License-Identifier: Apache-2.0
//! Passes things from one thread to another through a fixed number of places, without waiting
//! or allocating. So the renderer can be on either side.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex, PoisonError,
};

struct Shared<T> {
    /// Each belongs to one side at a time, as the counts say, so nobody ever waits for its
    /// lock. It is there only because this crate has no unsafe code.
    places: Box<[Mutex<T>]>,
    /// How many were ever filled, and emptied.
    filled: AtomicUsize,
    emptied: AtomicUsize,
}

/// The side that fills. There is only one.
pub(crate) struct Filler<T>(Arc<Shared<T>>);
/// The side that empties. There is only one.
pub(crate) struct Emptier<T>(Arc<Shared<T>>);

/// `count` places, which stay as they are made here and are filled again and again.
pub(crate) fn queue<T>(count: usize, make: impl FnMut() -> T) -> (Filler<T>, Emptier<T>) {
    let places = std::iter::repeat_with(make).map(Mutex::new).take(count);
    let shared = Arc::new(Shared {
        places: places.collect(),
        filled: AtomicUsize::new(0),
        emptied: AtomicUsize::new(0),
    });
    (Filler(Arc::clone(&shared)), Emptier(shared))
}

impl<T> Shared<T> {
    fn with<R>(&self, number: usize, use_it: impl FnOnce(&mut T) -> R) -> R {
        let place = &self.places[number % self.places.len()];
        use_it(&mut place.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<T> Filler<T> {
    fn free(&self) -> usize {
        let filled = self.0.filled.load(Ordering::Relaxed);
        self.0.places.len() - (filled - self.0.emptied.load(Ordering::Acquire))
    }

    /// `fill` says whether it put something in; a place still has what it had the last time.
    /// `false` if it did not, or if no place is free.
    pub(crate) fn fill(&mut self, fill: impl FnOnce(&mut T) -> bool) -> bool {
        if self.free() == 0 {
            return false;
        }
        let number = self.0.filled.load(Ordering::Relaxed);
        let is_filled = self.0.with(number, fill);
        if is_filled {
            self.0.filled.store(number + 1, Ordering::Release);
        }
        is_filled
    }
}

impl<T> Emptier<T> {
    /// Looks at the oldest one, which stays until [`drop_front`](Self::drop_front).
    pub(crate) fn front<R>(&mut self, look: impl FnOnce(&mut T) -> R) -> Option<R> {
        let number = self.0.emptied.load(Ordering::Relaxed);
        if number == self.0.filled.load(Ordering::Acquire) {
            return None;
        }
        Some(self.0.with(number, look))
    }

    /// Gives its place back. Only after [`front`](Self::front) gave something.
    pub(crate) fn drop_front(&mut self) {
        let number = self.0.emptied.load(Ordering::Relaxed);
        debug_assert_ne!(number, self.0.filled.load(Ordering::Acquire));
        self.0.emptied.store(number + 1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(filler: &mut Filler<u32>, number: u32) -> bool {
        filler.fill(|place| {
            *place = number;
            true
        })
    }

    #[test]
    fn keeps_the_order_between_threads() {
        let (mut filler, mut emptier) = queue(7, || 0);
        let other = std::thread::spawn(move || {
            for number in 1..=20_000 {
                while !put(&mut filler, number) {
                    std::thread::yield_now();
                }
            }
        });
        for expected in 1..=20_000 {
            let got = loop {
                match emptier.front(|place| *place) {
                    Some(got) => break got,
                    None => std::thread::yield_now(),
                }
            };
            emptier.drop_front();
            assert_eq!(got, expected);
        }
        other.join().unwrap();
        assert!(emptier.front(|_| ()).is_none());
    }

    #[test]
    fn refuses_what_has_no_place() {
        let (mut filler, mut emptier) = queue(2, || 0);
        assert!(put(&mut filler, 1) && !filler.fill(|_| false) && put(&mut filler, 2));
        assert!(!filler.fill(|_| unreachable!()));
        assert_eq!(emptier.front(|place| *place), Some(1));
        assert!(!put(&mut filler, 3));
        emptier.drop_front();
        assert_eq!(emptier.front(|place| *place), Some(2));
        assert!(put(&mut filler, 3));
    }
}
