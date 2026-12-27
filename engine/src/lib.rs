//! Local programme rendering and receiver-side presentation accounting.
//!
//! Positions are half-open frame coordinates; one frame contains one sample per
//! channel. A [`Programme`] is one synchronisation domain at a fixed sample rate.

#![forbid(unsafe_code)]

pub mod abs_progress;
#[cfg(target_os = "linux")]
pub mod acme;
pub mod aes67_sdp;
pub mod announcement;
pub mod artwork;
pub mod audiobookshelf;
mod bounded_queue;
pub mod broadcast_clock;
#[cfg(target_os = "linux")]
pub mod cards;
pub mod cast_discovery;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod clock;
pub mod dns_sd;
pub mod emby;
pub mod fanout;
pub mod file_source;
pub mod graph;
#[cfg(target_os = "linux")]
pub(crate) mod guard;
pub mod io;
pub mod lan;
pub mod lan_service;
#[cfg(target_os = "linux")]
pub mod local_player;
mod network_pcm;
#[cfg(target_os = "linux")]
pub mod network_time;
pub mod osc;
pub mod private_engine;
pub mod processing;
pub mod rate;
pub mod rtp;
pub mod sendspin;
pub mod session;
mod session_control;
pub mod shared_time;
pub mod sleep_timer;
#[cfg(target_os = "linux")]
pub mod speaker;
pub mod speaker_stream;
pub mod telemetry;
pub mod url_source;
pub mod visibility;

/// When this program was built, in Unix seconds. No clock before this can be right. A
/// release passes the time of its commit, so that the same sources give the same
/// program. Without that, it is 1 January 2026.
pub(crate) const BUILT: u64 = match option_env!("CASSIST_BUILT") {
    None => 1_767_225_600,
    Some(text) => match u64::from_str_radix(text, 10) {
        // Until 2100, so that milliseconds are refused too.
        Ok(seconds) if seconds >= 1_767_225_600 && seconds < 4_102_444_800 => seconds,
        _ => panic!("CASSIST_BUILT is no time in Unix seconds"),
    },
};

use std::{
    collections::VecDeque,
    num::{NonZeroU32, NonZeroUsize},
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

/// Resource limits and the interleaved PCM format for one domain.
pub struct Config {
    pub sample_rate: NonZeroU32,
    pub channels: NonZeroUsize,
    pub max_block_frames: NonZeroUsize,
    /// Maximum outstanding render blocks (including any partly acknowledged block).
    pub history_blocks: NonZeroUsize,
    pub max_receivers: NonZeroUsize,
}

/// Opaque identity of a source selection or seek, unique within the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentEpoch(u64);

/// Opaque identity of one fixed set of receivers, unique within the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cohort(u64);

/// Decoded primary content, already in the domain's PCM format and frame rate.
/// The epoch and frame protect against late decoder output after a seek or stall.
pub struct Input<'a> {
    pub epoch: ContentEpoch,
    pub start_frame: u64,
    pub samples: &'a [f32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Capacity,
    InvalidBlock,
    FrameOverflow,
    StaleContent,
    UnexpectedContentFrame,
    InvalidReceiverCount,
    InvalidReceiver,
    StaleCohort,
    InvalidPresentation,
    PresentationGap,
    IdentityExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracking {
    Inactive,
    Active,
    Suspended,
    HistoryLost,
}

/// The current epoch's last common confirmed content position, not a play command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub epoch: ContentEpoch,
    pub next_source_frame: u64,
    /// Distinct content frames confirmed by all receivers in this epoch. Not the
    /// difference from the initial offset: re-arming can skip unconfirmed frames.
    pub confirmed_frames: u64,
}

struct Selection {
    epoch: ContentEpoch,
    next_frame: u64,
    checkpoint: Option<Checkpoint>,
}

#[derive(Clone, Copy)]
struct Mapping {
    epoch: ContentEpoch,
    source_start: u64,
}

struct Block {
    start: u64,
    end: u64,
    primary: Option<Primary>,
}

struct Primary {
    mapping: Mapping,
    window: Range<u64>,
    muted: Range<u64>,
}

struct ActiveCohort {
    token: Cohort,
    origin: u64,
    through: u64,
    at_frontier: usize,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn identity() -> Result<u64, Error> {
    // Control path only. Relaxed is sufficient for uniqueness; application
    // synchronization publishes the resulting value to any other threads.
    let mut next = NEXT_ID.load(Ordering::Relaxed);
    loop {
        let successor = next.checked_add(1).ok_or(Error::IdentityExhausted)?;
        match NEXT_ID.compare_exchange_weak(next, successor, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(id) => return Ok(id),
            Err(observed) => next = observed,
        }
    }
}

/// One ownership boundary for rendering and attribution. No wall-clock reads,
/// networking, timers or internal threads. The caller serializes all operations.
pub struct Programme {
    config: Config,
    head: u64,
    selection: Option<Selection>,
    tracking: Tracking,
    active: Option<ActiveCohort>,
    receiver_through: Vec<u64>,
    blocks: VecDeque<Block>,
}

impl Programme {
    /// Allocate bounded metadata up front. The caller supplies all PCM storage.
    pub fn new(config: Config, start_frame: u64) -> Result<Self, Error> {
        let mut receiver_through = Vec::new();
        receiver_through
            .try_reserve_exact(config.max_receivers.get())
            .map_err(|_| Error::Capacity)?;
        let mut blocks = VecDeque::new();
        blocks
            .try_reserve_exact(config.history_blocks.get())
            .map_err(|_| Error::Capacity)?;
        Ok(Self {
            config,
            head: start_frame,
            selection: None,
            tracking: Tracking::Inactive,
            active: None,
            receiver_through,
            blocks,
        })
    }

    pub fn sample_rate(&self) -> NonZeroU32 {
        self.config.sample_rate
    }

    /// Exclusive rendered frontier; says nothing about presentation.
    pub fn head(&self) -> u64 {
        self.head
    }

    /// Select or seek primary content at the next render boundary. The sample
    /// clock and the armed receivers do not change; old evidence is not credited
    /// to the new epoch. Persist any previous checkpoint before selecting again.
    pub fn select(&mut self, source_frame: u64) -> Result<ContentEpoch, Error> {
        let epoch = Self::reserve_epoch()?;
        self.install_selection(source_frame, epoch);
        Ok(epoch)
    }

    fn reserve_epoch() -> Result<ContentEpoch, Error> {
        identity().map(ContentEpoch)
    }

    fn install_selection(&mut self, source_frame: u64, epoch: ContentEpoch) {
        self.selection = Some(Selection {
            epoch,
            next_frame: source_frame,
            checkpoint: None,
        });
    }

    /// Start or replace the fixed receiver roster at the current render head.
    /// Map real receivers (or a group with aggregate evidence) to distinct slots
    /// `0..receivers`. Replacing a roster never credits abandoned intervals.
    pub fn arm(&mut self, receivers: NonZeroUsize) -> Result<Cohort, Error> {
        let count = receivers.get();
        if count > self.config.max_receivers.get() {
            return Err(Error::InvalidReceiverCount);
        }
        let token = Cohort(identity()?);
        self.blocks.clear();
        self.receiver_through.clear();
        self.receiver_through.resize(count, self.head);
        self.active = Some(ActiveCohort {
            token,
            origin: self.head,
            through: self.head,
            at_frontier: count,
        });
        self.tracking = Tracking::Active;
        Ok(token)
    }

    /// Freeze attribution immediately (e.g. receiver disconnected or cannot
    /// assure continuity); rendering continues without evidence for this cohort.
    pub fn suspend(&mut self, cohort: Cohort) -> Result<(), Error> {
        if self.active.as_ref().map(|active| active.token) != Some(cohort) {
            return Err(Error::StaleCohort);
        }
        self.stop_tracking(Tracking::Suspended);
        Ok(())
    }

    fn stop_tracking(&mut self, tracking: Tracking) {
        self.active = None;
        self.blocks.clear();
        self.receiver_through.clear();
        self.tracking = tracking;
    }

    pub fn tracking(&self) -> Tracking {
        self.tracking
    }

    /// Exclusive common contiguous presentation frontier for the active cohort.
    /// Unknown until all active receivers have confirmed at least one frame.
    pub fn presented_through(&self) -> Option<u64> {
        self.active
            .as_ref()
            .and_then(|active| (active.through > active.origin).then_some(active.through))
    }

    /// Copy a bounded block of PCM or produce silence. Both advance presentation
    /// time; only PCM advances the selected source position. Each buffer is
    /// interleaved and contains whole frames. Errors change neither output nor
    /// state. History exhaustion disarms attribution without blocking render.
    pub fn render(
        &mut self,
        input: Option<Input<'_>>,
        output: &mut [f32],
    ) -> Result<Range<u64>, Error> {
        let range = self.block_range(output.len())?;
        let primary = self
            .prepare_input(input.as_ref(), output.len(), range.end - range.start)?
            .map(|mapping| Primary {
                mapping,
                window: range.clone(),
                muted: range.end..range.end,
            });
        Self::copy_input(input, output, output.len());
        self.record_block(range.clone(), primary);
        self.head = range.end;
        Ok(range)
    }

    fn block_range(&self, samples: usize) -> Result<Range<u64>, Error> {
        let channels = self.config.channels.get();
        let frames = samples / channels;
        if samples == 0
            || frames > self.config.max_block_frames.get()
            || frames * channels != samples
        {
            return Err(Error::InvalidBlock);
        }
        // Engine targets are 64-bit; slice lengths fit in u64 on those targets.
        let start = self.head;
        let end = start
            .checked_add(frames as u64)
            .ok_or(Error::FrameOverflow)?;
        Ok(start..end)
    }

    // Check the entire offered block before any stage mutates its state.
    // Only the prefix that will consume primary PCM affects its source cursor.
    fn prepare_input(
        &mut self,
        input: Option<&Input<'_>>,
        offered_samples: usize,
        consumed_frames: u64,
    ) -> Result<Option<Mapping>, Error> {
        let Some(input) = input else { return Ok(None) };
        if input.samples.len() != offered_samples {
            return Err(Error::InvalidBlock);
        }
        let selection = self
            .selection
            .as_mut()
            .filter(|selection| selection.epoch == input.epoch)
            .ok_or(Error::StaleContent)?;
        if selection.next_frame != input.start_frame {
            return Err(Error::UnexpectedContentFrame);
        }
        selection.next_frame = input
            .start_frame
            .checked_add(consumed_frames)
            .ok_or(Error::FrameOverflow)?;
        Ok(Some(Mapping {
            epoch: input.epoch,
            source_start: input.start_frame,
        }))
    }

    fn copy_input(input: Option<Input<'_>>, output: &mut [f32], consumed_samples: usize) {
        let (content, silence) = output.split_at_mut(consumed_samples);
        if let Some(input) = input {
            content.copy_from_slice(&input.samples[..consumed_samples]);
        } else {
            content.fill(0.0);
        }
        silence.fill(0.0);
    }

    fn record_block(&mut self, range: Range<u64>, primary: Option<Primary>) {
        if self.active.is_some() {
            if self.blocks.len() == self.config.history_blocks.get() {
                self.stop_tracking(Tracking::HistoryLost);
            } else {
                self.blocks.push_back(Block {
                    start: range.start,
                    end: range.end,
                    primary,
                });
            }
        }
    }

    /// Record an observed contiguous interval of actual presentation, already
    /// mapped to the programme clock by the sink adapter. Never call this for
    /// transmitted bytes, queued buffers, estimated elapsed wall time, or a gap.
    /// Duplicates/overlap are idempotent; a hole needs contiguous evidence or
    /// explicit suspend/re-arm, not an assumed cumulative high-water mark.
    pub fn presented(
        &mut self,
        cohort: Cohort,
        receiver: usize,
        frames: Range<u64>,
    ) -> Result<(), Error> {
        let active = self
            .active
            .as_mut()
            .filter(|active| active.token == cohort)
            .ok_or(Error::StaleCohort)?;
        let cursor = self
            .receiver_through
            .get_mut(receiver)
            .ok_or(Error::InvalidReceiver)?;
        if frames.start < active.origin || frames.start >= frames.end || frames.end > self.head {
            return Err(Error::InvalidPresentation);
        }
        if frames.start > *cursor {
            return Err(Error::PresentationGap);
        }
        if frames.end <= *cursor {
            return Ok(());
        }
        let was_limiting = *cursor == active.through;
        *cursor = frames.end;
        if !was_limiting {
            return Ok(());
        }
        active.at_frontier -= 1;
        if active.at_frontier != 0 {
            return Ok(());
        }
        // The common frontier moves only once the last tied receiver leaves
        // it. A synchronous burst therefore scans the roster only once.
        let (mut through, mut ties) = (u64::MAX, 0);
        for &cursor in &self.receiver_through {
            if cursor < through {
                through = cursor;
                ties = 1;
            } else if cursor == through {
                ties += 1;
            }
        }
        active.at_frontier = ties;
        let previous = active.through;
        active.through = through;
        while let Some(block) = self.blocks.front() {
            if block.start >= through {
                break;
            }
            let left = previous.max(block.start);
            let right = through.min(block.end);
            if let (Some(selection), Some(primary)) = (&mut self.selection, &block.primary) {
                let mapping = primary.mapping;
                if selection.epoch == mapping.epoch {
                    let left = left.max(primary.window.start);
                    let right = right.min(primary.window.end);
                    let before = right.min(primary.muted.start);
                    let after = left.max(primary.muted.end);
                    let count = before.saturating_sub(left) + right.saturating_sub(after);
                    if count != 0 {
                        let earlier = selection
                            .checkpoint
                            .map_or(0, |checkpoint| checkpoint.confirmed_frames);
                        let last = if right > after { right } else { before };
                        // Mappings fit in the source coordinate by construction.
                        // Credited intervals cannot overlap in the u64 programme clock.
                        selection.checkpoint = Some(Checkpoint {
                            epoch: mapping.epoch,
                            next_source_frame: mapping.source_start + (last - block.start),
                            confirmed_frames: earlier + count,
                        });
                    }
                }
            }
            if block.end > through {
                break;
            }
            self.blocks.pop_front();
        }
        Ok(())
    }

    /// Last confirmed content, even if attribution is currently suspended or
    /// history was lost. This is a point-in-time snapshot, not durable state.
    pub fn checkpoint(&self) -> Option<Checkpoint> {
        self.selection
            .as_ref()
            .and_then(|selection| selection.checkpoint)
    }
}
