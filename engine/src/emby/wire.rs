use std::{collections::HashSet, fmt, marker::PhantomData, sync::Arc};

use serde::{
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};

use super::{
    AudioTrack, Chapter, Client, Error, Id, Item, ItemKind, ItemRef, MediaType, Resume, Variant,
    MAX_VIEWS,
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Ancestor {
    id: Id,
    server_id: Option<Id>,
}

#[derive(Deserialize)]
#[serde(transparent)]
pub(super) struct Ancestors {
    entries: Bounded<Ancestor, 32>,
}

impl Ancestors {
    pub(super) fn prove(
        &self,
        id: &Id,
        parent: Option<&Id>,
        scope: &Id,
        root: &Id,
        server: &Id,
    ) -> Result<(), Error> {
        let mut ids = HashSet::with_capacity(self.entries.0.len());
        for ancestor in &self.entries.0 {
            if &ancestor.id == id
                || ancestor.server_id.as_ref().is_some_and(|id| id != server)
                || !ids.insert(&ancestor.id)
            {
                return Err(Error::Malformed);
            }
        }
        if !ids.contains(scope)
            || !ids.contains(root)
            || parent.is_some_and(|parent| !ids.contains(parent))
        {
            return Err(Error::Scope);
        }
        Ok(())
    }
}

const MAX_CHAPTERS: usize = 256;
const MAX_VARIANTS: usize = 16;
const MAX_TRACKS: usize = 128;
const LABEL: usize = 512;
const OVERVIEW: usize = 8192;

/// Bound allocations to the projected schema rather than the number of tiny
/// objects that fit into the HTTP byte budget. Optional null arrays are absent.
#[derive(Default)]
struct Bounded<T, const N: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Bounded<T, N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Sequence<T, const N: usize>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Sequence<T, N> {
            type Value = Bounded<T, N>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bounded Emby array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while items.len() < N {
                    match seq.next_element()? {
                        Some(item) => items.push(item),
                        None => return Ok(Bounded(items)),
                    }
                }
                if seq.next_element::<de::IgnoredAny>()?.is_some() {
                    return Err(de::Error::custom("Emby array exceeds limit"));
                }
                Ok(Bounded(items))
            }
        }
        d.deserialize_seq(Sequence(PhantomData))
    }
}

impl<T, const N: usize> Bounded<T, N> {
    fn into_vec(value: Option<Self>) -> Vec<T> {
        value.map_or_else(Vec::new, |bounded| bounded.0)
    }
}

fn required_items<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Entry>, D::Error> {
    Bounded::<Entry, MAX_VIEWS>::deserialize(d).map(|bounded| bounded.0)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Identity {
    pub id: Id,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Envelope {
    #[serde(deserialize_with = "required_items")]
    pub items: Vec<Entry>,
    pub total_record_count: u32,
}

impl Envelope {
    pub(super) fn decode_page(body: &[u8], limit: usize) -> Result<Self, Error> {
        let mut exceeded = false;
        let mut json = serde_json::Deserializer::from_slice(body);
        PageDecoder(Rows {
            limit,
            exceeded: &mut exceeded,
        })
        .deserialize(&mut json)
        .and_then(|page| json.end().map(|()| page))
        .map_err(|_| {
            if exceeded {
                Error::Limit
            } else {
                Error::Malformed
            }
        })
    }
}

struct Rows<'a> {
    limit: usize,
    exceeded: &'a mut bool,
}

impl<'de> DeserializeSeed<'de> for Rows<'_> {
    type Value = Vec<Entry>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Rows<'_> {
    type Value = Vec<Entry>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a page of Emby items")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while items.len() < self.limit {
            match seq.next_element()? {
                Some(item) => items.push(item),
                None => return Ok(items),
            }
        }
        // Stop as soon as another item starts, without decoding or skipping its contents.
        seq.next_element_seed(RejectExtra(self.exceeded))?;
        Ok(items)
    }
}

struct RejectExtra<'a>(&'a mut bool);

impl<'de> DeserializeSeed<'de> for RejectExtra<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
        *self.0 = true;
        Err(de::Error::custom("Emby page exceeds requested limit"))
    }
}

struct PageDecoder<'a>(Rows<'a>);

impl<'de> DeserializeSeed<'de> for PageDecoder<'_> {
    type Value = Envelope;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_struct("Envelope", &["Items", "TotalRecordCount"], self)
    }
}

impl<'de> Visitor<'de> for PageDecoder<'_> {
    type Value = Envelope;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an Emby page envelope")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Envelope, A::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier)]
        enum Field {
            Items,
            TotalRecordCount,
            #[serde(other)]
            Other,
        }
        let (mut items, mut total) = (None, None);
        let mut rows = Some(self.0);
        while let Some(field) = map.next_key()? {
            match field {
                Field::Items => {
                    let rows = rows
                        .take()
                        .ok_or_else(|| de::Error::duplicate_field("Items"))?;
                    items = Some(map.next_value_seed(rows)?);
                }
                Field::TotalRecordCount => {
                    if total.is_some() {
                        return Err(de::Error::duplicate_field("TotalRecordCount"));
                    }
                    total = Some(map.next_value()?);
                }
                Field::Other => {
                    map.next_value::<de::IgnoredAny>()?;
                }
            }
        }
        Ok(Envelope {
            items: items.ok_or_else(|| de::Error::missing_field("Items"))?,
            total_record_count: total
                .ok_or_else(|| de::Error::missing_field("TotalRecordCount"))?,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Envelope, A::Error> {
        Ok(Envelope {
            items: seq
                .next_element_seed(self.0)?
                .ok_or_else(|| de::Error::missing_field("Items"))?,
            total_record_count: seq
                .next_element()?
                .ok_or_else(|| de::Error::missing_field("TotalRecordCount"))?,
        })
    }
}

// Share field definitions without flattening. serde flatten would buffer
// every unknown item extension as a value before discarding it, including
// provider paths, response headers and arbitrary nested payloads.
macro_rules! dto {
    ($name:ident { $($field:tt)* }) => {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        pub(super) struct $name {
            pub id: Id,
            pub server_id: Option<Id>,
            pub name: Option<String>,
            #[serde(rename = "Type")]
            pub kind: Option<ItemKind>,
            pub collection_type: Option<String>,
            is_folder: Option<bool>,
            pub parent_id: Option<Id>,
            pub series_id: Option<Id>,
            pub season_id: Option<Id>,
            pub album_id: Option<Id>,
            pub media_type: Option<MediaType>,
            run_time_ticks: Option<i64>,
            supports_resume: Option<bool>,
            user_data: Option<UserData>,
            $($field)*
        }
    };
}
dto!(Entry {});
// Ignore all fields unrelated to direct display and physical membership;
// in particular do not materialize playback variants or progress.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct AudioDetail {
    id: Id,
    server_id: Option<Id>,
    name: Option<String>,
    #[serde(rename = "Type")]
    kind: Option<ItemKind>,
    is_folder: Option<bool>,
    parent_id: Option<Id>,
    media_type: Option<MediaType>,
    run_time_ticks: Option<i64>,
    overview: Option<String>,
}
dto!(Detail {
    overview: Option<String>,
    album: Option<String>,
    index_number: Option<i32>,
    chapters: Option<Bounded<WireChapter, MAX_CHAPTERS>>,
    media_sources: Option<Bounded<MediaSource, MAX_VARIANTS>>,
    media_streams: Option<Bounded<MediaStream, MAX_TRACKS>>,
});

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserData {
    playback_position_ticks: Option<i64>,
    played: Option<bool>,
}

fn validate_text(value: Option<&String>, max: usize) -> Result<(), Error> {
    if value.is_some_and(|text| text.len() > max) {
        return Err(Error::Limit);
    }
    Ok(())
}

fn ticks(value: Option<i64>) -> Option<u64> {
    value.and_then(|value| u64::try_from(value).ok())
}

pub(super) fn validate_items(items: &[Entry], server: &Id) -> Result<(), Error> {
    let mut seen = HashSet::with_capacity(items.len());
    for row in items {
        row.validate(server)?;
        if !seen.insert(&row.id) {
            return Err(Error::Malformed);
        }
    }
    Ok(())
}

impl Entry {
    fn validate(&self, server: &Id) -> Result<(), Error> {
        if self.server_id.as_ref().is_some_and(|id| id != server) {
            return Err(Error::Malformed);
        }
        if self.kind == Some(ItemKind::AudioBook)
            && matches!(self.media_type, Some(MediaType::Video | MediaType::Photo))
        {
            return Err(Error::Malformed);
        }
        validate_text(self.name.as_ref(), LABEL)?;
        validate_text(self.collection_type.as_ref(), LABEL)
    }
    pub fn project(self, scope: &Arc<()>) -> Item {
        let kind = self.kind.unwrap_or(ItemKind::Other);
        Item {
            reference: ItemRef {
                scope: scope.clone(),
                id: self.id,
                kind,
                container: kind.container() || self.is_folder == Some(true),
                search_root: None,
                verified_series: None,
            },
            name: self.name,
            parent_id: self.parent_id,
            series_id: self.series_id,
            season_id: self.season_id,
            album_id: self.album_id,
            media_type: self.media_type,
            runtime_ticks: ticks(self.run_time_ticks),
            supports_resume: self.supports_resume,
            resume: self.user_data.map(|data| Resume {
                position_ticks: ticks(data.playback_position_ticks),
                played: data.played,
            }),
        }
    }
}

impl Detail {
    pub(super) fn project(self, client: &Client) -> Result<super::Detail, Error> {
        let item = Entry {
            id: self.id,
            server_id: self.server_id,
            name: self.name,
            kind: self.kind,
            collection_type: self.collection_type,
            is_folder: self.is_folder,
            parent_id: self.parent_id,
            series_id: self.series_id,
            season_id: self.season_id,
            album_id: self.album_id,
            media_type: self.media_type,
            run_time_ticks: self.run_time_ticks,
            supports_resume: self.supports_resume,
            user_data: self.user_data,
        };
        item.validate(&client.server)?;
        validate_text(self.overview.as_ref(), OVERVIEW)?;
        validate_text(self.album.as_ref(), LABEL)?;
        let variants = Bounded::into_vec(self.media_sources);
        let mut seen = HashSet::with_capacity(variants.len());
        if variants.iter().any(|variant| !seen.insert(&variant.id)) {
            return Err(Error::Malformed);
        }
        Ok(super::Detail {
            item: item.project(&client.scope),
            overview: self.overview,
            album: self.album,
            index_number: self.index_number,
            chapters: chapters(self.chapters)?,
            audio_tracks: audio(self.media_streams)?,
            variants: variants
                .into_iter()
                .map(MediaSource::project)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl AudioDetail {
    pub(super) fn project(
        self,
        client: &Client,
        item: &Id,
        parent: &Id,
    ) -> Result<super::AudioDisplay, Error> {
        if &self.id != item || self.server_id.as_ref() != Some(&client.server) {
            return Err(Error::Malformed);
        }
        if self.parent_id.is_none() {
            return Err(Error::Unavailable);
        }
        if self.kind != Some(ItemKind::Audio)
            || self.is_folder == Some(true)
            || !matches!(self.media_type, None | Some(MediaType::Audio))
            || self.parent_id.as_ref() != Some(parent)
        {
            return Err(Error::Scope);
        }
        validate_text(self.name.as_ref(), LABEL)?;
        validate_text(self.overview.as_ref(), OVERVIEW)?;
        Ok(super::AudioDisplay {
            title: self.name,
            overview: self.overview,
            runtime_ticks: ticks(self.run_time_ticks),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WireChapter {
    start_position_ticks: Option<i64>,
    name: Option<String>,
    chapter_index: Option<u32>,
    marker_type: Option<MarkerKind>,
}
#[derive(Deserialize)]
enum MarkerKind {
    Chapter,
    #[serde(other)]
    Other,
}
fn chapters(rows: Option<Bounded<WireChapter, MAX_CHAPTERS>>) -> Result<Vec<Chapter>, Error> {
    let mut result = Vec::new();
    for row in Bounded::into_vec(rows) {
        if matches!(row.marker_type, Some(MarkerKind::Other)) {
            continue;
        }
        let Some(start_ticks) = ticks(row.start_position_ticks) else {
            continue;
        };
        validate_text(row.name.as_ref(), LABEL)?;
        result.push(Chapter {
            index: row.chapter_index,
            name: row.name,
            start_ticks,
        });
    }
    Ok(result)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MediaSource {
    id: Id,
    container: Option<String>,
    run_time_ticks: Option<i64>,
    media_streams: Option<Bounded<MediaStream, MAX_TRACKS>>,
    chapters: Option<Bounded<WireChapter, MAX_CHAPTERS>>,
    default_audio_stream_index: Option<i32>,
}
impl MediaSource {
    fn project(self) -> Result<Variant, Error> {
        validate_text(self.container.as_ref(), LABEL)?;
        let audio_tracks = audio(self.media_streams)?;
        let default_audio_index = self
            .default_audio_stream_index
            .and_then(|index| u32::try_from(index).ok())
            .filter(|index| audio_tracks.iter().any(|track| track.index == *index));
        Ok(Variant {
            id: self.id,
            container: self.container,
            runtime_ticks: ticks(self.run_time_ticks),
            chapters: chapters(self.chapters)?,
            audio_tracks,
            default_audio_index,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MediaStream {
    #[serde(rename = "Type")]
    kind: Option<StreamKind>,
    index: Option<i32>,
    codec: Option<String>,
    language: Option<String>,
    channels: Option<u32>,
    sample_rate: Option<u32>,
    is_default: Option<bool>,
}
#[derive(Deserialize)]
enum StreamKind {
    Audio,
    #[serde(other)]
    Other,
}
fn audio(rows: Option<Bounded<MediaStream, MAX_TRACKS>>) -> Result<Vec<AudioTrack>, Error> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for row in Bounded::into_vec(rows) {
        if !matches!(row.kind, Some(StreamKind::Audio)) {
            continue;
        }
        let Some(index) = row.index.and_then(|index| u32::try_from(index).ok()) else {
            continue;
        };
        if !seen.insert(index) {
            return Err(Error::Malformed);
        }
        validate_text(row.codec.as_ref(), LABEL)?;
        validate_text(row.language.as_ref(), LABEL)?;
        result.push(AudioTrack {
            index,
            codec: row.codec,
            language: row.language,
            channels: row.channels,
            sample_rate: row.sample_rate,
            is_default: row.is_default,
        });
    }
    Ok(result)
}
