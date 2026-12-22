// SPDX-License-Identifier: Apache-2.0
//! Which track of a folder comes next. Holds names only, never open files.

use super::{Error, Folder, QueueStatus};

pub(super) struct Queue {
    folder: Folder,
    /// Tracks that could not be played when last tried, by index.
    failed: Vec<bool>,
    last_error: Error,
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
            failed: vec![false; folder.names.len()],
            folder,
            last_error: Error::DecoderFailed,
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
        format!("{}/{}", self.folder.path, self.folder.names[index])
    }

    pub(super) fn status(&self) -> QueueStatus {
        QueueStatus {
            position: self.current + 1,
            length: self.len(),
            truncated: self.folder.truncated,
        }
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
        self.failed[index] = error.is_some();
        self.last_error = error.unwrap_or(self.last_error);
    }

    pub(super) fn skipped(&self) -> usize {
        self.failed.iter().filter(|failed| **failed).count()
    }

    /// The last error, if no track of the folder could be played.
    pub(super) fn all_failed(&self) -> Option<Error> {
        (self.skipped() == self.len()).then_some(self.last_error)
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
        })
    }

    /// Every track fails: lists what is tried until the search ends.
    fn search(queue: &mut Queue) -> Vec<usize> {
        let mut tried = Vec::new();
        while let Some(index) = queue.candidate.take() {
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
        assert_eq!(forwards.all_failed(), Some(Error::DecoderFailed));

        let mut backwards = queue(4);
        backwards.request(2, true);
        assert_eq!(search(&mut backwards), [2, 1, 0, 1, 2, 3]);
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
}
