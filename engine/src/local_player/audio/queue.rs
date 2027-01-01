// SPDX-License-Identifier: Apache-2.0
//! Which track of a folder comes next. Holds names only, never open files.

use super::{Error, Folder, Modes, QueueStatus, Repeat};

pub(super) struct Queue {
    folder: Folder,
    /// Always off for a book or an episode: only music is repeated or shuffled.
    modes: Modes,
    /// Which name is at each place of the play order. Everything that is public here
    /// counts places, and `tried` and `failed` count names.
    order: Vec<usize>,
    /// Attempts since a track produced audio, or since somebody chose one. When the folder
    /// repeats, only this ends a search.
    fruitless: usize,
    /// The candidate begins another round of the folder, or of the one track.
    pub(super) again: bool,
    /// For each track, its latest attempt, counted over the whole queue.
    tried: Vec<u64>,
    attempts: u64,
    /// Tracks that could not be played when last tried, with that attempt. A
    /// track can be refused before the one ahead of it is known to be bad, so
    /// attempts, not reports, say which failure is the latest.
    failed: Vec<Option<(u64, Error)>>,
    /// A decoder stalled, and there has been no audio since.
    pub(super) stalled: bool,
    /// The track being played, or being opened if nothing plays.
    pub(super) current: usize,
    /// The track to try after `current`, until it is taken to be opened.
    pub(super) candidate: Option<usize>,
    /// Going back: a bad track is passed towards the start, not the end.
    backwards: bool,
    /// The current track has produced audio.
    pub(super) reached: bool,
}

impl Queue {
    /// Begins with the track that the folder names. With shuffle, that is any one if it is
    /// only the first.
    pub(super) fn new(folder: Folder, modes: Modes) -> Self {
        Self::new_with_draw(folder, modes, shuffle_draw)
    }

    fn new_with_draw(
        folder: Folder,
        modes: Modes,
        draw: impl FnMut(usize) -> Option<usize>,
    ) -> Self {
        let (first, start_ms) = folder.start;
        let modes = if folder.in_use.is_some() {
            Modes::default()
        } else {
            modes
        };
        let mut order: Vec<_> = (0..folder.names.len()).collect();
        let current = if modes.shuffle {
            if (first, start_ms) == (0, 0) {
                shuffle_with(&mut order, draw);
            } else {
                order.swap(0, first);
                shuffle_with(&mut order[1..], draw);
            }
            0
        } else {
            first
        };
        Self {
            modes,
            order,
            fruitless: 0,
            again: false,
            tried: vec![0; folder.names.len()],
            attempts: 0,
            failed: vec![None; folder.names.len()],
            stalled: false,
            folder,
            current,
            candidate: Some(current),
            backwards: false,
            reached: false,
        }
    }

    /// The current track stays. With shuffle, all others follow it in any order, each once.
    /// Without, the folder goes on from it in its own order. Afterwards nothing may be left
    /// that was opened by its old place.
    pub(super) fn set_modes(&mut self, modes: Modes) {
        let is_copy = self.folder.in_use.is_some();
        let modes = if is_copy { Modes::default() } else { modes };
        if modes.shuffle != self.modes.shuffle {
            let name = self.order[self.current];
            for (place, entry) in self.order.iter_mut().enumerate() {
                *entry = place;
            }
            self.current = name;
            if modes.shuffle {
                self.order.swap(0, name);
                shuffle(&mut self.order[1..]);
                self.current = 0;
            }
            self.candidate = self.candidate.map(|_| self.current);
            // Others follow now, so a search begins again.
            self.fruitless = 0;
        }
        self.modes = modes;
    }

    pub(super) fn len(&self) -> usize {
        self.folder.names.len()
    }

    pub(super) fn label(&self, index: usize) -> String {
        let name = &self.folder.names[self.order[index]];
        if self.folder.path.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", self.folder.path)
        }
    }

    pub(super) fn status(&self) -> QueueStatus {
        QueueStatus {
            position: self.current + 1,
            length: self.len(),
            truncated: self.folder.truncated,
            fixed: self.folder.in_use.is_some(),
        }
    }

    /// Takes the track to open now, which starts a new attempt at it.
    pub(super) fn take(&mut self) -> Option<usize> {
        let index = self.candidate.take()?;
        self.attempts += 1;
        self.fruitless += 1;
        self.again = false;
        self.tried[self.order[index]] = self.attempts;
        Some(index)
    }

    /// Chooses what to try after `index`. If going back finds nothing playable
    /// before the start, it turns round, so a search always ends.
    pub(super) fn step(&mut self, index: usize) {
        self.again = false;
        if self.backwards && index > 0 {
            self.candidate = Some(index - 1);
            return;
        }
        if std::mem::take(&mut self.backwards) {
            self.fruitless = 0;
        }
        self.candidate = self
            .after(index)
            .filter(|_| self.modes.repeat == Repeat::Off || self.fruitless < self.len());
        self.again = self.candidate.is_some_and(|next| next <= index);
    }

    /// The place after `index`. The last one is followed by the first if the folder repeats.
    pub(super) fn after(&self, index: usize) -> Option<usize> {
        let next = index + 1;
        if next < self.len() {
            Some(next)
        } else {
            (self.modes.repeat != Repeat::Off).then_some(0)
        }
    }

    /// Makes `index` the current track, which has yet to prove playable.
    pub(super) fn arrive(&mut self, index: usize) {
        self.current = index;
        self.reached = false;
        self.step(index);
    }

    /// Chooses `index` on request, instead of whatever would have followed.
    pub(super) fn request(&mut self, index: usize, backwards: bool) {
        self.backwards = backwards;
        self.fruitless = 0;
        self.again = false;
        self.candidate = Some(index);
    }

    /// The current track plays, so its successor follows it, or it once more.
    pub(super) fn go_on(&mut self) {
        self.backwards = false;
        if self.reached {
            self.fruitless = 0;
        }
        self.step(self.current);
        if self.reached && self.modes.repeat == Repeat::One {
            self.candidate = Some(self.current);
            self.again = true;
        }
    }

    /// The current track is damaged. Whether it repeats or not, another one follows. If that
    /// is what is `open` already, or waits to be, the search has gone on.
    pub(super) fn give_up(&mut self, open: Option<usize>) -> bool {
        let next = open.or(self.candidate);
        let again = self.modes.repeat == Repeat::One && next == Some(self.current);
        if again {
            self.step(self.current);
        }
        again
    }

    pub(super) fn set_failed(&mut self, index: usize, error: Option<Error>) {
        let name = self.order[index];
        self.failed[name] = error.map(|error| (self.tried[name], error));
    }

    pub(super) fn skipped(&self) -> usize {
        self.failed.iter().flatten().count()
    }

    /// Of the tracks that count as skipped, the one tried last.
    pub(super) fn last_skipped(&self) -> Option<(usize, Error)> {
        let places = self.order.iter().enumerate();
        places
            .map(|(place, name)| (place, &self.failed[*name]))
            .filter_map(|(index, failed)| failed.map(|(attempt, error)| (attempt, index, error)))
            .max_by_key(|(attempt, ..)| *attempt)
            .map(|(_, index, error)| (index, error))
    }

    /// The same, if no track of the folder could be played.
    pub(super) fn all_failed(&self) -> Option<(usize, Error)> {
        self.last_skipped().filter(|_| self.skipped() == self.len())
    }
}

/// Every order is as likely as any other. Without random numbers, the order stays.
fn shuffle(order: &mut [usize]) {
    shuffle_with(order, shuffle_draw);
}

fn shuffle_with(order: &mut [usize], mut draw: impl FnMut(usize) -> Option<usize>) {
    for left in (2..=order.len()).rev() {
        let Some(chosen) = draw(left) else { return };
        order.swap(left - 1, chosen);
    }
}

fn shuffle_draw(left: usize) -> Option<usize> {
    let mut random = [0; 8];
    getrandom::fill(&mut random).ok()?;
    // The largest folder is far too small for the remainder to matter.
    Some((u64::from_le_bytes(random) % left as u64) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn folder(length: usize) -> Folder {
        Folder {
            path: "album".into(),
            names: (0..length).map(|index| format!("{index}.flac")).collect(),
            truncated: false,
            start: (0, 0),
            in_use: None,
        }
    }

    fn queue(length: usize) -> Queue {
        Queue::new(folder(length), Modes::default())
    }

    fn modes(repeat: Repeat, shuffle: bool) -> Modes {
        Modes { repeat, shuffle }
    }

    #[test]
    fn startup_shuffles_once_and_keeps_explicit_starts() {
        for (start, expected, draws) in [
            ((0, 0), [1, 2, 3, 4, 0], &[5, 4, 3, 2][..]),
            ((2, 0), [2, 0, 3, 4, 1], &[4, 3, 2][..]),
            ((0, 25), [0, 2, 3, 4, 1], &[4, 3, 2][..]),
        ] {
            let mut source = folder(5);
            source.start = start;
            let mut observed = Vec::new();
            let mut queue = Queue::new_with_draw(source, modes(Repeat::Off, true), |left| {
                observed.push(left);
                Some(0)
            });
            assert_eq!(observed, draws);
            assert_eq!(queue.order, expected);
            assert_eq!(queue.current, 0);
            assert_eq!(queue.take(), Some(0));
        }
    }

    #[test]
    fn startup_does_not_draw_for_unshuffled_fixed_or_single_track_queues() {
        let mut source = folder(5);
        source.start = (2, 25);
        let ordered = Queue::new_with_draw(source, Modes::default(), |_| unreachable!());
        assert_eq!(ordered.order, [0, 1, 2, 3, 4]);
        assert_eq!((ordered.current, ordered.candidate), (2, Some(2)));

        let mut source = folder(5);
        source.start = (2, 25);
        source.in_use = Some(std::fs::File::open("/dev/null").unwrap());
        let fixed = Queue::new_with_draw(source, modes(Repeat::All, true), |_| unreachable!());
        assert_eq!(fixed.order, ordered.order);
        assert_eq!((fixed.current, fixed.candidate), (2, Some(2)));
        assert!(!fixed.modes.shuffle && fixed.modes.repeat == Repeat::Off);

        let single = Queue::new_with_draw(folder(1), modes(Repeat::Off, true), |_| unreachable!());
        assert_eq!(single.order, [0]);
        assert_eq!((single.current, single.candidate), (0, Some(0)));
    }

    /// Each track that is taken plays. Lists the labels of the next `count`.
    fn play(queue: &mut Queue, count: usize) -> Vec<String> {
        let mut played = Vec::new();
        while played.len() < count {
            let Some(place) = queue.take() else { break };
            queue.arrive(place);
            queue.reached = true;
            queue.go_on();
            played.push(queue.label(place));
        }
        played
    }

    #[test]
    fn a_folder_repeats_until_nothing_in_it_can_be_played() {
        let mut queue = Queue::new(folder(3), modes(Repeat::All, false));
        let first = play(&mut queue, 3);
        assert_eq!(play(&mut queue, 3), first);
        let mut only = Queue::new(folder(1), modes(Repeat::All, false));
        assert_eq!(play(&mut only, 3), ["album/0.flac"; 3]);
        queue.request(1, false);
        assert_eq!(search(&mut queue), [1, 2, 0]);
        assert_eq!(queue.all_failed(), Some((0, Error::DecoderFailed)));
        queue.request(1, true);
        assert_eq!(search(&mut queue), [1, 0, 1, 2, 0]);
    }

    #[test]
    fn one_track_repeats_only_while_it_plays() {
        let mut queue = Queue::new(folder(3), modes(Repeat::One, false));
        assert_eq!(play(&mut queue, 3), ["album/0.flac"; 3]);
        // It cannot be opened any more.
        assert_eq!(queue.take(), Some(0));
        queue.arrive(0);
        assert_eq!(queue.candidate, Some(1));
        // The next one plays, and then turns out to be damaged.
        assert_eq!(play(&mut queue, 1), ["album/1.flac"]);
        assert!(queue.give_up(None));
        assert_eq!(queue.candidate, Some(2));
        // That one is missing. The first one waits for its round, and stays the next.
        assert_eq!(queue.take(), Some(2));
        queue.step(2);
        assert_eq!(queue.candidate, Some(0));
        assert!(!queue.give_up(None));
        assert_eq!(queue.candidate, Some(0));
        assert_eq!((queue.after(1), queue.after(2)), (Some(2), Some(0)));
    }

    #[test]
    fn shuffle_plays_each_track_once_and_keeps_the_current_one() {
        const LENGTH: usize = 50;
        let mut queue = Queue::new(folder(LENGTH), modes(Repeat::Off, true));
        let played = play(&mut queue, LENGTH + 1);
        assert_eq!(played.len(), LENGTH);
        assert_eq!(played.iter().collect::<BTreeSet<_>>().len(), LENGTH);
        // By chance once in 50! runs.
        assert_ne!(played, play(&mut self::queue(LENGTH), LENGTH));

        let mut queue = self::queue(LENGTH);
        let before = play(&mut queue, 10);
        queue.set_modes(modes(Repeat::Off, true));
        assert_eq!((queue.current, queue.label(0)), (0, before[9].clone()));
        queue.go_on();
        let rest = play(&mut queue, LENGTH);
        assert_eq!(rest.len(), LENGTH - 1);
        assert!(!rest.contains(&before[9]));
        // Back to the order of the folder, from the track that plays.
        let last = queue.label(queue.current);
        queue.set_modes(Modes::default());
        assert_eq!(queue.label(queue.current), last);
        assert_eq!(queue.label(0), "album/0.flac");
    }

    #[test]
    fn live_shuffle_reuses_the_order_and_preserves_attempts_by_name() {
        let mut queue = self::queue(5);
        let order = queue.order.as_ptr();
        queue.request(2, false);
        let current = queue.take().unwrap();
        queue.arrive(current);
        let next = queue.take().unwrap();
        queue.set_failed(next, Some(Error::DecoderFailed));
        queue.set_failed(current, Some(Error::DecoderFailed));
        let tried = queue.tried.clone();
        let failed = queue.failed.clone();

        queue.set_modes(modes(Repeat::Off, true));
        assert_eq!(queue.order.as_ptr(), order);
        assert_eq!((queue.current, queue.candidate), (0, None));
        assert_eq!(queue.order[0], current);
        assert_eq!(queue.fruitless, 0);
        assert_eq!(queue.order[queue.last_skipped().unwrap().0], next);
        queue.go_on();
        assert_eq!(queue.candidate, Some(1));

        queue.set_modes(Modes::default());
        assert_eq!(queue.order.as_ptr(), order);
        assert_eq!(queue.order, [0, 1, 2, 3, 4]);
        assert_eq!((queue.current, queue.candidate), (current, Some(current)));
        assert_eq!(queue.attempts, 2);
        assert_eq!(queue.tried, tried);
        assert_eq!(queue.failed, failed);
        assert_eq!(queue.last_skipped(), Some((next, Error::DecoderFailed)));
    }

    #[test]
    fn a_failure_stays_with_its_track_when_the_order_changes() {
        let mut queue = self::queue(20);
        queue.set_failed(7, Some(Error::DecoderFailed));
        queue.set_modes(modes(Repeat::Off, true));
        let (place, _) = queue.last_skipped().unwrap();
        assert_eq!(queue.label(place), "album/7.flac");
    }

    #[test]
    fn a_new_order_begins_a_search_again() {
        const LENGTH: usize = 20;
        let mut queue = Queue::new(folder(LENGTH), modes(Repeat::All, false));
        for _ in 0..LENGTH - 1 {
            let place = queue.take().unwrap();
            queue.set_failed(place, Some(Error::DecoderFailed));
            queue.arrive(place);
        }
        queue.set_modes(modes(Repeat::All, true));
        let tried: BTreeSet<_> = search(&mut queue).into_iter().collect();
        assert_eq!(tried.len(), LENGTH);
        assert!(queue.all_failed().is_some());
    }

    #[test]
    fn a_book_is_neither_shuffled_nor_repeated() {
        let mut book = folder(20);
        book.in_use = Some(std::fs::File::open("/dev/null").unwrap());
        let mut queue = Queue::new(book, modes(Repeat::All, true));
        assert!(queue.status().fixed && !self::queue(1).status().fixed);
        assert_eq!(play(&mut queue, 30), play(&mut self::queue(20), 30));
    }

    /// Every track fails: lists what is tried until the search ends.
    fn search(queue: &mut Queue) -> Vec<usize> {
        let mut tried = Vec::new();
        while let Some(index) = queue.take() {
            tried.push(index);
            queue.set_failed(index, Some(Error::DecoderFailed));
            queue.arrive(index);
        }
        tried
    }

    #[test]
    fn a_search_for_a_playable_track_always_ends() {
        let mut forwards = queue(4);
        assert_eq!(search(&mut forwards), [0, 1, 2, 3]);
        assert_eq!(forwards.all_failed(), Some((3, Error::DecoderFailed)));

        let mut backwards = queue(4);
        backwards.request(2, true);
        assert_eq!(search(&mut backwards), [2, 1, 0, 1, 2, 3]);
        assert_eq!(backwards.all_failed(), Some((3, Error::DecoderFailed)));
    }

    #[test]
    fn a_track_that_plays_is_followed_by_the_next() {
        let mut queue = queue(3);
        queue.set_failed(1, Some(Error::DecoderFailed));
        queue.request(1, true);
        queue.arrive(1);
        assert_eq!(queue.candidate, Some(0));
        queue.go_on();
        queue.set_failed(1, None);
        assert_eq!((queue.candidate, queue.skipped()), (Some(2), 0));
        assert_eq!(queue.all_failed(), None);
        assert_eq!(queue.label(2), "album/2.flac");
    }

    #[test]
    fn the_latest_attempt_counts_whatever_is_reported_last() {
        let missing = Error::Library("not_found");
        let mut queue = queue(3);
        for _ in 0..3 {
            let index = queue.take().unwrap();
            queue.step(index);
        }
        queue.set_failed(2, Some(missing));
        queue.set_failed(1, Some(Error::DecoderFailed));
        assert_eq!(queue.last_skipped(), Some((2, missing)));
        // The note never names a track that no longer counts.
        queue.set_failed(2, None);
        assert_eq!(queue.last_skipped(), Some((1, Error::DecoderFailed)));
        assert_eq!(queue.skipped(), 1);
        queue.set_failed(1, None);
        assert_eq!(queue.last_skipped(), None);
    }
}
