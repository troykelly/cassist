//! Audiobookshelf source coordinates and progress reconciliation on the control path.
//!
//! One [`Progress`] is owned by the caller for one programme and one authenticated
//! server/user/item[/episode]. The caller serializes transport and programme
//! operations. This module neither reads clocks nor performs I/O.

use std::num::NonZeroU32;

use crate::{ContentEpoch, Programme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Position,
    Layout,
    SampleRate,
    Engine(crate::Error),
    EvidenceGap,
    Finished,
    Conflict,
    InFlight,
    NoWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    start: u64,
    end: u64,
}

impl Span {
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    /// Convert absolute seconds (not start plus rounded duration) to frame edges.
    pub fn from_seconds(rate: NonZeroU32, start: f64, end: f64) -> Result<Self, Error> {
        let span = Self::new(
            seconds_to_frames(rate, start)?,
            seconds_to_frames(rate, end)?,
        );
        (span.start < span.end)
            .then_some(span)
            .ok_or(Error::Position)
    }
}

// Beyond this range f64 cannot reliably support nearest-frame conversion across
// a round trip via seconds at arbitrary sample rates.
const MAX_FRAME: u64 = (1 << 51) - 1;

fn seconds_to_frames(rate: NonZeroU32, seconds: f64) -> Result<u64, Error> {
    let frames = (seconds * f64::from(rate.get())).round();
    if !seconds.is_finite() || seconds < 0.0 || frames > MAX_FRAME as f64 {
        return Err(Error::Position);
    }
    Ok(frames as u64)
}

/// A logical seek destination. Track and chapter indexes are positions in the
/// validated metadata arrays, not provider IDs. Offsets are local frame counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Item(u64),
    Track { index: usize, offset: u64 },
    Chapter { index: usize, offset: u64 },
}

/// A borrowed, validated map of contiguous tracks and non-overlapping chapters
/// in one item timeline. Chapters may cross tracks and do not have to cover it.
#[derive(Clone, Copy, Debug)]
pub struct Layout<'a> {
    rate: NonZeroU32,
    tracks: &'a [Span],
    chapters: &'a [Span],
    end: u64,
}

impl<'a> Layout<'a> {
    pub fn new(rate: NonZeroU32, tracks: &'a [Span], chapters: &'a [Span]) -> Result<Self, Error> {
        let mut end = 0;
        for span in tracks {
            if span.start != end || span.end <= span.start || span.end > MAX_FRAME {
                return Err(Error::Layout);
            }
            end = span.end;
        }
        if end == 0 {
            return Err(Error::Layout);
        }
        let mut previous = 0;
        for span in chapters {
            if span.start < previous || span.end <= span.start || span.end > end {
                return Err(Error::Layout);
            }
            previous = span.end;
        }
        Ok(Self {
            rate,
            tracks,
            chapters,
            end,
        })
    }

    pub fn frame(self, position: Position) -> Result<u64, Error> {
        let (span, offset) = match position {
            Position::Item(frame) => {
                return (frame < self.end).then_some(frame).ok_or(Error::Position)
            }
            Position::Track { index, offset } => (self.tracks.get(index), offset),
            Position::Chapter { index, offset } => (self.chapters.get(index), offset),
        };
        let span = span.ok_or(Error::Position)?;
        (offset < span.end - span.start)
            .then(|| span.start + offset)
            .ok_or(Error::Position)
    }

    fn lookup(spans: &[Span], frame: u64) -> Option<(usize, u64)> {
        let index = spans.partition_point(|span| span.end <= frame);
        let offset = frame.checked_sub(spans.get(index)?.start)?;
        Some((index, offset))
    }

    pub fn track(self, frame: u64) -> Option<(usize, u64)> {
        Self::lookup(self.tracks, frame)
    }

    pub fn chapter(self, frame: u64) -> Option<(usize, u64)> {
        Self::lookup(self.chapters, frame)
    }
}

/// An authenticated Media Progress snapshot; `None` means confirmed absence of
/// the row, never an unauthenticated, failed, or ambiguous read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Remote {
    pub current_seconds: f64,
    pub duration_seconds: f64,
    /// The returned `progress` field, not recomputed from currentTime/duration.
    pub fraction: f64,
    pub last_update_ms: u64,
    pub finished: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub frame: u64,
    pub finished: bool,
}

/// Absolute item progress, not listening statistics. For the ordinary ABS
/// progress PATCH, serialize `finished` as `isFinished: true` only when true;
/// omit it otherwise. Set `markAsFinishedTimeRemaining: 0` to disable early finish
/// on existing-row updates (new-row creation uses the supplied finish flag).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Write {
    pub current_seconds: f64,
    pub duration_seconds: f64,
    pub fraction: f64,
    pub finished: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Idle,
    Write(Write),
    /// Remote wins. Drop this reconciler and explicitly reselect from a fresh
    /// snapshot before publishing more progress for this scope.
    Conflict(Option<Remote>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verification {
    /// The requested projection is present remotely. ABS does not expose proof
    /// of which client wrote it, or a conditional-write guarantee.
    Converged,
}

pub struct Progress<'a> {
    layout: Layout<'a>,
    base: Option<Remote>,
    persisted: Cursor,
    cursor: Cursor,
    active: Option<(ContentEpoch, u64)>,
    write: Option<Cursor>,
    conflicted: bool,
}

impl<'a> Progress<'a> {
    pub fn new(layout: Layout<'a>, remote: Option<Remote>) -> Result<Self, Error> {
        let cursor = Self::remote_cursor(layout, remote)?;
        Ok(Self {
            layout,
            base: remote,
            persisted: cursor,
            cursor,
            active: None,
            write: None,
            conflicted: false,
        })
    }

    fn remote_cursor(layout: Layout<'_>, remote: Option<Remote>) -> Result<Cursor, Error> {
        let Some(remote) = remote else {
            return Ok(Cursor {
                frame: 0,
                finished: false,
            });
        };
        if !remote.duration_seconds.is_finite()
            || remote.duration_seconds < 0.0
            || !(0.0..=1.0).contains(&remote.fraction)
        {
            return Err(Error::Position);
        }
        let frame = seconds_to_frames(layout.rate, remote.current_seconds)?;
        if frame > layout.end {
            return Err(Error::Position);
        }
        Ok(Cursor {
            frame,
            finished: remote.finished,
        })
    }

    fn check_conflict(&self) -> Result<(), Error> {
        if self.conflicted {
            Err(Error::Conflict)
        } else {
            Ok(())
        }
    }

    pub fn checkpoint(&self) -> Cursor {
        self.cursor
    }

    /// Harvest only common, contiguous, current-epoch content presentation. A
    /// cohort change must not create a forward jump; reselect the saved cursor
    /// after a gap. Pause or seek can call this before changing programme state.
    pub fn observe(&mut self, programme: &Programme) -> Result<bool, Error> {
        self.check_conflict()?;
        if programme.sample_rate() != self.layout.rate {
            return Err(Error::SampleRate);
        }
        let Some((epoch, start)) = self.active else {
            return Ok(false);
        };
        let Some(evidence) = programme.checkpoint().filter(|e| e.epoch == epoch) else {
            return Ok(false);
        };
        if evidence.next_source_frame > self.layout.end
            || evidence.next_source_frame.checked_sub(start) != Some(evidence.confirmed_frames)
        {
            self.active = None;
            return Err(Error::EvidenceGap);
        }
        let next = Cursor {
            frame: evidence.next_source_frame,
            finished: evidence.next_source_frame == self.layout.end,
        };
        let advanced = self.cursor != next;
        self.cursor = next;
        Ok(advanced)
    }

    /// Freeze at evidence already available, never at the rendered head. Caller
    /// stops supplying content and schedules a flush. Late evidence is ignored.
    pub fn pause(&mut self, programme: &Programme) -> Result<(), Error> {
        self.observe(programme)?;
        self.active = None;
        Ok(())
    }

    /// Resume or rejoin by selecting from the saved cursor. Caller re-arms lost
    /// cohorts and supplies fresh decoder frames for the returned epoch.
    pub fn resume(&mut self, programme: &mut Programme) -> Result<ContentEpoch, Error> {
        self.observe(programme)?;
        self.select(programme, self.cursor.frame)
    }

    /// Discontinuity without changing the persisted cursor until new content is
    /// presented. Snapshot the old epoch first, before `Programme::select`.
    pub fn seek(
        &mut self,
        programme: &mut Programme,
        position: Position,
    ) -> Result<ContentEpoch, Error> {
        let frame = self.layout.frame(position)?;
        self.observe(programme)?;
        self.select(programme, frame)
    }

    fn select(&mut self, programme: &mut Programme, frame: u64) -> Result<ContentEpoch, Error> {
        if self.cursor.finished || frame == self.layout.end {
            return Err(Error::Finished);
        }
        let epoch = programme.select(frame).map_err(Error::Engine)?;
        self.active = Some((epoch, frame));
        Ok(epoch)
    }

    /// Compare a fresh authenticated read with the exact last observed baseline.
    /// Send at most one allowed PATCH, promptly and without automatic retries.
    /// `prepare` reserves the write until `verify`, even on transport failure.
    pub fn prepare(&mut self, fresh: Option<Remote>) -> Result<Decision, Error> {
        self.check_conflict()?;
        if self.write.is_some() {
            return Err(Error::InFlight);
        }
        if fresh != self.base {
            self.conflicted = true;
            return Ok(Decision::Conflict(fresh));
        }
        if self.cursor == self.persisted {
            return Ok(Decision::Idle);
        }
        self.write = Some(self.cursor);
        Ok(Decision::Write(self.payload(self.cursor)))
    }

    fn payload(&self, cursor: Cursor) -> Write {
        let rate = f64::from(self.layout.rate.get());
        Write {
            current_seconds: cursor.frame as f64 / rate,
            duration_seconds: self.layout.end as f64 / rate,
            fraction: cursor.frame as f64 / self.layout.end as f64,
            finished: cursor.finished,
        }
    }

    /// Call only with a fresh authenticated read back after the attempt ended;
    /// never use an HTTP status, cached snapshot or an invalid read as convergence.
    /// A missing/mismatching row latches conflict rather than replaying stale data.
    pub fn verify(&mut self, fresh: Option<Remote>) -> Result<Verification, Error> {
        self.check_conflict()?;
        let sent = self.write.ok_or(Error::NoWrite)?;
        let expected = self.payload(sent);
        self.write = None;
        if !fresh.is_some_and(|observed| {
            observed.current_seconds == expected.current_seconds
                && observed.duration_seconds == expected.duration_seconds
                && observed.fraction == expected.fraction
                && observed.finished == expected.finished
                && self
                    .base
                    .is_none_or(|old| observed.last_update_ms >= old.last_update_ms)
        }) {
            self.conflicted = true;
            return Err(Error::Conflict);
        }
        self.base = fresh;
        self.persisted = sent;
        Ok(Verification::Converged)
    }
}
