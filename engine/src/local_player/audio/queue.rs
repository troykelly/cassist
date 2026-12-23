// SPDX-License-Identifier: Apache-2.0
//! Which track of a folder comes next. Holds names only, never open files.

use super::{Error, Folder, QueueStatus};

pub(super) struct Queue {
    folder: Folder,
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
    pub(super) fn new(folder: Folder) -> Self {
        Self {
            tried: vec![0; folder.names.len()],
            attempts: 0,
            failed: vec![None; folder.names.len()],
            stalled: false,
            folder,
            current: 0,
            candidate: Some(0),
            backwards: false,
            reached: false,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.folder.names.len()
    }

    pub(super) fn label(&self, index: usize) -> String {
        let name = &self.folder.names[index];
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
        }
    }

    /// Takes the track to open now, which starts a new attempt at it.
    pub(super) fn take(&mut self) -> Option<usize> {
        let index = self.candidate.take()?;
        self.attempts += 1;
        self.tried[index] = self.attempts;
        Some(index)
    }

    /// Chooses what to try after `index`. If going back finds nothing playable
    /// before the start, it turns round, so a search always ends.
    pub(super) fn step(&mut self, index: usize) {
        self.candidate = if self.backwards && index > 0 {
            Some(index - 1)
        } else {
            self.backwards = false;
            Some(index + 1).filter(|next| *next < self.len())
        };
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
        self.candidate = Some(index);
    }

    /// The current track plays, so its successor follows it.
    pub(super) fn go_on(&mut self) {
        self.backwards = false;
        self.step(self.current);
    }

    pub(super) fn set_failed(&mut self, index: usize, error: Option<Error>) {
        self.failed[index] = error.map(|error| (self.tried[index], error));
    }

    pub(super) fn skipped(&self) -> usize {
        self.failed.iter().flatten().count()
    }

    /// Of the tracks that count as skipped, the one tried last.
    pub(super) fn last_skipped(&self) -> Option<(usize, Error)> {
        let failed = self.failed.iter().enumerate();
        failed
            .filter_map(|(index, failed)| failed.map(|(attempt, error)| (attempt, index, error)))
            .max_by_key(|(attempt, ..)| *attempt)
            .map(|(_, index, error)| (index, error))
    }

    /// The same, if no track of the folder could be played.
    pub(super) fn all_failed(&self) -> Option<(usize, Error)> {
        self.last_skipped().filter(|_| self.skipped() == self.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(length: usize) -> Queue {
        Queue::new(Folder {
            path: "album".into(),
            names: (0..length).map(|index| format!("{index}.flac")).collect(),
            truncated: false,
            start: (0, 0),
            in_use: None,
        })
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
