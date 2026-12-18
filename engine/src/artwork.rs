//! Engine-local, bounded artwork preparation. No renderer or public URL.

mod jpeg;

#[cfg(test)]
mod tests;

use std::{
    io::{self, Cursor, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hyper::StatusCode;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{timeout_at, Instant},
};
use url::Url;

use crate::{
    lan::ControllerId,
    url_source::{self, HttpsTrust, OriginRule, PrivateHeaders},
};

const MAX_ENCODED: usize = 1024 * 1024;
const MAX_AXIS: u32 = 1024;
const MAX_DECODED: usize = 4 * 1024 * 1024;
const MAX_OUTPUT: usize = 65536;
const THUMB_AXIS: u32 = 120;
const MAX_GRANTS: usize = 1024;
const MAX_PER_CONTROLLER: usize = 64;
const WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Unauthenticated,
    NotFound,
    Busy,
    Unavailable,
    Capacity,
}

/// This is a display reference, not proof of authority. Never an upstream ID.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ArtworkId([u8; 16]);
impl ArtworkId {
    pub fn parse(value: &str) -> Result<Self, Error> {
        let mut raw = [0; 16];
        if value.len() != 22 || URL_SAFE_NO_PAD.decode_slice(value, &mut raw).ok() != Some(16) {
            return Err(Error::NotFound);
        }
        Ok(Self(raw))
    }
    pub fn wire(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

/// Provisioned provider account. An instance pointer identifies this exact
/// immutable account configuration, never a client-supplied route or account.
pub struct Account {
    base: Url,
    rule: OriginRule,
    tls: HttpsTrust,
    headers: PrivateHeaders,
    artwork_permitted: bool,
}
impl Account {
    /// Trusted provisioning only. Rights default deny unless separately
    /// established for this account and local display use. No LAN input here.
    pub fn audiobookshelf(
        base: &str,
        rule: OriginRule,
        tls: HttpsTrust,
        headers: PrivateHeaders,
        artwork_permitted: bool,
    ) -> Result<Self, Error> {
        let url = url_source::parse_absolute(base).map_err(|_| Error::Configuration)?;
        let original_path = base
            .split_once("://")
            .and_then(|(_, host)| host.find('/').map(|i| &host[i..]))
            .unwrap_or("/");
        if url.scheme() != "https"
            || rule.destination(&url).is_none()
            || url.query().is_some()
            || url.path() != original_path
            || original_path.len() > 512
            || original_path.contains("//")
            || !original_path.trim_matches('/').split('/').all(|part| {
                part.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        {
            return Err(Error::Configuration);
        }
        Ok(Self {
            base: url,
            rule,
            tls,
            headers,
            artwork_permitted,
        })
    }

    fn endpoint(&self, item: &crate::audiobookshelf::Id) -> Url {
        let mut url = self.base.clone();
        url.set_path(&format!(
            "{}/api/items/{}/cover",
            self.base.path().trim_end_matches('/'),
            item.as_str()
        ));
        url
    }
}

/// Only a trusted provider adapter may construct this from its validated item
/// metadata. Bind to the account and controller whose ACL allowed the item.
/// The live authority callback checks this same complete binding at each use.
pub struct Binding {
    controller: ControllerId,
    account: Arc<Account>,
    item: crate::audiobookshelf::Id,
}
impl Binding {
    pub fn new(
        controller: ControllerId,
        account: Arc<Account>,
        item: crate::audiobookshelf::Id,
    ) -> Self {
        Self {
            controller,
            account,
            item,
        }
    }
    pub fn controller(&self) -> ControllerId {
        self.controller
    }
    pub fn account(&self) -> &Arc<Account> {
        &self.account
    }
    pub fn item(&self) -> &crate::audiobookshelf::Id {
        &self.item
    }
}

struct Record {
    id: ArtworkId,
    binding: Arc<Binding>,
}

/// One engine-owned service. Grants have no payload bytes. A single slot
/// covers fetch, decode and prepared response; contention fails immediately.
pub struct Service {
    records: Mutex<Vec<Record>>,
    active: Arc<Semaphore>,
}
impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}
impl Service {
    pub fn new() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            active: Arc::new(Semaphore::new(1)),
        }
    }

    /// Called only from trusted metadata projection after authorization. No
    /// new binding is created by GET artwork. Reuse an identical binding.
    pub fn register(
        &self,
        binding: Binding,
        authorize: impl FnOnce(&Binding) -> Result<(), Error>,
    ) -> Result<ArtworkId, Error> {
        if !binding.account.artwork_permitted {
            return Err(Error::NotFound);
        }
        authorize(&binding)?;
        let mut rows = self.records.lock().map_err(|_| Error::Unavailable)?;
        if let Some(existing) = rows.iter().find(|row| {
            row.binding.controller == binding.controller
                && Arc::ptr_eq(&row.binding.account, &binding.account)
                && row.binding.item == binding.item
        }) {
            return Ok(existing.id);
        }
        if rows.len() >= MAX_GRANTS
            || rows
                .iter()
                .filter(|row| row.binding.controller == binding.controller)
                .count()
                >= MAX_PER_CONTROLLER
        {
            return Err(Error::Capacity);
        }
        let mut raw = [0; 16];
        getrandom::fill(&mut raw).map_err(|_| Error::Unavailable)?;
        let id = ArtworkId(raw);
        if rows.iter().any(|row| row.id == id) {
            return Err(Error::Unavailable);
        }
        rows.push(Record {
            id,
            binding: Arc::new(binding),
        });
        Ok(id)
    }

    /// Explicit invalidation on provider configuration or ACL change. Existing
    /// prepared images no longer match a live grant. IDs are never reassigned.
    pub fn revoke(&self, id: ArtworkId) -> Result<(), Error> {
        self.records
            .lock()
            .map_err(|_| Error::Unavailable)?
            .retain(|row| row.id != id);
        Ok(())
    }

    fn lookup(&self, controller: ControllerId, id: ArtworkId) -> Result<Arc<Binding>, Error> {
        self.records
            .lock()
            .map_err(|_| Error::Unavailable)?
            .iter()
            .find(|row| row.id == id && row.binding.controller == controller)
            .map(|row| Arc::clone(&row.binding))
            .ok_or(Error::NotFound)
    }

    /// Caller authenticates before lookup. The live callback must recheck the
    /// original controller/account/item ACL and rights, not just bearer validity.
    pub async fn prepare(
        &self,
        controller: ControllerId,
        id: ArtworkId,
        authorize: impl Fn(&Binding) -> Result<(), Error>,
    ) -> Result<Prepared<'_>, Error> {
        let binding = self.lookup(controller, id)?;
        authorize(&binding)?;
        let permit = self
            .active
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let deadline = Instant::now() + WAIT;
        let account = &binding.account;
        let response = url_source::provider_artwork(
            &account.endpoint(&binding.item),
            &account.rule,
            &account.tls,
            &account.headers,
            deadline,
            MAX_ENCODED as u64,
        )
        .await;
        let current = self.lookup(controller, id)?;
        if !Arc::ptr_eq(&current, &binding) {
            return Err(Error::NotFound);
        }
        authorize(&binding)?;
        let (status, format, bytes) = response.map_err(|e| match e {
            url_source::Error::BodyLimit | url_source::Error::Response => Error::NotFound,
            _ => Error::Unavailable,
        })?;
        match status {
            StatusCode::OK => (),
            StatusCode::TOO_MANY_REQUESTS => return Err(Error::Busy),
            s if s.is_server_error() => return Err(Error::Unavailable),
            _ => return Err(Error::NotFound),
        }
        // The owned permit remains with the bounded worker even if its waiter
        // times out or is cancelled. A detached worker cannot release capacity
        // prematurely or hand bytes to a caller that abandoned the response.
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let mut worker = tokio::task::spawn_blocking(move || {
            if Instant::now() >= deadline {
                return Err(Error::Unavailable);
            }
            let png = match format {
                url_source::ArtworkFormat::Png => normalize(&bytes),
                url_source::ArtworkFormat::Jpeg => jpeg::normalize(bytes, move || {
                    stop.load(Ordering::Relaxed) || Instant::now() >= deadline
                }),
            }?;
            Ok((png, permit))
        });
        let _abort_pending = AbortOnDrop(worker.abort_handle(), cancelled);
        let decoded = timeout_at(deadline, &mut worker)
            .await
            .map_err(|_| Error::Unavailable)?
            .map_err(|_| Error::Unavailable)?;
        let current = self.lookup(controller, id)?;
        if !Arc::ptr_eq(&current, &binding) {
            return Err(Error::NotFound);
        }
        authorize(&binding)?;
        let (png, permit) = decoded?;
        Ok(Prepared {
            service: self,
            id,
            binding,
            png,
            _permit: permit,
            deadline,
        })
    }
}

struct AbortOnDrop(tokio::task::AbortHandle, Arc<AtomicBool>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.1.store(true, Ordering::Relaxed);
        self.0.abort();
    }
}

/// The only way to expose normalized bytes is the final synchronous handoff.
/// The LAN owner must authenticate, authorize and commit admitted bytes within
/// the same authority fence (no awaits). Do not enter artwork methods from
/// the callback or from code holding the LAN authority lock. Never cache bytes.
pub struct Prepared<'a> {
    service: &'a Service,
    id: ArtworkId,
    binding: Arc<Binding>,
    png: Vec<u8>,
    _permit: OwnedSemaphorePermit,
    deadline: Instant,
}
impl Prepared<'_> {
    pub fn commit<T>(
        self,
        controller: ControllerId,
        admit: impl FnOnce(&Binding, &[u8]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let rows = self
            .service
            .records
            .lock()
            .map_err(|_| Error::Unavailable)?;
        if self.binding.controller != controller
            || !rows
                .iter()
                .any(|row| row.id == self.id && Arc::ptr_eq(&row.binding, &self.binding))
        {
            return Err(Error::NotFound);
        }
        if Instant::now() >= self.deadline {
            return Err(Error::Unavailable);
        }
        admit(&self.binding, &self.png)
    }
}

/// Validate framing before the maintained decoder sees dimensions or ancillary
/// chunks. This is a strict input policy, not an image codec. Reject animation,
/// interlace, palettes and metadata-compression chunks; no passthrough.
fn static_png(bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() < 45 || bytes.len() > MAX_ENCODED || bytes.get(..8) != Some(b"\x89PNG\r\n\x1a\n")
    {
        return Err(Error::NotFound);
    }
    let mut offset = 8;
    let mut chunks = 0;
    let mut idat = false;
    let mut expected = 0;
    let mut inflate = flate2::Decompress::new(true);
    let mut scratch = [0; 32 * 1024];
    let mut complete = false;
    while offset < bytes.len() {
        let head = bytes.get(offset..offset + 8).ok_or(Error::NotFound)?;
        let length = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let end = offset
            .checked_add(12)
            .and_then(|n| n.checked_add(length))
            .filter(|n| *n <= bytes.len())
            .ok_or(Error::NotFound)?;
        match &head[4..] {
            b"IHDR" if chunks == 0 && length == 13 => {
                let data = &bytes[offset + 8..end - 4];
                let width = u32::from_be_bytes(data[..4].try_into().unwrap());
                let height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                if !(1..=MAX_AXIS).contains(&width)
                    || !(1..=MAX_AXIS).contains(&height)
                    || data[8] != 8
                    || !matches!(data[9], 2 | 6)
                    || data[10..] != [0, 0, 0]
                {
                    return Err(Error::NotFound);
                }
                let channels = if data[9] == 2 { 3 } else { 4 };
                expected = u64::from((width * channels + 1) * height);
            }
            b"IDAT" if chunks > 0 => {
                idat = true;
                let mut input = &bytes[offset + 8..end - 4];
                while !input.is_empty() {
                    if complete {
                        return Err(Error::NotFound);
                    }
                    let (before_in, before_out) = (inflate.total_in(), inflate.total_out());
                    let room = (expected + 1 - before_out).min(scratch.len() as u64) as usize;
                    let status = inflate
                        .decompress(input, &mut scratch[..room], flate2::FlushDecompress::None)
                        .map_err(|_| Error::NotFound)?;
                    let consumed = (inflate.total_in() - before_in) as usize;
                    if inflate.total_out() > expected
                        || (consumed == 0 && inflate.total_out() == before_out)
                    {
                        return Err(Error::NotFound);
                    }
                    complete = status == flate2::Status::StreamEnd;
                    input = &input[consumed..];
                }
            }
            b"IEND"
                if idat
                    && complete
                    && inflate.total_out() == expected
                    && length == 0
                    && end == bytes.len() =>
            {
                return Ok(())
            }
            _ => return Err(Error::NotFound),
        }
        chunks += 1;
        if chunks > 256 {
            return Err(Error::NotFound);
        }
        offset = end;
    }
    Err(Error::NotFound)
}

struct BoundedOutput(Vec<u8>);
impl Write for BoundedOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > MAX_OUTPUT - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn normalize(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    static_png(bytes)?;
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: MAX_DECODED * 2,
    });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().map_err(|_| Error::NotFound)?;
    let size = reader
        .output_buffer_size()
        .filter(|size| *size <= MAX_DECODED)
        .ok_or(Error::NotFound)?;
    let mut decoded = vec![0; size];
    let info = reader
        .next_frame(&mut decoded)
        .map_err(|_| Error::NotFound)?;
    reader.finish().map_err(|_| Error::NotFound)?;
    drop(reader);
    thumbnail(&decoded, info.width, info.height, info.color_type, 1)
}

fn thumbnail(
    decoded: &[u8],
    sw: u32,
    sh: u32,
    color: png::ColorType,
    orientation: u8,
) -> Result<Vec<u8>, Error> {
    let channels = match color {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return Err(Error::NotFound),
    };
    let (ow, oh) = if orientation >= 5 { (sh, sw) } else { (sw, sh) };
    let scale = ow.max(oh).max(THUMB_AXIS);
    let width = (ow * THUMB_AXIS / scale).max(1);
    let height = (oh * THUMB_AXIS / scale).max(1);
    let mut pixels = Vec::with_capacity(width as usize * height as usize * channels);
    for y in 0..height {
        for x in 0..width {
            let (a, b) = (x * ow / width, y * oh / height);
            let (sx, sy) = match orientation {
                1 => (a, b),
                2 => (sw - 1 - a, b),
                3 => (sw - 1 - a, sh - 1 - b),
                4 => (a, sh - 1 - b),
                5 => (b, a),
                6 => (b, sh - 1 - a),
                7 => (sw - 1 - b, sh - 1 - a),
                8 => (sw - 1 - b, a),
                _ => return Err(Error::NotFound),
            };
            let start = (sy * sw + sx) as usize * channels;
            pixels.extend_from_slice(&decoded[start..start + channels]);
        }
    }
    let mut output = BoundedOutput(Vec::with_capacity(MAX_OUTPUT));
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|_| Error::NotFound)?;
    writer
        .write_image_data(&pixels)
        .map_err(|_| Error::NotFound)?;
    writer.finish().map_err(|_| Error::NotFound)?;
    Ok(output.0)
}
