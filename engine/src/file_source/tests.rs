use super::*;
use std::{fs::OpenOptions, io::Write, path::PathBuf};

// Make the fixture once at its final size. The decoder takes ownership without
// copying it; JUNK can exercise the byte cap independently of the PCM cap.
fn wave(channels: u16, rate: u32, frames: usize, junk: usize) -> Box<[u8]> {
    assert!(junk.is_multiple_of(2));
    let align = channels * 2;
    let audio = frames * usize::from(align);
    let mut bytes = vec![0; 52 + junk + audio].into_boxed_slice();
    let riff = (bytes.len() - 8) as u32;
    bytes[..4].copy_from_slice(b"RIFF");
    bytes[4..8].copy_from_slice(&riff.to_le_bytes());
    bytes[8..16].copy_from_slice(b"WAVEfmt ");
    bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
    bytes[20..22].copy_from_slice(&1u16.to_le_bytes());
    bytes[22..24].copy_from_slice(&channels.to_le_bytes());
    bytes[24..28].copy_from_slice(&rate.to_le_bytes());
    bytes[28..32].copy_from_slice(&(rate * u32::from(align)).to_le_bytes());
    bytes[32..34].copy_from_slice(&align.to_le_bytes());
    bytes[34..36].copy_from_slice(&16u16.to_le_bytes());
    bytes[36..40].copy_from_slice(b"JUNK");
    bytes[40..44].copy_from_slice(&(junk as u32).to_le_bytes());
    let data = 44 + junk;
    bytes[data..data + 4].copy_from_slice(b"data");
    bytes[data + 4..data + 8].copy_from_slice(&(audio as u32).to_le_bytes());
    bytes
}

struct Fixture(PathBuf);

impl Fixture {
    fn file(bytes: &[u8]) -> (Self, File) {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-backing-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let fixture = Self(path);
        file.write_all(bytes).unwrap();
        (fixture, file)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn sealed_intake_checks_mode_every_required_seal_and_complete_extent() {
    use nix::{
        fcntl::{fcntl, FcntlArg, OFlag, SealFlag},
        sys::memfd::{memfd_create, MFdFlags},
    };
    use std::{num::NonZeroU64, os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};

    const LIMIT: u64 = 128 * 1024 * 1024;
    let required = SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK;
    let cap = |bytes| NonZeroU64::new(bytes).unwrap();
    let small = wave(2, 48_000, 2, 0);
    let make = |bytes: &[u8], len, seals| {
        let mut file = File::from(
            memfd_create(
                "synthetic",
                MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
            )
            .unwrap(),
        );
        file.write_all(bytes).unwrap();
        file.set_len(len).unwrap();
        fcntl(&file, FcntlArg::F_ADD_SEALS(seals)).unwrap();
        file
    };
    let open = |file: &File, flags: OFlag| {
        OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits())
            .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .unwrap()
    };
    let size = small.len() as u64;
    let file = make(&small, size, required);
    for denied in [open(&file, OFlag::O_PATH), file.try_clone().unwrap()] {
        assert_eq!(
            SealedLocalWave::from_file(denied, cap(LIMIT)).err(),
            Some(Error::Unsupported)
        );
    }
    for missing in [
        SealFlag::F_SEAL_WRITE,
        SealFlag::F_SEAL_GROW,
        SealFlag::F_SEAL_SHRINK,
    ] {
        let mut seals = required - missing;
        if missing == SealFlag::F_SEAL_WRITE {
            seals |= SealFlag::F_SEAL_FUTURE_WRITE;
        }
        let unsealed = make(&small, size, seals);
        assert_eq!(
            SealedLocalWave::from_file(open(&unsealed, OFlag::empty()), cap(LIMIT)).err(),
            Some(Error::Unsupported)
        );
    }
    let (_fixture, ordinary) = Fixture::file(&small);
    assert!(SealedLocalWave::from_file(open(&ordinary, OFlag::empty()), cap(LIMIT)).is_err());
    let approved = SealedLocalWave::from_file(open(&file, OFlag::empty()), cap(size)).unwrap();
    assert_eq!(approved.wave().frames(), 2);
    drop(approved);
    assert_eq!(
        SealedLocalWave::from_file(open(&file, OFlag::empty()), cap(size - 1)).err(),
        Some(Error::Unsupported)
    );

    // Exact valid RIFF/data extent, sparse payload (no 128 MiB allocation).
    // The existing fixture has a zero-length JUNK chunk and 52-byte header.
    let total = LIMIT + 4;
    let mut header = small[..52].to_vec();
    header[4..8].copy_from_slice(&u32::try_from(total - 8).unwrap().to_le_bytes());
    header[48..52].copy_from_slice(&u32::try_from(total - 52).unwrap().to_le_bytes());
    let large = make(&header, total, required);
    assert_eq!(
        SealedLocalWave::from_file(open(&large, OFlag::empty()), cap(LIMIT)).err(),
        Some(Error::Unsupported)
    );
    let approved = SealedLocalWave::from_file(open(&large, OFlag::empty()), cap(total)).unwrap();
    assert_eq!(approved.wave().frames(), (total - 52) / 4);
}

#[cfg(target_os = "linux")]
#[test]
fn sealed_seek_preroll_has_two_exact_blocks_and_is_bound_to_one_selection() {
    use nix::{
        fcntl::{fcntl, FcntlArg, SealFlag},
        sys::memfd::{memfd_create, MFdFlags},
    };
    use std::{num::NonZeroU64, os::fd::AsRawFd};

    fn sealed(bytes: &[u8]) -> SealedLocalWave {
        let mut file = File::from(
            memfd_create(
                "synthetic-seek",
                MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
            )
            .unwrap(),
        );
        file.write_all(bytes).unwrap();
        let seals = SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK;
        fcntl(&file, FcntlArg::F_ADD_SEALS(seals)).unwrap();
        let reader = File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
        SealedLocalWave::from_file(reader, NonZeroU64::new(bytes.len() as u64).unwrap()).unwrap()
    }

    let mut bytes = wave(2, 48_000, 97, 0);
    for (index, frame) in bytes[52..].chunks_mut(4).enumerate() {
        let left = index as i16;
        frame[..2].copy_from_slice(&left.to_le_bytes());
        frame[2..].copy_from_slice(&(-left).to_le_bytes());
    }
    let approved = sealed(&bytes);
    let foreign = sealed(&bytes);
    let (_fixture, ordinary) = Fixture::file(&bytes);
    let ordinary = LocalWave::from_authorized_file(ordinary).unwrap();
    let memory = LocalWave::from_authorized_memory(bytes).unwrap();
    let source = approved.wave();
    assert!(source.is_sealed());
    let old = ContentEpoch(1);
    let new = ContentEpoch(2);
    let cancel = AtomicBool::new(false);
    let selection = source.bind(old, SEEK_BLOCK_FRAMES);
    for unsealed in [&ordinary, &memory] {
        assert_eq!(
            unsealed
                .bind(old, SEEK_BLOCK_FRAMES)
                .stage_seek(1, &cancel)
                .err(),
            Some(Error::Unsupported)
        );
    }
    for invalid in [2, u64::MAX] {
        assert_eq!(
            selection.stage_seek(invalid, &cancel).err(),
            Some(Error::InvalidPosition)
        );
    }
    assert_eq!(
        selection.stage_seek(1, &AtomicBool::new(true)).err(),
        Some(Error::Cancelled)
    );
    assert_eq!(
        source
            .bind(old, SEEK_BLOCK_FRAMES - 1)
            .stage_seek(1, &cancel)
            .err(),
        Some(Error::InvalidBlock)
    );
    let staged = selection.stage_seek(1, &cancel).unwrap();
    assert_eq!(staged.frame(), 1);
    assert!(staged.matches(&selection));
    assert!(!staged.matches(&source.bind(new, SEEK_BLOCK_FRAMES)));
    assert!(!staged.matches(&source.bind(old, SEEK_BLOCK_FRAMES + 1)));
    assert!(!staged.matches(&foreign.wave().bind(old, SEEK_BLOCK_FRAMES)));
    let (selected, blocks) = staged.into_parts(new);
    assert_eq!(selected.epoch, new);
    assert!(
        matches!(selected.source, SelectionSource::Borrowed(wave) if std::ptr::eq(wave, source))
    );
    for (index, pair) in blocks
        .iter()
        .flat_map(|block| block.as_chunks::<2>().0)
        .enumerate()
    {
        let left = (index + 1) as f32 / 32768.0;
        assert_eq!(*pair, [left, -left]);
    }
}

#[test]
fn memory_decode_matches_file_without_copying_the_owned_body() {
    let mut bytes = wave(2, MEMORY_RATE, 3, 8);
    bytes[60..].copy_from_slice(&[0, 128, 255, 127, 1, 0, 255, 255, 0, 64, 0, 192]);
    let (_fixture, file) = Fixture::file(&bytes);
    let pointer = bytes.as_ptr();
    let memory = LocalWave::from_authorized_memory(bytes).unwrap();
    assert!(matches!(&memory.backing, Backing::Memory(body) if body.as_ptr() == pointer));
    let file = LocalWave::from_authorized_file(file).unwrap();
    for source in [&memory, &file] {
        let mut dst = [9.0; 6];
        assert_eq!(
            source.decode(1, 3, &mut dst, None).unwrap(),
            [1.0 / 32768.0, -1.0 / 32768.0, 0.5, -0.5]
        );
        assert_eq!(dst[4..], [9.0; 2]);
        assert!(source.decode(3, 3, &mut dst, None).unwrap().is_empty());
        let cancel = AtomicBool::new(true);
        let intact = dst;
        assert_eq!(
            source.decode(0, 3, &mut dst, Some(&cancel)),
            Err(Error::Cancelled)
        );
        assert_eq!(dst, intact);
    }
}

#[test]
fn memory_caps_bytes_frames_and_rate_without_restricting_files() {
    let frames = MAX_MEMORY_FRAMES as usize;
    let junk = MAX_MEMORY_BYTES - 52 - frames * 4;
    assert_eq!(
        LocalWave::from_authorized_memory(wave(2, MEMORY_RATE, frames, junk))
            .unwrap()
            .frames(),
        MAX_MEMORY_FRAMES
    );
    for bytes in [
        wave(2, MEMORY_RATE, frames, junk + 2),
        wave(1, MEMORY_RATE, frames + 1, 0),
        wave(1, MEMORY_RATE, 0, 0),
        wave(1, 44_100, 1, 0),
    ] {
        let (_fixture, file) = Fixture::file(&bytes);
        assert!(LocalWave::from_authorized_file(file).is_ok());
        assert_eq!(
            LocalWave::from_authorized_memory(bytes).err(),
            Some(Error::Unsupported)
        );
    }
}

#[test]
fn shared_parser_rejects_trailing_and_truncated_bodies() {
    let wave = wave(1, MEMORY_RATE, 2, 0);
    for (bytes, error) in [
        (wave[..wave.len() - 1].to_vec(), Error::Truncated),
        ([wave.as_ref(), &[0]].concat(), Error::Malformed),
    ] {
        let (_fixture, file) = Fixture::file(&bytes);
        assert_eq!(LocalWave::from_authorized_file(file).err(), Some(error));
        assert_eq!(
            LocalWave::from_authorized_memory(bytes.into_boxed_slice()).err(),
            Some(error)
        );
    }
}

#[test]
#[ignore = "manual constrained release-mode decode measurement"]
fn bounded_backing_decode_cost() {
    const ITERATIONS: u32 = 20_000;
    const FRAMES: usize = 480;
    let bytes = wave(2, MEMORY_RATE, 48_000, 0);
    let (_fixture, file) = Fixture::file(&bytes);
    let file = LocalWave::from_authorized_file(file).unwrap();
    let memory = LocalWave::from_authorized_memory(bytes).unwrap();
    for (label, source) in [("file", &file), ("memory", &memory)] {
        let mut buffer = [0.0; FRAMES * 2];
        let start = std::time::Instant::now();
        for index in 0..ITERATIONS {
            let frame = u64::from(index % 100) * FRAMES as u64;
            let result = source.decode(frame, FRAMES, &mut buffer, None).unwrap();
            assert_eq!(std::hint::black_box(result).len(), FRAMES * 2);
        }
        println!(
            "{label}: {:?} per stereo block",
            start.elapsed() / ITERATIONS
        );
    }
}
