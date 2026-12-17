use cassist_engine::{
    file_source::{Error, LocalWave, MAX_READ_FRAMES},
    Config, Error as ProgrammeError, Programme,
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    num::{NonZeroU32, NonZeroUsize},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    file: File,
    path: PathBuf,
}

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-wave-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        writer.write_all(bytes).unwrap();
        let file = File::open(&path).unwrap();
        Self { file, path }
    }

    fn open(&self) -> Result<LocalWave, Error> {
        LocalWave::from_authorized_file(self.file.try_clone().unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    out.extend(id);
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    if !payload.len().is_multiple_of(2) {
        out.push(0);
    }
}

fn format(out: &mut Vec<u8>, channels: u16) {
    let align = channels * 2;
    let mut fmt = vec![];
    fmt.extend(1u16.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(48_000u32.to_le_bytes());
    fmt.extend((48_000 * u32::from(align)).to_le_bytes());
    fmt.extend(align.to_le_bytes());
    fmt.extend(16u16.to_le_bytes());
    chunk(out, b"fmt ", &fmt);
}

fn riff(chunks: Vec<u8>) -> Vec<u8> {
    let mut wave = b"RIFF".to_vec();
    wave.extend((4 + chunks.len() as u32).to_le_bytes());
    wave.extend(b"WAVE");
    wave.extend(chunks);
    wave
}

fn wave(channels: u16, pcm: &[i16]) -> Vec<u8> {
    let mut chunks = vec![];
    format(&mut chunks, channels);
    chunk(&mut chunks, b"JUNK", b"odd");
    let data: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    chunk(&mut chunks, b"data", &data);
    riff(chunks)
}

fn engine(channels: usize, max_block: usize) -> Programme {
    Programme::new(
        Config {
            sample_rate: NonZeroU32::new(48_000).unwrap(),
            channels: NonZeroUsize::new(channels).unwrap(),
            max_block_frames: NonZeroUsize::new(max_block).unwrap(),
            history_blocks: NonZeroUsize::new(8).unwrap(),
            max_receivers: NonZeroUsize::new(1).unwrap(),
        },
        100,
    )
    .unwrap()
}

#[test]
fn decoded_pcm_seeks_and_switches_without_resetting_programme_time() {
    let source = Fixture::new(&wave(2, &[-32768, 32767, -16384, 8192, 16384, 0]));
    let source = source.open().unwrap();
    assert_eq!(
        (
            source.channels(),
            source.sample_rate().get(),
            source.frames()
        ),
        (2, 48_000, 3)
    );
    let mut programme = engine(2, 2);
    let cohort = programme.arm(NonZeroUsize::new(1).unwrap()).unwrap();
    let first = source.select(&mut programme, 0).unwrap();
    let mut decoded = [9.0; 4];
    let mut output = [9.0; 4];
    let block = first.read(0, &mut decoded).unwrap().unwrap();
    assert_eq!(
        programme.render(Some(block), &mut output).unwrap(),
        100..102
    );
    assert_eq!(output, [-1.0, 32767.0 / 32768.0, -0.5, 0.25]);
    assert!(programme.checkpoint().is_none());
    programme.presented(cohort, 0, 100..102).unwrap();
    assert_eq!(programme.checkpoint().unwrap().next_source_frame, 2);

    assert_eq!(programme.render(None, &mut output).unwrap(), 102..104);
    assert_eq!(output, [0.0; 4]);
    let seek = source.select(&mut programme, 2).unwrap();
    let late = first.read(2, &mut decoded).unwrap().unwrap();
    assert_eq!(
        programme.render(Some(late), &mut output[..2]),
        Err(ProgrammeError::StaleContent)
    );
    let block = seek.read(2, &mut decoded).unwrap().unwrap();
    assert_eq!(block.samples, &[0.5, 0.0]);
    assert_eq!(
        programme.render(Some(block), &mut output[..2]).unwrap(),
        104..105
    );
    assert!(seek.read(3, &mut decoded).unwrap().is_none());
    assert_eq!(programme.render(None, &mut output[..2]).unwrap(), 105..106);
    assert_eq!(
        seek.read(4, &mut decoded).err(),
        Some(Error::InvalidPosition)
    );
    programme.presented(cohort, 0, 102..106).unwrap();
    assert_eq!(programme.checkpoint().unwrap().confirmed_frames, 1);

    let next = Fixture::new(&wave(2, &[0, -32768])).open().unwrap();
    let switched = next.select(&mut programme, 0).unwrap();
    let block = switched.read(0, &mut decoded).unwrap().unwrap();
    assert_eq!(
        programme.render(Some(block), &mut output[..2]).unwrap(),
        106..107
    );
    assert_eq!(output[..2], [0.0, -1.0]);
}

#[test]
fn reads_granted_descriptor_not_replaced_path_and_rejects_wrong_domain() {
    let original = Fixture::new(&wave(1, &[8192]));
    let replacement = Fixture::new(&wave(1, &[-8192]));
    fs::rename(&replacement.path, &original.path).unwrap();
    let source = original.open().unwrap();
    assert_eq!(
        source.select(&mut engine(2, 1), 0).err(),
        Some(Error::DomainMismatch)
    );
    let mut programme = engine(1, 1);
    assert_eq!(
        source.select(&mut programme, 2).err(),
        Some(Error::InvalidPosition)
    );
    let selected = source.select(&mut programme, 0).unwrap();
    let mut decoded = [0.0];
    assert_eq!(
        selected.read(0, &mut decoded).unwrap().unwrap().samples,
        &[0.25]
    );
    let directory = File::open(std::env::temp_dir()).unwrap();
    assert_eq!(
        LocalWave::from_authorized_file(directory).err(),
        Some(Error::NotRegularFile)
    );
}

#[test]
fn over_limit_work_fails_before_decode() {
    let source = Fixture::new(&wave(1, &vec![42; MAX_READ_FRAMES + 1]))
        .open()
        .unwrap();
    let selected = source
        .select(&mut engine(1, MAX_READ_FRAMES + 1), 0)
        .unwrap();
    let mut decoded = vec![9.0; MAX_READ_FRAMES + 1];
    assert_eq!(
        selected.read(0, &mut decoded).err(),
        Some(Error::InvalidBlock)
    );
    assert!(decoded.iter().all(|&s| s == 9.0));
    assert_eq!(
        selected
            .read(0, &mut decoded[..MAX_READ_FRAMES])
            .unwrap()
            .unwrap()
            .samples
            .len(),
        MAX_READ_FRAMES
    );
    let narrow = source.select(&mut engine(1, 1), 0).unwrap();
    assert_eq!(
        narrow.read(0, &mut decoded[..2]).err(),
        Some(Error::InvalidBlock)
    );

    let mut chunks = vec![];
    format(&mut chunks, 1);
    for _ in 0..1024 {
        chunk(&mut chunks, b"JUNK", b"");
    }
    chunk(&mut chunks, b"data", b"");
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::ChunkLimit)
    );
}

#[test]
fn rejects_malformed_unsupported_and_truncated_wave() {
    let base = wave(2, &[1, 2]);
    for len in 0..base.len() {
        assert_eq!(
            Fixture::new(&base[..len]).open().err(),
            Some(Error::Truncated)
        );
    }
    for (offset, byte, reason) in [
        (0, b'X', Error::Unsupported),
        (8, b'X', Error::Unsupported),
        (20, 3, Error::Unsupported), // codec tag
        (24, 0, Error::Malformed),   // sample rate contradicts byte rate
        (28, 1, Error::Malformed),   // byte rate
        (32, 2, Error::Malformed),   // alignment
        (34, 24, Error::Unsupported),
        (52, 3, Error::Malformed), // data ends in a partial frame
        (53, 1, Error::Malformed), // chunk exceeds RIFF bounds
    ] {
        let mut bad = base.clone();
        bad[offset] = byte;
        assert_eq!(
            Fixture::new(&bad).open().err(),
            Some(reason),
            "offset {offset}"
        );
    }
    let mut chunks = vec![];
    chunk(&mut chunks, b"data", b"");
    format(&mut chunks, 1);
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::Malformed)
    );

    let mut chunks = vec![];
    format(&mut chunks, 1);
    chunk(&mut chunks, b"data", b"");
    chunk(&mut chunks, b"data", b"");
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::Malformed)
    );

    let mut chunks = vec![];
    format(&mut chunks, 1);
    chunk(&mut chunks, b"JUNK", b"odd");
    chunks.pop(); // missing pad byte, but RIFF length matches the file
    assert_eq!(
        Fixture::new(&riff(chunks)).open().err(),
        Some(Error::Malformed)
    );
}

#[test]
fn short_read_does_not_publish_partial_samples_or_private_file_details() {
    let fixture = Fixture::new(&wave(1, &[1, 2, 3]));
    let source = fixture.open().unwrap();
    let selected = source.select(&mut engine(1, 3), 0).unwrap();
    let length = fixture.file.metadata().unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(&fixture.path)
        .unwrap()
        .set_len(length - 1)
        .unwrap();
    let mut decoded = [9.0; 3];
    let error = selected.read(0, &mut decoded).err().unwrap();
    assert_eq!(error, Error::Truncated);
    assert_eq!(decoded, [9.0; 3]);
    assert_eq!(format!("{error:?}"), "Truncated");
}
