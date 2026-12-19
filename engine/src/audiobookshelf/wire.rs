use super::*;
use serde::de::{self, DeserializeOwned};

const MAX_LIBRARIES: usize = 256;
const MAX_ENTRIES: usize = 4096;
const MAX_LABEL_BYTES: usize = 4096;

pub(super) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| Error::Malformed)
}

fn label(value: Option<&str>) -> Result<(), Error> {
    if value.is_some_and(|value| value.len() > MAX_LABEL_BYTES) {
        return Err(Error::Malformed);
    }
    Ok(())
}

#[derive(Deserialize)]
struct Libraries {
    libraries: Vec<Library>,
}

pub(super) fn libraries(body: &[u8]) -> Result<Vec<Library>, Error> {
    let Libraries { libraries } = decode(body)?;
    if libraries.len() > MAX_LIBRARIES {
        return Err(Error::Malformed);
    }
    let mut ids = HashSet::with_capacity(libraries.len());
    for library in &libraries {
        label(Some(&library.name))?;
        if !ids.insert(&library.id) {
            return Err(Error::Malformed);
        }
    }
    Ok(libraries)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PageValue<'a> {
    Number(u32),
    String(&'a str),
}

pub(super) fn page_value<'de, D: de::Deserializer<'de>>(decoder: D) -> Result<u32, D::Error> {
    match PageValue::deserialize(decoder)? {
        PageValue::Number(value) => Ok(value),
        PageValue::String(value) if value.bytes().all(|c| c.is_ascii_digit()) => {
            value.parse().map_err(de::Error::custom)
        }
        _ => Err(de::Error::custom("invalid page value")),
    }
}

#[derive(Deserialize)]
struct PageWire {
    results: Vec<SummaryItem>,
    total: u32,
    #[serde(deserialize_with = "page_value")]
    page: u32,
    #[serde(deserialize_with = "page_value")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SummaryItem {
    id: Id,
    library_id: Id,
    media_type: MediaType,
    is_missing: Option<bool>,
    is_invalid: Option<bool>,
    media: Summary,
}

pub(super) fn page(body: &[u8], library: &Id, page: u32, limit: u32) -> Result<Page, Error> {
    let wire: PageWire = decode(body)?;
    let offset = u64::from(page) * u64::from(limit);
    let expected = (u64::from(wire.total).saturating_sub(offset)).min(u64::from(limit));
    if wire.page != page || wire.limit != limit || wire.results.len() as u64 != expected {
        return Err(Error::Malformed);
    }
    let mut ids = HashSet::with_capacity(wire.results.len());
    let mut items = Vec::with_capacity(wire.results.len());
    for entry in wire.results {
        if entry.library_id != *library || !ids.insert(entry.id.clone()) {
            return Err(Error::Malformed);
        }
        label(entry.media.metadata.title.as_deref())?;
        items.push(Item {
            id: entry.id,
            title: entry.media.metadata.title,
            media_type: entry.media_type,
            unavailable: entry.is_missing == Some(true) || entry.is_invalid == Some(true),
            availability_confirmed: entry.is_missing == Some(false)
                && entry.is_invalid == Some(false),
        });
    }
    Ok(Page {
        items,
        total: wire.total,
        next_page: (offset + expected < u64::from(wire.total)).then(|| page + 1),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemWire<T> {
    id: Id,
    #[serde(rename = "libraryId")]
    _library_id: Id,
    media_type: MediaType,
    #[serde(default)]
    is_missing: bool,
    #[serde(default)]
    is_invalid: bool,
    media: T,
    #[serde(default, deserialize_with = "progress_field")]
    user_media_progress: ProgressField,
}

#[derive(Deserialize)]
struct Summary {
    metadata: Title,
}

#[derive(Deserialize)]
struct Title {
    title: Option<String>,
}

#[derive(Deserialize)]
struct Episodes {
    episodes: Vec<EpisodeWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EpisodeWire {
    id: Id,
    title: Option<String>,
    audio_track: Option<TrackWire>,
    chapters: Option<Vec<ChapterWire>>,
}

pub(super) fn episodes(body: &[u8], item: &Id) -> Result<Vec<Episode>, Error> {
    let entry: ItemWire<Episodes> = decode(body)?;
    check_item(&entry, item, MediaType::Podcast)?;
    validate_episodes(&entry.media.episodes)?;
    Ok(entry
        .media
        .episodes
        .into_iter()
        .map(|e| Episode {
            id: e.id,
            title: e.title,
        })
        .collect())
}

pub(super) fn scoped_episodes(body: &[u8], root: &Id, item: &Id) -> Result<Vec<Episode>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Podcast {
        id: Id,
        library_id: Id,
        media_type: MediaType,
        is_missing: Option<bool>,
        is_invalid: Option<bool>,
        media: Media,
    }

    #[derive(Deserialize)]
    struct Media {
        #[serde(deserialize_with = "browse_episode_rows")]
        episodes: Vec<Episode>,
    }

    let podcast: Podcast = decode(body)?;
    if &podcast.id != item
        || &podcast.library_id != root
        || podcast.media_type != MediaType::Podcast
        || podcast.is_missing != Some(false)
        || podcast.is_invalid != Some(false)
    {
        return Err(Error::NotFound);
    }
    let mut seen = HashSet::with_capacity(podcast.media.episodes.len());
    for episode in &podcast.media.episodes {
        if !seen.insert(&episode.id) {
            return Err(Error::Malformed);
        }
        label(episode.title.as_deref())?;
    }
    Ok(podcast.media.episodes)
}

fn browse_episode_rows<'de, D: de::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<Episode>, D::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BrowseEpisode {
        id: Id,
        title: Option<String>,
        #[serde(default)]
        is_missing: bool,
        #[serde(default)]
        is_invalid: bool,
    }

    struct Rows;
    impl<'de> de::Visitor<'de> for Rows {
        type Value = Vec<Episode>;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("at most 100 episode rows")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut rows: A) -> Result<Self::Value, A::Error> {
            let mut episodes = Vec::new();
            while episodes.len() < MAX_PAGE_SIZE as usize {
                match rows.next_element::<BrowseEpisode>()? {
                    Some(episode) if episode.is_missing || episode.is_invalid => {
                        return Err(de::Error::custom("unavailable episode"));
                    }
                    Some(episode) => episodes.push(Episode {
                        id: episode.id,
                        title: episode.title,
                    }),
                    None => return Ok(episodes),
                }
            }
            if rows.next_element::<de::IgnoredAny>()?.is_some() {
                return Err(de::Error::custom("episode limit"));
            }
            Ok(episodes)
        }
    }
    decoder.deserialize_seq(Rows)
}

fn validate_episodes(episodes: &[EpisodeWire]) -> Result<(), Error> {
    if episodes.len() > MAX_ENTRIES {
        return Err(Error::Malformed);
    }
    let mut ids = HashSet::with_capacity(episodes.len());
    for episode in episodes {
        label(episode.title.as_deref())?;
        if !ids.insert(&episode.id) {
            return Err(Error::Malformed);
        }
    }
    Ok(())
}

fn check_item<T>(entry: &ItemWire<T>, expected: &Id, media_type: MediaType) -> Result<(), Error> {
    if entry.id != *expected {
        return Err(Error::Malformed);
    }
    if entry.media_type != media_type {
        return Err(Error::Unsupported);
    }
    if entry.is_missing || entry.is_invalid {
        return Err(Error::Unplayable);
    }
    Ok(())
}

#[derive(Deserialize)]
struct Book {
    tracks: Vec<TrackWire>,
    chapters: Option<Vec<ChapterWire>>,
}

#[derive(Default)]
enum ProgressField {
    #[default]
    Missing,
    Present(Option<ProgressWire>),
}

fn progress_field<'de, D: de::Deserializer<'de>>(decoder: D) -> Result<ProgressField, D::Error> {
    Option::deserialize(decoder).map(ProgressField::Present)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProgressWire {
    library_item_id: Id,
    #[serde(deserialize_with = "Option::deserialize")]
    episode_id: Option<Id>,
    duration: f64,
    progress: f64,
    current_time: f64,
    last_update: u64,
    is_finished: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrackWire {
    ino: Id,
    title: Option<String>,
    mime_type: Option<String>,
    start_offset: f64,
    duration: f64,
}

#[derive(Deserialize)]
struct ChapterWire {
    id: u64,
    title: Option<String>,
    start: f64,
    end: f64,
}

pub(super) fn selection(
    body: &[u8],
    target: &Target,
    rate: NonZeroU32,
) -> Result<(Metadata, Option<Remote>), Error> {
    let (tracks, chapters, remote) = match &target.episode {
        None => {
            let wire: ItemWire<Book> = decode(body)?;
            check_item(&wire, &target.item, MediaType::Book)?;
            (
                wire.media.tracks,
                wire.media.chapters,
                wire.user_media_progress,
            )
        }
        Some(id) => {
            let wire: ItemWire<Episodes> = decode(body)?;
            check_item(&wire, &target.item, MediaType::Podcast)?;
            validate_episodes(&wire.media.episodes)?;
            let entry = wire
                .media
                .episodes
                .into_iter()
                .find(|entry| entry.id == *id)
                .ok_or(Error::NotFound)?;
            (
                vec![entry.audio_track.ok_or(Error::Unplayable)?],
                entry.chapters,
                wire.user_media_progress,
            )
        }
    };
    // Never treat a missing field (wrong route, version or malformed response)
    // as an authenticated confirmation that the row is absent.
    let ProgressField::Present(remote) = remote else {
        return Err(Error::Malformed);
    };
    let remote = remote
        .map(|remote| {
            if remote.library_item_id != target.item || remote.episode_id != target.episode {
                return Err(Error::Malformed);
            }
            Ok(Remote {
                current_seconds: remote.current_time,
                duration_seconds: remote.duration,
                fraction: remote.progress,
                last_update_ms: remote.last_update,
                finished: remote.is_finished,
            })
        })
        .transpose()?;
    let chapters = chapters.unwrap_or_default();
    if tracks.is_empty() {
        return Err(Error::Unplayable);
    }
    if tracks.len() > MAX_ENTRIES || chapters.len() > MAX_ENTRIES {
        return Err(Error::Malformed);
    }
    let mut meta = Metadata {
        rate,
        tracks: Vec::with_capacity(tracks.len()),
        chapters: Vec::with_capacity(chapters.len()),
        track_spans: Vec::with_capacity(tracks.len()),
        chapter_spans: Vec::with_capacity(chapters.len()),
    };
    let mut ids = HashSet::with_capacity(tracks.len());
    for track in tracks {
        label(track.title.as_deref())?;
        label(track.mime_type.as_deref())?;
        if !ids.insert(track.ino.clone()) {
            return Err(Error::Malformed);
        }
        meta.track_spans.push(Span::from_seconds(
            rate,
            track.start_offset,
            track.start_offset + track.duration,
        )?);
        meta.tracks.push(Track {
            id: track.ino,
            title: track.title,
            mime_type: track.mime_type,
        });
    }
    let mut ids = HashSet::with_capacity(chapters.len());
    for chapter in chapters {
        label(chapter.title.as_deref())?;
        if !ids.insert(chapter.id) {
            return Err(Error::Malformed);
        }
        meta.chapter_spans
            .push(Span::from_seconds(rate, chapter.start, chapter.end)?);
        meta.chapters.push(Chapter {
            id: chapter.id,
            title: chapter.title,
        });
    }
    let layout = Layout::new(rate, &meta.track_spans, &meta.chapter_spans)?;
    abs_progress::Progress::new(layout, remote)?;
    Ok((meta, remote))
}
