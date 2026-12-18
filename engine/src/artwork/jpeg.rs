//! Restrict the input envelope before calling the upstream JPEG codec.
use super::{thumbnail, Error, MAX_AXIS, MAX_DECODED, MAX_ENCODED};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::{errors::DecodeErrors, JpegDecoder};

fn word(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// Only TIFF IFD0 Orientation, no decoding of thumbnails or following pointers.
fn orientation(data: &[u8]) -> Option<u8> {
    let little = match data.get(..4)? {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return None,
    };
    let u16_at = |i: usize| {
        let b = data.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |i: usize| {
        let b = data.get(i..i.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let base = usize::try_from(u32_at(4)?).ok()?;
    if base < 8 {
        return None;
    }
    let count = usize::from(u16_at(base)?);
    if count > 512 {
        return None;
    }
    let start = base.checked_add(2)?;
    let end = start.checked_add(count * 12)?;
    u32_at(end)?; // next IFD pointer (intentionally not followed)
    let mut found = None;
    for i in (start..end).step_by(12) {
        if u16_at(i)? != 0x112 {
            continue;
        }
        let v = u16_at(i + 8)?;
        if found.is_some() || u16_at(i + 2)? != 3 || u32_at(i + 4)? != 1 || !(1..=8).contains(&v) {
            return None;
        }
        found = Some(v as u8);
    }
    Some(found.unwrap_or(1))
}

struct Envelope {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    orientation: u8,
}

fn envelope(bytes: &[u8], cancel: &impl Fn() -> bool) -> Result<Envelope, Error> {
    if bytes.len() > MAX_ENCODED || !bytes.starts_with(b"\xff\xd8") {
        return Err(Error::NotFound);
    }
    let mut retained = Vec::with_capacity(bytes.len());
    retained.extend_from_slice(&bytes[..2]);
    let (mut at, mut frame, mut exif, mut adobe, mut restart) = (2, None, None, None, None);
    for _ in 0..128 {
        if cancel() {
            return Err(Error::Unavailable);
        }
        let start = at;
        let head = bytes.get(at..at + 4).ok_or(Error::NotFound)?;
        if head[0] != 0xff {
            return Err(Error::NotFound);
        }
        let marker = head[1];
        let len = usize::from(word(&head[2..]));
        let data_at = at + 4;
        at = at + 2 + len;
        let payload = bytes.get(data_at..at).ok_or(Error::NotFound)?;
        match marker {
            0xc0 if frame.is_none() => {
                if payload.len() < 6 || payload[0] != 8 {
                    return Err(Error::NotFound);
                }
                let h = u32::from(word(&payload[1..]));
                let w = u32::from(word(&payload[3..]));
                let n = usize::from(payload[5]);
                if !(1..=MAX_AXIS).contains(&w)
                    || !(1..=MAX_AXIS).contains(&h)
                    || !matches!(n, 1 | 3)
                    || payload.len() != 6 + 3 * n
                {
                    return Err(Error::NotFound);
                }
                let mut ids = [0; 3];
                for (i, c) in payload[6..].as_chunks::<3>().0.iter().enumerate() {
                    if ids[..i].contains(&c[0])
                        || c[2] >= 4
                        || if n == 1 || i > 0 {
                            c[1] != 0x11
                        } else {
                            !matches!(c[1], 0x11 | 0x12 | 0x21 | 0x22)
                        }
                    {
                        return Err(Error::NotFound);
                    }
                    ids[i] = c[0];
                }
                frame = Some((w, h, n, ids));
            }
            0xc4 | 0xdb => (), // Huffman and quantization tables: semantics checked by codec
            0xdd if payload.len() == 2 && restart.is_none() => restart = Some(word(payload)),
            0xe1 if payload.starts_with(b"Exif\0\0") => {
                if exif.is_some() {
                    return Err(Error::NotFound);
                }
                exif = Some(orientation(&payload[6..]).ok_or(Error::NotFound)?);
                continue;
            }
            0xe2 if payload.starts_with(b"MPF\0") => return Err(Error::NotFound),
            0xee if payload.starts_with(b"Adobe") => {
                if adobe.is_some() || payload.len() != 12 || payload[11] > 1 {
                    return Err(Error::NotFound);
                }
                adobe = Some(payload[11]); // preserve only this small color-semantics marker
            }
            0xe0..=0xef | 0xfe => continue, // no untrusted metadata reaches codec
            0xda => {
                let (width, height, n, ids) = frame.ok_or(Error::NotFound)?;
                if payload.len() != 4 + 2 * n
                    || usize::from(payload[0]) != n
                    || payload[1 + 2 * n..] != [0, 63, 0]
                    || payload[1..1 + 2 * n]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(ids)
                        .any(|(c, id)| c[0] != id || c[1] & 0xcc != 0)
                    || adobe.is_some_and(|a| n != 3 || a == 0 && ids != *b"RGB")
                {
                    return Err(Error::NotFound);
                }
                entropy(&bytes[at..], restart.is_some_and(|n| n > 0), cancel)?;
                retained.extend_from_slice(&bytes[start..]);
                return Ok(Envelope {
                    bytes: retained,
                    width,
                    height,
                    orientation: exif.unwrap_or(1),
                });
            }
            _ => return Err(Error::NotFound),
        }
        retained.extend_from_slice(&bytes[start..at]);
    }
    Err(Error::NotFound)
}

fn entropy(bytes: &[u8], restart: bool, cancel: &impl Fn() -> bool) -> Result<(), Error> {
    let (mut at, mut next_check, mut next_rst) = (0, 0, 0xd0);
    let mut poll = |at| {
        if at >= next_check {
            next_check = at + 4096;
            if cancel() {
                return Err(Error::Unavailable);
            }
        }
        Ok(())
    };
    while at < bytes.len() {
        poll(at)?;
        if bytes[at] != 0xff {
            at += 1;
            continue;
        }
        let ff = at;
        at += 1;
        while bytes.get(at) == Some(&0xff) {
            poll(at)?;
            at += 1;
        }
        match bytes.get(at).copied() {
            Some(0) if at == ff + 1 => (),
            Some(0xd9) if ff > 0 && at + 1 == bytes.len() => return Ok(()),
            Some(v) if restart && v == next_rst => next_rst = 0xd0 + ((v - 0xd0 + 1) & 7),
            _ => return Err(Error::NotFound),
        }
        at += 1;
    }
    Err(Error::NotFound)
}

pub(super) fn normalize(
    bytes: Vec<u8>,
    cancel: impl Fn() -> bool + Send + Sync + Clone + 'static,
) -> Result<Vec<u8>, Error> {
    let image = envelope(&bytes, &cancel)?;
    drop(bytes);
    let opts = DecoderOptions::new_fast()
        .set_use_unsafe(false)
        .set_strict_mode(true)
        .set_max_width(MAX_AXIS as usize)
        .set_max_height(MAX_AXIS as usize)
        .jpeg_set_max_scans(1)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(image.bytes.as_slice()), opts);
    decoder.set_cancel(cancel.clone());
    decoder.set_cancel_interval(1);
    let error = |e| {
        if matches!(e, DecodeErrors::Cancelled) {
            Error::Unavailable
        } else {
            Error::NotFound
        }
    };
    decoder.decode_headers().map_err(error)?;
    if decoder.dimensions() != Some((image.width as usize, image.height as usize)) {
        return Err(Error::NotFound);
    }
    let size = (image.width * image.height * 3) as usize;
    if size > MAX_DECODED || decoder.output_buffer_size() != Some(size) {
        return Err(Error::NotFound);
    }
    let mut pixels = vec![0; size];
    decoder.decode_into(&mut pixels).map_err(error)?;
    if decoder.decoded_output_bytes() != Some(size) {
        return Err(Error::NotFound);
    }
    drop(decoder);
    drop(image.bytes);
    if cancel() {
        return Err(Error::Unavailable);
    }
    thumbnail(
        &pixels,
        image.width,
        image.height,
        png::ColorType::Rgb,
        image.orientation,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Cursor,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };

    const COLOR: &[u8] = include_bytes!("fixtures/color.jpg");
    const GRAY: &[u8] = include_bytes!("fixtures/gray.jpg");
    const FULL: &[u8] = include_bytes!("fixtures/full.jpg");

    fn with_app(input: &[u8], marker: u8, data: &[u8]) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8, 0xff, marker];
        out.extend_from_slice(&u16::try_from(data.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&input[2..]);
        out
    }

    fn with_orientation(input: &[u8], code: u8) -> Vec<u8> {
        let mut tiff =
            *b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
        tiff[24] = code;
        with_app(input, 0xe1, &tiff)
    }

    fn pixels(input: Vec<u8>) -> (u32, u32, Vec<u8>) {
        let png = normalize(input, || false).unwrap();
        let mut reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut out).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        (info.width, info.height, out)
    }

    #[test]
    fn orientation_all_transforms_and_metadata_stripping() {
        let (w, h, base) = pixels(COLOR.to_vec());
        let at = |x, y| &base[((y * w + x) * 3) as usize..][..3];
        let names = [at(0, 0), at(w - 1, 0), at(0, h - 1), at(w - 1, h - 1)];
        for (i, indices) in [
            [0, 1, 2, 3],
            [1, 0, 3, 2],
            [3, 2, 1, 0],
            [2, 3, 0, 1],
            [0, 2, 1, 3],
            [2, 0, 3, 1],
            [3, 1, 2, 0],
            [1, 3, 0, 2],
        ]
        .iter()
        .enumerate()
        {
            let (ow, oh, data) = pixels(with_orientation(COLOR, i as u8 + 1));
            assert_eq!((ow, oh), if i < 4 { (w, h) } else { (h, w) });
            for ((x, y), idx) in [(0, 0), (ow - 1, 0), (0, oh - 1), (ow - 1, oh - 1)]
                .into_iter()
                .zip(indices)
            {
                assert_eq!(&data[((y * ow + x) * 3) as usize..][..3], names[*idx]);
            }
        }
        assert_eq!(
            pixels(with_app(COLOR, 0xe2, b"ICC_PROFILE\0not parsed")).2,
            base
        );
        let (w, h, gray) = pixels(GRAY.to_vec());
        assert_eq!((w, h), (24, 16));
        assert!(gray
            .as_chunks::<3>()
            .0
            .iter()
            .all(|rgb| rgb[0] == rgb[1] && rgb[1] == rgb[2]));
    }

    #[test]
    fn rejects_bombs_extra_scans_and_malformed_orientation() {
        let frame = COLOR.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        let scan = COLOR.windows(2).position(|w| w == [0xff, 0xda]).unwrap();
        let mut oversized = COLOR.to_vec();
        oversized[frame + 5..frame + 7].copy_from_slice(&1025u16.to_be_bytes());
        let mut progressive = COLOR.to_vec();
        progressive[frame + 1] = 0xc2;
        let mut truncated = COLOR[..scan + 16].to_vec();
        truncated.extend_from_slice(b"\xff\xd9");
        for bad in [
            oversized,
            progressive,
            truncated,
            with_app(COLOR, 0xe2, b"MPF\0"),
            with_orientation(COLOR, 9),
            with_orientation(&with_orientation(COLOR, 2), 1),
            [COLOR, b"\0"].concat(),
        ] {
            assert_eq!(normalize(bad, || false).err(), Some(Error::NotFound));
        }
    }

    #[test]
    fn decoder_cancels_after_framing() {
        let checks = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&checks);
        drop(
            envelope(FULL, &move || {
                count.fetch_add(1, Ordering::Relaxed);
                false
            })
            .unwrap(),
        );
        let framing_checks = checks.swap(0, Ordering::Relaxed);
        assert_eq!(
            normalize(FULL.to_vec(), move || checks
                .fetch_add(1, Ordering::Relaxed)
                > framing_checks + 15)
            .err(),
            Some(Error::Unavailable)
        );
    }

    #[test]
    #[ignore = "synthetic release-profile cost probe"]
    fn jpeg_full_axis_cost_probe() {
        let mut samples = Vec::new();
        let mut output = 0;
        for _ in 0..30 {
            let bytes = FULL.to_vec();
            let start = std::time::Instant::now();
            output = normalize(bytes, || false).unwrap().len();
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        eprintln!(
            "JPEG 1024x1024: {} B input, {output} B output, median {:?}, max {:?}",
            FULL.len(),
            samples[15],
            samples[29]
        );
    }
}
