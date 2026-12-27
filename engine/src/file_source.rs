//! Engine-local RIFF/WAVE ingestion from already-authorized local backing.
//!
//! Opening/decoding can block: keep `from_authorized_file` and `read` on the
//! ingest side of the render boundary. The renderer only consumes decoded PCM.

use crate::{
    session::{output::SessionOutput, SessionId},
    ContentEpoch, Input, Programme,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fmt, fs::File, io, num::NonZeroU32, os::unix::fs::FileExt};

pub const MAX_READ_FRAMES: usize = 4096;
const MAX_CHANNELS: usize = 2;
const SAMPLE_BYTES: usize = 2;
const MAX_CHUNKS: usize = 1024;
const MAX_INTERRUPTS: usize = 4;
pub(crate) const MAX_MEMORY_BYTES: usize = 4 * 1024 * 1024;
const MEMORY_RATE: u32 = 48_000;
const MAX_MEMORY_FRAMES: u64 = 20 * MEMORY_RATE as u64;

/// Public failure categories. Errors never carry paths, OS messages or bytes.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    NotRegularFile,
    Io,
    Truncated,
    Malformed,
    Unsupported,
    ChunkLimit,
    DomainMismatch,
    InvalidPosition,
    InvalidBlock,
    Programme(crate::Error),
    Output(crate::session::output::Error),
    StalePreparation,
    Cancelled,
    NoPreroll,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for Error {}

/// Engine-owned handle to one PCM WAVE source. Not a path, control token or
/// external identifier. Drop it to release the backing.
pub struct LocalWave {
    backing: Backing,
    format: Format,
    data_offset: u64,
    frames: u64,
}

/// A parsed local WAVE retaining the exact read-only, kernel-sealed file.
/// Internal engine intake boundary shared with the supervisor executable.
/// This proves stable bytes, not source authority or permission to play.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub struct SealedLocalWave(LocalWave);

#[cfg(target_os = "linux")]
impl SealedLocalWave {
    /// Consume the already authorized file, without reopening or copying it.
    /// Check the complete sealed extent against the caller's explicit cap
    /// before parsing. Extra seals are allowed; FUTURE_WRITE is insufficient.
    pub fn from_file(file: File, max_bytes: std::num::NonZeroU64) -> Result<Self, Error> {
        use nix::fcntl::{fcntl, FcntlArg, OFlag, SealFlag};

        let flags =
            OFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GETFL).map_err(|_| Error::Io)?);
        if flags.intersects(OFlag::O_ACCMODE | OFlag::O_PATH) {
            return Err(Error::Unsupported);
        }
        if !file.metadata().map_err(|_| Error::Io)?.is_file() {
            return Err(Error::NotRegularFile);
        }
        let required = SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK;
        let seals =
            SealFlag::from_bits_retain(fcntl(&file, FcntlArg::F_GET_SEALS).map_err(|_| Error::Io)?);
        if !seals.contains(required) {
            return Err(Error::Unsupported);
        }
        // Length is stable only after verifying the non-removable seals.
        let len = file.metadata().map_err(|_| Error::Io)?.len();
        if len > max_bytes.get() {
            return Err(Error::Unsupported);
        }
        LocalWave::parse(Backing::SealedFile(file), len).map(Self)
    }

    /// Borrow the parsed source. No conversion from or into an unchecked owner.
    pub fn wave(&self) -> &LocalWave {
        &self.0
    }
}

enum Backing {
    File(File),
    #[cfg(target_os = "linux")]
    SealedFile(File),
    Memory(Box<[u8]>),
}

impl Backing {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        match self {
            Self::File(file) => read_file_exact_at(file, offset, buf),
            #[cfg(target_os = "linux")]
            Self::SealedFile(file) => read_file_exact_at(file, offset, buf),
            Self::Memory(bytes) => {
                let start = usize::try_from(offset).map_err(|_| Error::Truncated)?;
                let end = start.checked_add(buf.len()).ok_or(Error::Truncated)?;
                buf.copy_from_slice(bytes.get(start..end).ok_or(Error::Truncated)?);
                Ok(())
            }
        }
    }
}

struct Format {
    channels: usize,
    rate: NonZeroU32,
}

impl Format {
    fn align(&self) -> usize {
        self.channels * SAMPLE_BYTES
    }

    fn parse(backing: &Backing, offset: u64, size: u64) -> Result<Self, Error> {
        if size < 16 {
            return Err(Error::Malformed);
        }
        let mut bytes = [0; 18];
        backing.read_exact_at(offset, &mut bytes[..16])?;
        if u16::from_le_bytes([bytes[0], bytes[1]]) != 1
            || u16::from_le_bytes([bytes[14], bytes[15]]) != 16
        {
            return Err(Error::Unsupported);
        }
        match size {
            16 => (),
            18 => {
                backing.read_exact_at(offset + 16, &mut bytes[16..])?;
                if bytes[16..] != [0, 0] {
                    return Err(Error::Malformed);
                }
            }
            _ => return Err(Error::Malformed),
        }
        let channels = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
        if channels == 0 {
            return Err(Error::Malformed);
        }
        if channels > MAX_CHANNELS {
            return Err(Error::Unsupported);
        }
        let rate = NonZeroU32::new(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
            .ok_or(Error::Malformed)?;
        let format = Self { channels, rate };
        let align = usize::from(u16::from_le_bytes([bytes[12], bytes[13]]));
        let byte_rate = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if align != format.align() || rate.get().checked_mul(align as u32) != Some(byte_rate) {
            return Err(Error::Malformed);
        }
        Ok(format)
    }
}

impl LocalWave {
    /// Provenance of the exact backing, not a source grant or format check.
    #[cfg(target_os = "linux")]
    pub(crate) fn is_sealed(&self) -> bool {
        matches!(self.backing, Backing::SealedFile(_))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn is_sealed(&self) -> bool {
        false
    }

    /// Takes ownership of a readable descriptor that trusted engine code has
    /// already authorized for this session. This does not authenticate a caller
    /// or open, reopen or authorize any path. The grantor must control how it
    /// opens the descriptor and guarantee a local file with stable contents.
    pub fn from_authorized_file(file: File) -> Result<Self, Error> {
        let metadata = file.metadata().map_err(|_| Error::Io)?;
        if !metadata.is_file() {
            return Err(Error::NotRegularFile);
        }
        Self::parse(Backing::File(file), metadata.len())
    }

    /// Takes ownership of one complete immutable body already authorized by
    /// trusted ingest code. The caller must cap the download before allocation;
    /// this check caps the decoder's retained bytes, not the caller's memory.
    /// Neither authorization nor transport validation is performed here.
    #[allow(
        dead_code,
        reason = "only used by undispatched original-audio qualification"
    )]
    pub(crate) fn from_authorized_memory(bytes: Box<[u8]>) -> Result<Self, Error> {
        let len = bytes.len();
        if len > MAX_MEMORY_BYTES {
            return Err(Error::Unsupported);
        }
        let wave = Self::parse(Backing::Memory(bytes), len as u64)?;
        if wave.sample_rate().get() != MEMORY_RATE
            || !(1..=MAX_MEMORY_FRAMES).contains(&wave.frames)
        {
            return Err(Error::Unsupported);
        }
        Ok(wave)
    }

    fn parse(backing: Backing, len: u64) -> Result<Self, Error> {
        let mut header = [0; 12];
        backing.read_exact_at(0, &mut header)?;
        if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
            return Err(Error::Unsupported);
        }
        let end = 8 + u32_at_4(&header);
        if end > len {
            return Err(Error::Truncated);
        }
        if end < 12 || end != len {
            return Err(Error::Malformed);
        }

        let (mut format, mut data) = (None, None);
        let mut offset = 12;
        let mut chunk = [0; 8];
        for _ in 0..MAX_CHUNKS {
            if offset == end {
                break;
            }
            if end - offset < 8 {
                return Err(Error::Malformed);
            }
            backing.read_exact_at(offset, &mut chunk)?;
            let size = u32_at_4(&chunk);
            let payload = offset + 8;
            // All terms fit even when both RIFF and chunk sizes are u32::MAX.
            offset = payload + size + size % 2;
            if offset > end {
                return Err(Error::Malformed);
            }
            match &chunk[..4] {
                b"fmt " if format.is_none() => {
                    format = Some(Format::parse(&backing, payload, size)?);
                }
                b"data" if format.is_some() && data.is_none() => data = Some((payload, size)),
                b"fmt " | b"data" => return Err(Error::Malformed),
                _ => (), // Skip ancillary bytes by offset, including the pad byte.
            }
        }
        if offset != end {
            return Err(Error::ChunkLimit);
        }
        let format = format.ok_or(Error::Malformed)?;
        let (data_offset, data_size) = data.ok_or(Error::Malformed)?;
        let align = format.align() as u64;
        if data_size % align != 0 {
            return Err(Error::Malformed);
        }
        Ok(Self {
            backing,
            format,
            data_offset,
            frames: data_size / align,
        })
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn channels(&self) -> usize {
        self.format.channels
    }

    pub fn sample_rate(&self) -> NonZeroU32 {
        self.format.rate
    }

    /// Select this source or seek at a render boundary; no I/O. A failure does
    /// not change the selected epoch. A position at the end selects EOF.
    pub fn select(
        &self,
        programme: &mut Programme,
        frame: u64,
    ) -> Result<WaveSelection<'_>, Error> {
        self.validate_selection(&programme.config, frame)?;
        let epoch = programme.select(frame).map_err(Error::Programme)?;
        Ok(self.bind(epoch, programme.config.max_block_frames.get()))
    }

    fn validate_selection(&self, config: &crate::Config, frame: u64) -> Result<(), Error> {
        if self.sample_rate() != config.sample_rate || self.channels() != config.channels.get() {
            return Err(Error::DomainMismatch);
        }
        if frame > self.frames {
            return Err(Error::InvalidPosition);
        }
        Ok(())
    }

    fn bind(&self, epoch: ContentEpoch, max_frames: usize) -> WaveSelection<'_> {
        WaveSelection {
            source: SelectionSource::Borrowed(self),
            epoch,
            max_frames: MAX_READ_FRAMES.min(max_frames),
        }
    }

    /// Validate a source already authorized by the local grantor for this
    /// output. No I/O or mutation. This does not authorize another owner,
    /// output or content epoch.
    pub fn prepare_output(
        &self,
        output: &SessionOutput,
        owner: SessionId,
        frame: u64,
    ) -> Result<PreparedWave<'_>, Error> {
        let (config, previous) = output.selection_basis(owner).map_err(Error::Output)?;
        self.validate_selection(config, frame)?;
        Ok(PreparedWave {
            source: self,
            owner,
            previous,
            frame,
            max_frames: config.max_block_frames.get(),
        })
    }
}

/// Exact source and frame prepared for one live output selection. Drop it to
/// cancel before commit. It borrows the source and holds no PCM.
#[must_use = "a prepared source changes nothing until committed"]
pub struct PreparedWave<'a> {
    source: &'a LocalWave,
    owner: SessionId,
    previous: Option<ContentEpoch>,
    frame: u64,
    max_frames: usize,
}

impl<'a> PreparedWave<'a> {
    /// Stage one exact first block off render. No epoch exists yet, and the
    /// immutable borrow prevents replacement of the samples before commit.
    /// The caller must start with a fresh cancellation flag and never clear it.
    pub fn preroll<'b>(
        self,
        dst: &'b mut [f32],
        cancel: &'a AtomicBool,
    ) -> Result<PrerolledWave<'a, 'b>, Error> {
        let samples = self
            .source
            .decode(self.frame, self.max_frames, dst, Some(cancel))?;
        if samples.is_empty() {
            return Err(Error::NoPreroll);
        }
        Ok(PrerolledWave {
            prepared: self,
            samples,
            cancel,
        })
    }

    pub(crate) fn check_output(&self, output: &SessionOutput) -> Result<(), Error> {
        let (_, current) = output.selection_basis(self.owner).map_err(Error::Output)?;
        if current != self.previous {
            return Err(Error::StalePreparation);
        }
        Ok(())
    }

    /// Commit at a render boundary after the trusted owner rechecks authority.
    /// A stopped/replaced output or intervening selection cannot be overwritten.
    /// No reads, allocations or changes to the programme clock or endpoints.
    pub fn commit(self, output: &mut SessionOutput) -> Result<WaveSelection<'a>, Error> {
        self.check_output(output)?;
        let epoch = output
            .select(self.owner, self.frame)
            .map_err(Error::Output)?;
        Ok(self.source.bind(epoch, self.max_frames))
    }
}

/// One decoded prefix, inseparable from the original source, frame and
/// prepared selection. Only `commit` can issue PCM for the new output epoch.
#[must_use]
pub struct PrerolledWave<'a, 'b> {
    prepared: PreparedWave<'a>,
    samples: &'b [f32],
    cancel: &'a AtomicBool,
}

impl<'a, 'b> PrerolledWave<'a, 'b> {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.prepared.source.channels()
    }

    pub(crate) fn check_output(&self, output: &SessionOutput) -> Result<(), Error> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        self.prepared.check_output(output)
    }

    /// Use at the render boundary after the caller has serialized its commit
    /// decision against revocation and cancellation. A concurrent cancellation
    /// flag is cooperative, not a transaction or egress fence.
    pub fn commit(
        self,
        output: &mut SessionOutput,
    ) -> Result<(WaveSelection<'a>, Input<'b>), Error> {
        self.check_output(output)?;
        let start_frame = self.prepared.frame;
        let selection = self.prepared.commit(output)?;
        let input = Input {
            epoch: selection.epoch,
            start_frame,
            samples: self.samples,
        };
        Ok((selection, input))
    }
}

/// Binds reads from one source to the content epoch created at selection.
/// Old in-flight reads retain the old epoch so the renderer will reject them.
pub struct WaveSelection<'a> {
    source: SelectionSource<'a>,
    epoch: ContentEpoch,
    max_frames: usize,
}

/// A privately collected immutable body and its one process-wide slot.
/// Unlike a sealed file, this proof establishes completed HTTP collection,
/// not kernel seals, provider identity, or permission to play.
pub(crate) struct RetainedUrlWave {
    wave: LocalWave,
    // Body is dropped before the capacity slot is released.
    _slot: tokio::sync::OwnedSemaphorePermit,
}

impl RetainedUrlWave {
    pub(crate) fn from_collected(body: crate::url_source::CollectedWave) -> Result<Self, Error> {
        let (bytes, slot) = body.into_parts();
        let wave = LocalWave::from_authorized_memory(bytes)?;
        if wave.channels() != 2 || wave.frames() < 2 * SEEK_BLOCK_FRAMES as u64 {
            return Err(Error::Unsupported);
        }
        Ok(Self { wave, _slot: slot })
    }
}

#[derive(Clone)]
enum SelectionSource<'a> {
    Borrowed(&'a LocalWave),
    Url(std::sync::Arc<RetainedUrlWave>),
}

impl SelectionSource<'_> {
    fn wave(&self) -> &LocalWave {
        match self {
            Self::Borrowed(wave) => wave,
            Self::Url(body) => &body.wave,
        }
    }

    fn same(&self, other: &SelectionSource<'_>) -> bool {
        match (self, other) {
            (Self::Borrowed(a), SelectionSource::Borrowed(b)) => std::ptr::eq(*a, *b),
            (Self::Url(a), SelectionSource::Url(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

const SEEK_BLOCK_FRAMES: usize = 48;
const SEEK_BLOCK_SAMPLES: usize = 2 * SEEK_BLOCK_FRAMES;

/// Two complete stereo blocks privately decoded from one exact selection.
/// It cannot change the output or allocate an epoch. The stream owner checks
/// the old binding and performs the serialized authority and output commit.
pub(crate) struct SeekPreroll<'a> {
    basis: WaveSelection<'a>,
    frame: u64,
    blocks: [[f32; SEEK_BLOCK_SAMPLES]; 2],
}

impl<'a> SeekPreroll<'a> {
    pub(crate) fn matches(&self, live: &WaveSelection<'_>) -> bool {
        self.basis.source.same(&live.source)
            && self.basis.epoch == live.epoch
            && self.basis.max_frames == live.max_frames
    }

    pub(crate) fn frame(&self) -> u64 {
        self.frame
    }

    /// Call only after checking the live basis and committing its new epoch.
    pub(crate) fn into_parts(
        self,
        epoch: ContentEpoch,
    ) -> (WaveSelection<'a>, [[f32; SEEK_BLOCK_SAMPLES]; 2]) {
        let selection = WaveSelection {
            epoch,
            ..self.basis
        };
        (selection, self.blocks)
    }
}

impl<'a> WaveSelection<'a> {
    pub(crate) fn is_sealed_local(&self) -> bool {
        matches!(&self.source, SelectionSource::Borrowed(wave) if wave.is_sealed())
    }

    pub(crate) fn check_seek(&self, frame: u64) -> Result<u64, Error> {
        if !self.is_sealed_local() {
            return Err(Error::Unsupported);
        }
        check_two_blocks(self.source.wave(), frame)
    }

    pub(crate) fn stage_url_switch(
        &self,
        candidate: std::sync::Arc<RetainedUrlWave>,
        frame: u64,
        cancel: &AtomicBool,
        live: impl FnMut() -> bool,
    ) -> Result<UrlSwitchPreroll<'a>, Error> {
        if !self.is_sealed_local() {
            return Err(Error::Unsupported);
        }
        let blocks = stage_two_blocks(&candidate.wave, self.max_frames, frame, cancel, live)?;
        Ok(UrlSwitchPreroll {
            basis: self.bound_clone(),
            candidate,
            frame,
            blocks,
        })
    }
}

/// Proof of two exact decoded blocks from B and the old selection against
/// which B was prepared. The owner checks independent authority and the
/// canonical entry; source identity alone does not grant a cutover.
pub(crate) struct UrlSwitchPreroll<'a> {
    basis: WaveSelection<'a>,
    candidate: std::sync::Arc<RetainedUrlWave>,
    frame: u64,
    blocks: [[f32; SEEK_BLOCK_SAMPLES]; 2],
}

impl<'a> UrlSwitchPreroll<'a> {
    pub(crate) fn matches_old(&self, live: &WaveSelection<'_>) -> bool {
        self.basis.source.same(&live.source)
            && self.basis.epoch == live.epoch
            && self.basis.max_frames == live.max_frames
    }

    pub(crate) fn frame(&self) -> u64 {
        self.frame
    }

    /// Only the existing physical owner may install this after its live
    /// source, authority, deadline and output-fence checks.
    pub(crate) fn into_parts(
        self,
        epoch: ContentEpoch,
    ) -> (WaveSelection<'a>, [[f32; SEEK_BLOCK_SAMPLES]; 2]) {
        (
            WaveSelection {
                source: SelectionSource::Url(self.candidate),
                epoch,
                max_frames: self.basis.max_frames,
            },
            self.blocks,
        )
    }
}

fn check_two_blocks(wave: &LocalWave, frame: u64) -> Result<u64, Error> {
    if wave.channels() != 2 || wave.sample_rate().get() != 48_000 {
        return Err(Error::DomainMismatch);
    }
    let second = frame
        .checked_add(SEEK_BLOCK_FRAMES as u64)
        .ok_or(Error::InvalidPosition)?;
    if second
        .checked_add(SEEK_BLOCK_FRAMES as u64)
        .is_none_or(|end| end > wave.frames())
    {
        return Err(Error::InvalidPosition);
    }
    Ok(second)
}

impl<'a> WaveSelection<'a> {
    /// Stage off render, from this exact sealed source, without issuing PCM
    /// to the output. The flag is cooperative, not an authority fence.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn stage_seek(
        &self,
        frame: u64,
        cancel: &AtomicBool,
    ) -> Result<SeekPreroll<'a>, Error> {
        self.stage_seek_while(frame, cancel, || true)
    }

    pub(crate) fn stage_seek_while(
        &self,
        frame: u64,
        cancel: &AtomicBool,
        eligible: impl Fn() -> bool,
    ) -> Result<SeekPreroll<'a>, Error> {
        self.check_seek(frame)?;
        let blocks =
            stage_two_blocks(self.source.wave(), self.max_frames, frame, cancel, eligible)?;
        Ok(SeekPreroll {
            basis: self.bound_clone(),
            frame,
            blocks,
        })
    }
}

fn stage_two_blocks(
    wave: &LocalWave,
    max_frames: usize,
    frame: u64,
    cancel: &AtomicBool,
    mut eligible: impl FnMut() -> bool,
) -> Result<[[f32; SEEK_BLOCK_SAMPLES]; 2], Error> {
    let second = check_two_blocks(wave, frame)?;
    let mut blocks = [[0.0; SEEK_BLOCK_SAMPLES]; 2];
    for (at, block) in [frame, second].into_iter().zip(&mut blocks) {
        if !eligible() {
            return Err(Error::Cancelled);
        }
        let samples = wave.decode(at, max_frames, block, Some(cancel))?;
        if samples.len() != SEEK_BLOCK_SAMPLES {
            return Err(Error::NoPreroll);
        }
    }
    if cancel.load(Ordering::Acquire) || !eligible() {
        return Err(Error::Cancelled);
    }
    Ok(blocks)
}

impl WaveSelection<'_> {
    pub(crate) fn epoch(&self) -> ContentEpoch {
        self.epoch
    }

    pub(crate) fn bound_clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            epoch: self.epoch,
            max_frames: self.max_frames,
        }
    }
    pub(crate) fn read_cancellable<'a>(
        &self,
        frame: u64,
        dst: &'a mut [f32],
        cancel: &AtomicBool,
    ) -> Result<Option<Input<'a>>, Error> {
        let samples = self
            .source
            .wave()
            .decode(frame, self.max_frames, dst, Some(cancel))?;
        Ok((!samples.is_empty()).then_some(Input {
            epoch: self.epoch,
            start_frame: frame,
            samples,
        }))
    }

    /// Decode at an exact source frame into caller-owned interleaved PCM. No
    /// shared seek cursor: workers can read independently. `None` signals EOF;
    /// a short final block has exactly the remaining frames. On error or EOF
    /// the destination is unchanged. Fill any programme gap with separate silence.
    pub fn read<'a>(&self, frame: u64, dst: &'a mut [f32]) -> Result<Option<Input<'a>>, Error> {
        let samples = self
            .source
            .wave()
            .decode(frame, self.max_frames, dst, None)?;
        Ok((!samples.is_empty()).then_some(Input {
            epoch: self.epoch,
            start_frame: frame,
            samples,
        }))
    }
}

impl LocalWave {
    fn decode<'a>(
        &self,
        frame: u64,
        max_frames: usize,
        dst: &'a mut [f32],
        cancel: Option<&AtomicBool>,
    ) -> Result<&'a [f32], Error> {
        let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Acquire));
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let channels = self.channels();
        let requested = dst.len() / channels;
        if requested == 0
            || requested > max_frames.min(MAX_READ_FRAMES)
            || requested * channels != dst.len()
        {
            return Err(Error::InvalidBlock);
        }
        let remaining = self
            .frames
            .checked_sub(frame)
            .ok_or(Error::InvalidPosition)?;
        let frames = remaining.min(requested as u64) as usize;
        if frames == 0 {
            return Ok(&[]);
        }
        let align = self.format.align();
        let mut bytes = [0; MAX_READ_FRAMES * MAX_CHANNELS * SAMPLE_BYTES];
        let pcm = &mut bytes[..frames * align];
        // The parsed data extent bounds frame*align and each read inside RIFF.
        self.backing
            .read_exact_at(self.data_offset + frame * align as u64, pcm)?;
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let samples = &mut dst[..frames * channels];
        let (pairs, _) = pcm.as_chunks::<SAMPLE_BYTES>();
        for (sample, &pair) in samples.iter_mut().zip(pairs) {
            *sample = f32::from(i16::from_le_bytes(pair)) * (1.0 / 32768.0);
        }
        Ok(samples)
    }
}

fn u32_at_4(bytes: &[u8]) -> u64 {
    u64::from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
}

fn read_file_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<(), Error> {
    let mut retries = MAX_INTERRUPTS;
    while !buf.is_empty() {
        match file.read_at(buf, offset) {
            Ok(0) => return Err(Error::Truncated),
            Ok(n) => {
                offset += n as u64;
                buf = &mut buf[n..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted && retries > 0 => retries -= 1,
            Err(_) => return Err(Error::Io),
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "file_source/tests.rs"]
mod tests;
