//! Private, bounded original PCM16 WAVE metadata qualification. No stream,
//! source registration, provider mutation, application capability, or output.
//!
//! The [user item DTO](https://dev.emby.media/reference/RestAPI/UserLibraryService/getUsersByUseridItemsById.html)
//! describes `MediaSources` and the item `Etag`; the latter is compared only
//! as metadata and is not used as an HTTP byte validator. This strict slice
//! has been exercised against synthetic HTTPS only, not deployed Emby versions.
use super::*;
use serde::de::IgnoredAny;

const BODY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FRAMES: u64 = 960_000;
const TICKS_PER_SECOND: u64 = 10_000_000;
const SAMPLE_RATE: u64 = 48_000;
const BUDGET: Duration = Duration::from_secs(3);
// One expensive qualification in the process; never wait for a slot. The
// later body stage must carry this same permit through body and final checks.
static ACTIVE: Semaphore = Semaphore::const_new(1);

/// Retains private provider identity and an exact metadata fingerprint, not a
/// queue/source ID, permission grant or assertion about original media bytes.
pub(super) struct Observation {
    target: DirectAudio,
    fields: OriginalFields,
}

#[derive(PartialEq, Eq)]
struct OriginalFields {
    variant: Id,
    revision: Id,
    stream: u32,
    channels: u32,
    bytes: u64,
    ticks: u64,
}

impl Client {
    pub(super) async fn inspect_original_audio(
        &self,
        root: &Library,
        item: &Item,
    ) -> Result<Observation, Error> {
        let target = DirectAudio::from_child(&root.reference, item).ok_or(Error::Scope)?;
        let fields = self.original_fields(&target).await?;
        Ok(Observation { target, fields })
    }

    /// A matching fresh observation is still metadata only. A later owner
    /// must recheck current controller/binding/target/account authorization at
    /// its commit fence and independently establish actual byte identity.
    pub(super) async fn revalidate_original_audio(&self, prior: &Observation) -> Result<(), Error> {
        let fields = self.original_fields(&prior.target).await?;
        if fields != prior.fields {
            return Err(Error::CatalogChanged);
        }
        Ok(())
    }

    async fn original_fields(&self, target: &DirectAudio) -> Result<OriginalFields, Error> {
        self.check_ref(&target.root, true)?;
        self.check_ref(&target.item, false)?;
        let _global = ACTIVE.try_acquire().map_err(|_| Error::Busy)?;
        let _client = self.enter()?;
        tokio::time::timeout(self.wait.min(BUDGET), async {
            self.check_identity().await?;
            self.check_direct_root(target).await?;
            let mut url = self.user_route(&["Items", target.item.id.as_str()]);
            // The single-item API returns MediaSources and Etag in the DTO;
            // don't supply the collection-list Fields enum to this endpoint.
            url.query_pairs_mut()
                .append_pair("EnableImages", "false")
                .append_pair("EnableUserData", "false");
            let detail: OriginalDetail = self.get(&url, &self.token, MAX_BODY).await?;
            detail.validate(self, target)
        })
        .await
        .map_err(|_| Error::Transport(url_source::Error::Timeout))?
    }
}

// Read just the bounded fields necessary for this prerequisite. A provider
// path, direct URL, auth material or streaming/transcoding recipe is ignored.
// Arrays are exact singletons via fixed-size Deserialize (no catalogue-sized
// owned vector, no skipping unexpected streams or variants).
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct OriginalDetail {
    id: Id,
    server_id: Option<Id>,
    parent_id: Option<Id>,
    #[serde(rename = "Type")]
    kind: Option<ItemKind>,
    is_folder: Option<bool>,
    media_type: Option<MediaType>,
    location_type: Option<OriginalKind>,
    etag: Option<Id>,
    run_time_ticks: Option<u64>,
    media_sources: Option<[OriginalVariant; 1]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct OriginalVariant {
    id: Id,
    container: Option<OriginalKind>,
    protocol: Option<OriginalKind>,
    #[serde(rename = "Type")]
    kind: Option<OriginalKind>,
    size: Option<u64>,
    run_time_ticks: Option<u64>,
    is_remote: Option<bool>,
    has_mixed_protocols: Option<bool>,
    supports_direct_stream: Option<bool>,
    requires_opening: Option<bool>,
    requires_closing: Option<bool>,
    open_token: Option<IgnoredAny>,
    live_stream_id: Option<IgnoredAny>,
    is_infinite_stream: Option<bool>,
    default_audio_stream_index: Option<i32>,
    default_subtitle_stream_index: Option<i32>,
    media_streams: Option<[OriginalStream; 1]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct OriginalStream {
    #[serde(rename = "Type")]
    kind: Option<OriginalKind>,
    index: Option<i32>,
    codec: Option<OriginalKind>,
    channels: Option<u32>,
    sample_rate: Option<u64>,
    is_default: Option<bool>,
    is_external: Option<bool>,
    is_external_url: Option<bool>,
}

#[derive(Deserialize, PartialEq, Eq)]
enum OriginalKind {
    FileSystem,
    File,
    Default,
    Audio,
    #[serde(rename = "wav")]
    Wave,
    #[serde(rename = "pcm_s16le")]
    Pcm16,
    #[serde(other)]
    Other,
}

impl OriginalDetail {
    fn validate(self, client: &Client, target: &DirectAudio) -> Result<OriginalFields, Error> {
        if self.id != target.item.id || self.server_id.as_ref() != Some(&client.server) {
            return Err(Error::Malformed);
        }
        if self.parent_id.as_ref() != Some(&target.root.id)
            || self.kind != Some(ItemKind::Audio)
            || self.media_type != Some(MediaType::Audio)
            || self.is_folder != Some(false)
        {
            return Err(Error::Scope);
        }
        let [variant] = self.media_sources.ok_or(Error::Unsupported)?;
        let [stream] = variant.media_streams.ok_or(Error::Unsupported)?;
        let revision = self.etag.ok_or(Error::Unsupported)?;
        let size = variant.size.ok_or(Error::Unsupported)?;
        let ticks = variant.run_time_ticks.ok_or(Error::Unsupported)?;
        let channels = stream.channels.ok_or(Error::Unsupported)?;
        let index = stream.index.ok_or(Error::Unsupported)?;
        let stream_index = u32::try_from(index).map_err(|_| Error::Unsupported)?;

        if self.location_type != Some(OriginalKind::FileSystem)
            || variant.protocol != Some(OriginalKind::File)
            || variant.kind != Some(OriginalKind::Default)
            || variant.container != Some(OriginalKind::Wave)
            || variant.is_remote != Some(false)
            || variant.has_mixed_protocols == Some(true)
            || variant.supports_direct_stream != Some(true)
            || variant.requires_opening != Some(false)
            || variant.requires_closing != Some(false)
            || variant.open_token.is_some()
            || variant.live_stream_id.is_some()
            || variant.is_infinite_stream != Some(false)
            || variant.default_audio_stream_index != Some(index)
            || !matches!(variant.default_subtitle_stream_index, None | Some(-1))
            || stream.kind != Some(OriginalKind::Audio)
            || stream.codec != Some(OriginalKind::Pcm16)
            || stream.is_default != Some(true)
            || stream.is_external == Some(true)
            || stream.is_external_url == Some(true)
            || stream.sample_rate != Some(SAMPLE_RATE)
            || !(1..=2).contains(&channels)
            || self.run_time_ticks != Some(ticks)
        {
            return Err(Error::Unsupported);
        }

        // Positive metadata only. No trust in duration/size as byte identity.
        // A fractional 100 ns tick may be rounded by the provider, so admit
        // only a bounded frame ceiling and an internally possible body size.
        if ticks == 0 || ticks > 20 * TICKS_PER_SECOND || size > BODY_BYTES {
            return Err(Error::Limit);
        }
        let frames = (ticks * SAMPLE_RATE + TICKS_PER_SECOND / 2) / TICKS_PER_SECOND;
        let frame_bytes = u64::from(channels) * 2;
        if frames == 0 || frames > MAX_FRAMES || size < 44 + frames * frame_bytes || size % 2 != 0 {
            return Err(Error::Malformed);
        }
        Ok(OriginalFields {
            variant: variant.id,
            revision,
            stream: stream_index,
            channels,
            bytes: size,
            ticks,
        })
    }
}

#[cfg(test)]
mod tests;
