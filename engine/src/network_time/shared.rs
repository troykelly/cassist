// SPDX-License-Identifier: Apache-2.0
//! Hands the latest state from the follower to everybody who asks, without a lock.
//!
//! There are two places. A new state goes into the one that is not in use, and then a number
//! says that it counts. A reader takes it again only if a whole new state came in between.
//! So it never waits for a follower that was stopped in the middle.

use super::{Mapping, Source, State};
use crate::broadcast_clock::{Domain, Profile};
use std::sync::{
    atomic::{fence, AtomicU64, Ordering},
    Mutex, PoisonError,
};

const WORDS: usize = 8;
type Words = [u64; WORDS];

pub(super) struct Shared {
    /// The one that counts lies at its number modulo 2.
    latest: AtomicU64,
    places: [[AtomicU64; WORDS]; 2],
    /// Only for those who write.
    writing: Mutex<()>,
}

impl Shared {
    pub(super) fn new() -> Self {
        let shared = Self {
            latest: AtomicU64::new(0),
            places: Default::default(),
            writing: Mutex::new(()),
        };
        shared.publish(State::Searching, None);
        shared
    }

    pub(super) fn publish(&self, state: State, mapping: Option<Mapping>) {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let next = self.latest.load(Ordering::Relaxed) + 1;
        // Nobody may see a new word here and still the number before the last one.
        fence(Ordering::Release);
        let place = &self.places[(next % 2) as usize];
        for (to, word) in place.iter().zip(write(state, mapping)) {
            to.store(word, Ordering::Relaxed);
        }
        self.latest.store(next, Ordering::Release);
    }

    pub(super) fn read(&self) -> (State, Option<Mapping>) {
        loop {
            let number = self.latest.load(Ordering::Acquire);
            let place = &self.places[(number % 2) as usize];
            let words = std::array::from_fn(|word| place[word].load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            if self.latest.load(Ordering::Relaxed) == number {
                return read(words);
            }
        }
    }
}

const PROFILES: [Profile; 4] = [
    Profile::Aes67Ptp,
    Profile::RavennaPtp,
    Profile::SmpteSt2059,
    Profile::Gptp8021As,
];

fn write(state: State, mapping: Option<Mapping>) -> Words {
    let (kind, source) = match state {
        State::Searching => (0, None),
        State::Lost => (1, None),
        State::Settling(source) => (2, Some(source)),
        State::Locked(source) => (3, Some(source)),
        State::Holding(source) => (4, Some(source)),
    };
    let mut words = [0; WORDS];
    words[0] = kind;
    if let Some(source) = source {
        let domain = source.domain;
        let profile = PROFILES.iter().position(|known| *known == domain.profile);
        let bytes = [
            kind as u8,
            profile.unwrap_or(0) as u8,
            domain.number,
            u8::from(source.is_tai)
                | u8::from(source.time_traceable) << 1
                | u8::from(source.frequency_traceable) << 2,
            u8::from(source.utc_offset.is_some()),
            source.accuracy,
        ];
        let [a, b, c, d, e, f] = bytes;
        let [g, h] = source.utc_offset.unwrap_or(0).to_le_bytes();
        words[0] = u64::from_le_bytes([a, b, c, d, e, f, g, h]);
        words[1] = u64::from_le_bytes(domain.grandmaster);
        words[2] = domain.time_base;
    }
    if let Some(mapping) = mapping {
        words[3] = mapping.at;
        words[4] = mapping.offset as u64;
        words[5] = mapping.error;
        words[6] = mapping.rate as u64;
        // One more, because 0 says that there is none.
        words[7] = mapping.rate_error.saturating_add(1);
    }
    words
}

fn read(words: Words) -> (State, Option<Mapping>) {
    let [kind, profile, number, flags, has_offset, accuracy, g, h] = words[0].to_le_bytes();
    let source = Source {
        domain: Domain {
            profile: PROFILES[usize::from(profile) % PROFILES.len()],
            number,
            grandmaster: words[1].to_le_bytes(),
            time_base: words[2],
        },
        utc_offset: (has_offset != 0).then_some(i16::from_le_bytes([g, h])),
        is_tai: flags & 1 != 0,
        time_traceable: flags & 2 != 0,
        frequency_traceable: flags & 4 != 0,
        accuracy,
    };
    let state = match kind {
        0 => State::Searching,
        1 => State::Lost,
        2 => State::Settling(source),
        3 => State::Locked(source),
        _ => State::Holding(source),
    };
    let mapping = words[7].checked_sub(1).map(|rate_error| Mapping {
        at: words[3],
        offset: words[4] as i64,
        error: words[5],
        rate: words[6] as i64,
        rate_error,
    });
    (state, mapping)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(number: u64) -> (State, Option<Mapping>) {
        let source = Source {
            domain: Domain {
                profile: PROFILES[(number % 4) as usize],
                number: number as u8,
                grandmaster: number.to_be_bytes(),
                time_base: number,
            },
            utc_offset: number
                .is_multiple_of(3)
                .then_some((number as i16).wrapping_neg()),
            is_tai: number.is_multiple_of(2),
            time_traceable: number.is_multiple_of(5),
            frequency_traceable: number.is_multiple_of(11),
            accuracy: number as u8,
        };
        let mapping = Mapping {
            at: number,
            offset: -(number as i64),
            error: number,
            rate: -(number as i64),
            rate_error: number,
        };
        match number % 7 {
            0 => (State::Settling(source), None),
            1 => (State::Holding(source), Some(mapping)),
            _ => (State::Locked(source), Some(mapping)),
        }
    }

    #[test]
    fn everything_is_handed_over_and_never_half_of_two_states() {
        let shared = Shared::new();
        assert_eq!(shared.read(), (State::Searching, None));
        shared.publish(State::Lost, None);
        assert_eq!(shared.read(), (State::Lost, None));
        shared.publish(example(1).0, example(1).1);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for number in 2..200_000 {
                    let (state, mapping) = example(number);
                    shared.publish(state, mapping);
                }
            });
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut last = 0;
                    while last < 199_999 {
                        let (state, mapping) = shared.read();
                        let (State::Settling(source)
                        | State::Locked(source)
                        | State::Holding(source)) = state
                        else {
                            panic!("{state:?}");
                        };
                        let number = source.domain.time_base;
                        assert_eq!((state, mapping), example(number));
                        assert!(number >= last);
                        last = number;
                    }
                });
            }
        });
    }
}
