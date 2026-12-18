//! Engine-local RIFF/WAVE ingestion from an already-authorized file descriptor.
//!
//! Opening/decoding can block: keep `from_authorized_file` and `read` on the
//! ingest side of the render boundary. The renderer only consumes decoded PCM.

use crate::{
    session::{output::SessionOutput, SessionId},
    ContentEpoch, Input, Programme,
};
use std::{fmt, fs::File, io, num::NonZeroU32, os::unix::fs::FileExt};

pub const MAX_READ_FRAMES: usize = 4096;
const MAX_CHANNELS: usize = 2;
const SAMPLE_BYTES: usize = 2;
const MAX_CHUNKS: usize = 1024;
const MAX_INTERRUPTS: usize = 4;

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
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for Error {}

/// Engine-owned handle to one regular PCM WAVE file. Not a path, control token
/// or external identifier. Drop it to release the descriptor.
pub struct LocalWave {
    file: File,
    format: Format,
    data_offset: u64,
    frames: u64,
}

struct Format {
    channels: usize,
    rate: NonZeroU32,
}

impl Format {
    fn align(&self) -> usize {
        self.channels * SAMPLE_BYTES
    }

    fn parse(file: &File, offset: u64, size: u64) -> Result<Self, Error> {
        if size < 16 {
            return Err(Error::Malformed);
        }
        let mut bytes = [0; 18];
        read_exact_at(file, offset, &mut bytes[..16])?;
        if u16::from_le_bytes([bytes[0], bytes[1]]) != 1
            || u16::from_le_bytes([bytes[14], bytes[15]]) != 16
        {
            return Err(Error::Unsupported);
        }
        match size {
            16 => (),
            18 => {
                read_exact_at(file, offset + 16, &mut bytes[16..])?;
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
    /// Takes ownership of a readable descriptor that trusted engine code has
    /// already authorized for this session. This does not authenticate a caller
    /// or open, reopen or authorize any path. The grantor must control how it
    /// opens the descriptor and guarantee a local file with stable contents.
    pub fn from_authorized_file(file: File) -> Result<Self, Error> {
        let metadata = file.metadata().map_err(|_| Error::Io)?;
        if !metadata.is_file() {
            return Err(Error::NotRegularFile);
        }
        let mut header = [0; 12];
        read_exact_at(&file, 0, &mut header)?;
        if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
            return Err(Error::Unsupported);
        }
        let end = 8 + u32_at_4(&header);
        if end > metadata.len() {
            return Err(Error::Truncated);
        }
        if end < 12 || end != metadata.len() {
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
            read_exact_at(&file, offset, &mut chunk)?;
            let size = u32_at_4(&chunk);
            let payload = offset + 8;
            // All terms fit even when both RIFF and chunk sizes are u32::MAX.
            offset = payload + size + size % 2;
            if offset > end {
                return Err(Error::Malformed);
            }
            match &chunk[..4] {
                b"fmt " if format.is_none() => {
                    format = Some(Format::parse(&file, payload, size)?);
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
            file,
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
            source: self,
            epoch,
            max_frames: MAX_READ_FRAMES.min(max_frames),
        }
    }

    /// Validate a source already authorized by the local grantor for this
    /// output. No I/O or mutation. The returned preparation does not permit
    /// decode or authorize another owner, output, or content epoch.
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

/// Exact descriptor and frame prepared for one live output selection. Drop it
/// to cancel before commit. It borrows the descriptor and holds no PCM.
#[must_use = "a prepared source changes nothing until committed"]
pub struct PreparedWave<'a> {
    source: &'a LocalWave,
    owner: SessionId,
    previous: Option<ContentEpoch>,
    frame: u64,
    max_frames: usize,
}

impl<'a> PreparedWave<'a> {
    /// Commit at a render boundary after the trusted owner rechecks authority.
    /// A stopped/replaced output or intervening selection cannot be overwritten.
    /// No reads, allocations or changes to the programme clock or endpoints.
    pub fn commit(self, output: &mut SessionOutput) -> Result<WaveSelection<'a>, Error> {
        let (_, current) = output.selection_basis(self.owner).map_err(Error::Output)?;
        if current != self.previous {
            return Err(Error::StalePreparation);
        }
        let epoch = output
            .select(self.owner, self.frame)
            .map_err(Error::Output)?;
        Ok(self.source.bind(epoch, self.max_frames))
    }
}

/// Binds reads from one descriptor to the content epoch created at selection.
/// Old in-flight reads retain the old epoch so the renderer will reject them.
pub struct WaveSelection<'a> {
    source: &'a LocalWave,
    epoch: ContentEpoch,
    max_frames: usize,
}

impl WaveSelection<'_> {
    /// Decode at an exact source frame into caller-owned interleaved PCM. No
    /// shared seek cursor: workers can read independently. `None` signals EOF;
    /// a short final block has exactly the remaining frames. On error or EOF
    /// the destination is unchanged. Fill any programme gap with separate silence.
    pub fn read<'a>(&self, frame: u64, dst: &'a mut [f32]) -> Result<Option<Input<'a>>, Error> {
        let source = self.source;
        let channels = source.channels();
        let requested = dst.len() / channels;
        if requested == 0 || requested > self.max_frames || requested * channels != dst.len() {
            return Err(Error::InvalidBlock);
        }
        let remaining = source
            .frames
            .checked_sub(frame)
            .ok_or(Error::InvalidPosition)?;
        let frames = remaining.min(requested as u64) as usize;
        if frames == 0 {
            return Ok(None);
        }
        let align = source.format.align();
        let mut bytes = [0; MAX_READ_FRAMES * MAX_CHANNELS * SAMPLE_BYTES];
        let pcm = &mut bytes[..frames * align];
        // The parsed data extent bounds frame*align and each read inside RIFF.
        read_exact_at(&source.file, source.data_offset + frame * align as u64, pcm)?;
        let samples = &mut dst[..frames * channels];
        let (pairs, _) = pcm.as_chunks::<SAMPLE_BYTES>();
        for (sample, &pair) in samples.iter_mut().zip(pairs) {
            *sample = f32::from(i16::from_le_bytes(pair)) * (1.0 / 32768.0);
        }
        Ok(Some(Input {
            epoch: self.epoch,
            start_frame: frame,
            samples,
        }))
    }
}

fn u32_at_4(bytes: &[u8]) -> u64 {
    u64::from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
}

fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<(), Error> {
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
