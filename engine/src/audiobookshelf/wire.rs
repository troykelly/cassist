use super::*;
use serde::de::{self, DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};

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
    #[serde(deserialize_with = "library_rows")]
    libraries: Vec<Library>,
}

fn library_rows<'de, D: de::Deserializer<'de>>(d: D) -> Result<Vec<Library>, D::Error> {
    BoundedRows::new(MAX_LIBRARIES, "library row limit").deserialize(d)
}

pub(super) fn libraries(body: &[u8]) -> Result<Vec<Library>, Error> {
    let Libraries { libraries } = decode(body)?;
    let mut ids = HashSet::with_capacity(libraries.len());
    for library in &libraries {
        label(Some(&library.name))?;
        if !ids.insert(&library.id) {
            return Err(Error::Malformed);
        }
    }
    Ok(libraries)
}

pub(super) fn page_value<'de, D: de::Deserializer<'de>>(decoder: D) -> Result<u32, D::Error> {
    // An untagged enum buffers a whole array or object before rejecting it.
    // Dispatch directly and retain the original borrowed decimal-string grammar.
    struct Scalar;
    impl<'de> de::Visitor<'de> for Scalar {
        type Value = u32;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a page number or decimal string")
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<u32, E> {
            u32::try_from(value).map_err(|_| E::custom("invalid page value"))
        }

        fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<u32, E> {
            if !value.bytes().all(|c| c.is_ascii_digit()) {
                return Err(E::custom("invalid page value"));
            }
            value.parse().map_err(|_| E::custom("invalid page value"))
        }

        fn visit_str<E: de::Error>(self, _: &str) -> Result<u32, E> {
            // Escaped JSON strings use transient scratch. Do not echo their contents.
            Err(E::custom("invalid page value"))
        }
    }
    decoder.deserialize_any(Scalar)
}

struct PageWire {
    results: Vec<SummaryItem>,
    total: u32,
    page: u32,
    limit: u32,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct PageNumber(#[serde(deserialize_with = "page_value")] u32);

// Only a trusted local bound determines how many models are constructed.
struct BoundedRows<T> {
    limit: usize,
    overflow: &'static str,
    row: std::marker::PhantomData<T>,
}

impl<T> BoundedRows<T> {
    fn new(limit: usize, overflow: &'static str) -> Self {
        Self {
            limit,
            overflow,
            row: std::marker::PhantomData,
        }
    }
}

impl<'de, T: Deserialize<'de>> DeserializeSeed<'de> for BoundedRows<T> {
    type Value = Vec<T>;

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for BoundedRows<T> {
    type Value = Vec<T>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "at most {} rows", self.limit)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while items.len() < self.limit {
            match seq.next_element()? {
                Some(item) => items.push(item),
                None => return Ok(items),
            }
        }
        // Detect an additional element without constructing its model or
        // walking its contents. An in-bounds sequence must end normally.
        let _ = seq.next_element_seed(RejectRow(self.overflow))?;
        Ok(items)
    }
}

struct RejectRow(&'static str);
impl<'de> DeserializeSeed<'de> for RejectRow {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
        Err(de::Error::custom(self.0))
    }
}

struct ItemPage(usize);

impl<'de> DeserializeSeed<'de> for ItemPage {
    type Value = PageWire;

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_struct("PageWire", &["results", "total", "page", "limit"], self)
    }
}

impl<'de> Visitor<'de> for ItemPage {
    type Value = PageWire;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an ABS item page")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PageWire, A::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "lowercase")]
        enum Field {
            Results,
            Total,
            Page,
            Limit,
            #[serde(other)]
            Other,
        }
        let (mut results, mut total, mut page, mut limit) = (None, None, None, None);
        while let Some(field) = map.next_key()? {
            match field {
                Field::Results => {
                    if results.is_some() {
                        return Err(de::Error::duplicate_field("results"));
                    }
                    results =
                        Some(map.next_value_seed(BoundedRows::new(self.0, "item row limit"))?);
                }
                Field::Total => {
                    if total.is_some() {
                        return Err(de::Error::duplicate_field("total"));
                    }
                    total = Some(map.next_value()?);
                }
                Field::Page => {
                    if page.is_some() {
                        return Err(de::Error::duplicate_field("page"));
                    }
                    page = Some(map.next_value::<PageNumber>()?.0);
                }
                Field::Limit => {
                    if limit.is_some() {
                        return Err(de::Error::duplicate_field("limit"));
                    }
                    limit = Some(map.next_value::<PageNumber>()?.0);
                }
                Field::Other => {
                    map.next_value::<de::IgnoredAny>()?;
                }
            }
        }
        Ok(PageWire {
            results: results.ok_or_else(|| de::Error::missing_field("results"))?,
            total: total.ok_or_else(|| de::Error::missing_field("total"))?,
            page: page.ok_or_else(|| de::Error::missing_field("page"))?,
            limit: limit.ok_or_else(|| de::Error::missing_field("limit"))?,
        })
    }

    // As with the previous derived struct, accept its positional sequence
    // representation too. The same row bound and required fields apply.
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PageWire, A::Error> {
        Ok(PageWire {
            results: seq
                .next_element_seed(BoundedRows::new(self.0, "item row limit"))?
                .ok_or_else(|| de::Error::invalid_length(0, &self))?,
            total: seq
                .next_element()?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?,
            page: seq
                .next_element::<PageNumber>()?
                .ok_or_else(|| de::Error::invalid_length(2, &self))?
                .0,
            limit: seq
                .next_element::<PageNumber>()?
                .ok_or_else(|| de::Error::invalid_length(3, &self))?
                .0,
        })
    }
}

fn decode_item_page(body: &[u8], limit: u32) -> Result<PageWire, serde_json::Error> {
    let mut d = serde_json::Deserializer::from_slice(body);
    let page = ItemPage(limit as usize).deserialize(&mut d)?;
    d.end()?;
    Ok(page)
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
    let wire = decode_item_page(body, limit).map_err(|_| Error::Malformed)?;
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

#[cfg(test)]
mod library_rows_tests {
    use super::*;

    #[test]
    fn discovery_rejects_excess_before_deserializing_extra_library() {
        let rows = (0..MAX_LIBRARIES)
            .rev()
            .map(|i| format!(r#"{{"id":"root-{i}","name":"Stories","mediaType":"book"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let body = format!(r#"{{"libraries":[{rows}],"ignored":{{"a":[null]}}}}"#);
        let roots = libraries(body.as_bytes()).unwrap();
        assert_eq!(roots.len(), MAX_LIBRARIES);
        for (i, root) in roots.iter().rev().enumerate() {
            assert_eq!(root.id.as_str(), format!("root-{i}"));
        }
        let extra = format!(r#"{{"libraries":[{rows},{{"id":"#);
        let error = serde_json::from_slice::<Libraries>(extra.as_bytes())
            .err()
            .unwrap();
        assert!(error.to_string().starts_with("library row limit"));
        assert_eq!(libraries(extra.as_bytes()).err(), Some(Error::Malformed));
        for raw in [
            format!("{body} true"),
            format!(r#"{{"libraries":[{rows}],"ignored":{{"a":}}}}"#),
            format!(r#"{{"libraries":[{rows}],"libraries":[]}}"#),
            format!(r#"{{"libraries":[{rows},]}}"#),
            body.replace("root-255", "root-254"),
            body.replacen("Stories", &"x".repeat(MAX_LABEL_BYTES + 1), 1),
            r#"{"ignored":[]}"#.into(),
        ] {
            assert_eq!(libraries(raw.as_bytes()).err(), Some(Error::Malformed));
        }
        assert_eq!(
            libraries(format!("[[{rows}]]").as_bytes()).unwrap().len(),
            MAX_LIBRARIES
        );
    }
}

#[cfg(test)]
mod item_page_tests {
    use super::*;

    const FIRST: &str = r#"{"id":"book-1","libraryId":"lib-1","mediaType":"book","media":{"metadata":{"title":"Story"}}}"#;

    #[test]
    fn item_page_rejects_excess_before_deserializing_extra_row() {
        // The second element is syntactically unfinished, not a valid model.
        // Both the lying echoed limit and its placement are irrelevant. Using a
        // typed or IgnoredAny extra-element decode would fail with a different
        // parser error rather than the row-bound diagnostic.
        for prefix in [r#"{"limit":100,"results":["#, r#"{"results":["#] {
            let raw = format!("{prefix}{FIRST},{{\"id\":");
            let error = decode_item_page(raw.as_bytes(), 1).err().unwrap();
            assert!(error.to_string().starts_with("item row limit"));
            let library = Id::new("lib-1").unwrap();
            assert_eq!(
                page(raw.as_bytes(), &library, 0, 1).err(),
                Some(Error::Malformed)
            );
        }
        let rows = std::iter::repeat_n(FIRST, MAX_PAGE_SIZE as usize)
            .collect::<Vec<_>>()
            .join(",");
        let raw = format!("{{\"results\":[{rows},{{\"id\":");
        assert!(decode_item_page(raw.as_bytes(), MAX_PAGE_SIZE)
            .err()
            .unwrap()
            .to_string()
            .starts_with("item row limit"));
        let oversized = format!(
            r#"{{"results":[{FIRST},{{"id":false,"media":{{"metadata":{{"title":"{}"}}}}}}],"total":2,"page":0,"limit":1}}"#,
            "x".repeat(8192)
        );
        assert!(decode_item_page(oversized.as_bytes(), 1)
            .err()
            .unwrap()
            .to_string()
            .starts_with("item row limit"));
    }

    #[test]
    fn item_page_preserves_in_bounds_validation_and_full_parse() {
        let library = Id::new("lib-1").unwrap();
        let valid = format!(
            r#"{{"limit":"1","page":"0","total":2,"results":[{FIRST}],"ignored":{{"x":[1]}}}}"#
        );
        let first = page(valid.as_bytes(), &library, 0, 1).unwrap();
        assert_eq!(first.next_page, Some(1));
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].id.as_str(), "book-1");
        assert_eq!(first.items[0].title.as_deref(), Some("Story"));
        for raw in [
            format!("{valid} true"),
            valid.replace(r#""x":[1]"#, r#""x":["#),
            valid.replace(r#""total":2"#, r#""total":2,"total":2"#),
            valid.replace(r#""limit":"1"#, r#""limit":"1","limit":1"#),
            valid.replace(r#""page":"0"#, r#""page":"0","page":0"#),
            format!(r#"{{"total":1,"page":0,"limit":1,"results":[{FIRST}],"results":[]}}"#),
            format!(r#"{{"total":1,"page":0,"limit":1,"results":[{FIRST}"#),
            format!(r#"{{"total":1,"page":0,"limit":1,"results":[{FIRST},]}}"#),
            format!(r#"{{"total":1,"page":0,"results":[{FIRST}]}}"#),
            valid.replace(r#""id":"book-1"#, r#""id":"book-1","id":"book-2"#),
            valid.replace(r#""title":"Story"#, r#""title":"Story","title":"Changed"#),
            valid.replace("lib-1", "lib-2"),
            valid.replace(r#""limit":"1"#, r#""limit":"2"#),
            valid.replace(r#""page":"0"#, r#""page":"1"#),
            valid.replace(r#""total":2"#, r#""total":0"#),
        ] {
            assert_eq!(
                page(raw.as_bytes(), &library, 0, 1).err(),
                Some(Error::Malformed)
            );
        }
        let duplicate = format!(r#"{{"total":2,"page":0,"limit":2,"results":[{FIRST},{FIRST}]}}"#);
        assert_eq!(
            page(duplicate.as_bytes(), &library, 0, 2).err(),
            Some(Error::Malformed)
        );
        let empty = br#"{"results":[],"total":0,"page":0,"limit":1}"#;
        assert!(page(empty, &library, 0, 1).unwrap().items.is_empty());
        let positional = format!(r#"[[{FIRST}],1,"0","1"]"#);
        assert_eq!(
            page(positional.as_bytes(), &library, 0, 1)
                .unwrap()
                .items
                .len(),
            1
        );
        let extra = format!(r#"[[{FIRST}],1,"0","1",null]"#);
        assert_eq!(
            page(extra.as_bytes(), &library, 0, 1).err(),
            Some(Error::Malformed)
        );
        let exact_rows = (0..MAX_PAGE_SIZE)
            .map(|i| FIRST.replace("book-1", &format!("book-{i}")))
            .collect::<Vec<_>>()
            .join(",");
        let exact = format!(r#"{{"results":[{exact_rows}],"total":100,"page":0,"limit":100}}"#);
        let full = page(exact.as_bytes(), &library, 0, MAX_PAGE_SIZE).unwrap();
        assert_eq!(full.items.len(), MAX_PAGE_SIZE as usize);
        assert_eq!(full.next_page, None);
    }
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

#[cfg(test)]
mod expanded_episode_tests {
    use super::*;

    fn podcast(rows: &str) -> String {
        format!(
            r#"{{"id":"show","libraryId":"root","mediaType":"podcast","isMissing":false,"isInvalid":false,
            "media":{{"episodes":[{rows}]}},"userMediaProgress":{{"libraryItemId":"show","episodeId":"chosen",
            "currentTime":3.5,"progress":0.35,"duration":10,"lastUpdate":1,"isFinished":false}}}}"#
        )
    }

    const CHOSEN: &str = r#"{"id":"chosen","title":"Sample","audioTrack":{"ino":"file-1","startOffset":0,"duration":10}}"#;

    #[test]
    fn expanded_lists_bound_the_input_before_selecting_a_single_file() {
        let target = Target::episode(Id::new("show").unwrap(), Id::new("chosen").unwrap());
        let mut rows = String::from(CHOSEN);
        for n in 1..MAX_ENTRIES {
            rows.push_str(&format!(r#",{{"id":"episode-{n}"}}"#));
        }
        let full = podcast(&rows);
        let listed = episodes(full.as_bytes(), &target.item).unwrap();
        assert_eq!(listed.len(), MAX_ENTRIES);
        assert_eq!(listed[0].id.as_str(), "chosen");
        let files = originals(full.as_bytes(), &target).unwrap();
        assert_eq!(files.tracks.len(), 1);
        assert_eq!(files.tracks[0].id.as_str(), "file-1");
        assert_eq!(
            files.start,
            Some(Start {
                file: 0,
                milliseconds: 3500
            })
        );

        for extra in [r#"{"id":"extra"}"#, r#"{"id":false}"#] {
            let oversized = podcast(&format!("{rows},{extra}"));
            let body = oversized.as_bytes();
            assert!(matches!(
                episodes(body, &target.item),
                Err(Error::Malformed)
            ));
            assert!(matches!(originals(body, &target), Err(Error::Malformed)));
            // The bad ID must not be reached: distinguish the limit from a row parse error.
            let error = serde_json::from_slice::<ItemWire<Episodes>>(body)
                .err()
                .unwrap();
            assert!(error.to_string().contains("expanded episode row limit"));
        }
    }

    #[test]
    fn duplicate_targets_and_the_smaller_scoped_browse_limit_still_apply() {
        let target = Target::episode(Id::new("show").unwrap(), Id::new("chosen").unwrap());
        let duplicate = podcast(&format!("{CHOSEN},{CHOSEN}"));
        assert!(matches!(
            episodes(duplicate.as_bytes(), &target.item),
            Err(Error::Malformed)
        ));
        assert!(matches!(
            originals(duplicate.as_bytes(), &target),
            Err(Error::Malformed)
        ));
        let root = Id::new("root").unwrap();
        let rows = (0..MAX_PAGE_SIZE)
            .map(|i| format!(r#"{{"id":"episode-{i}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            scoped_episodes(podcast(&rows).as_bytes(), &root, &target.item)
                .unwrap()
                .len(),
            100
        );
        let over = podcast(&format!("{rows},{CHOSEN}"));
        assert!(matches!(
            scoped_episodes(over.as_bytes(), &root, &target.item),
            Err(Error::Malformed)
        ));
    }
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
    #[serde(deserialize_with = "expanded_episode_rows")]
    episodes: Vec<EpisodeWire>,
}

// Both the full selection and the lighter copy model must bound the provider's
// list before looking for a single target. Scoped browsing has its own smaller cap.
fn expanded_episode_rows<'de, T: Deserialize<'de>, D: de::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<T>, D::Error> {
    BoundedRows::new(MAX_ENTRIES, "expanded episode row limit").deserialize(decoder)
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
    let unusable = entry.is_missing || entry.is_invalid;
    check_fields(&entry.id, entry.media_type, unusable, expected, media_type)
}

fn check_fields(
    id: &Id,
    found: MediaType,
    unusable: bool,
    expected: &Id,
    media_type: MediaType,
) -> Result<(), Error> {
    if id != expected {
        return Err(Error::Malformed);
    }
    if found != media_type {
        return Err(Error::Unsupported);
    }
    if unusable {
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

pub(super) struct Files {
    pub(super) tracks: Vec<super::Track>,
    pub(super) spans: Vec<super::FileSpan>,
    /// How large they are together, if the server says so.
    pub(super) bytes: Option<u64>,
    pub(super) start: Option<Start>,
    pub(super) title: Option<String>,
}

pub(super) fn originals(body: &[u8], target: &Target) -> Result<Files, Error> {
    /// Unlike `ItemWire`, it takes any progress: a strange one only means that playing
    /// begins at the start.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Item<T> {
        id: Id,
        media_type: MediaType,
        #[serde(default)]
        is_missing: bool,
        #[serde(default)]
        is_invalid: bool,
        media: T,
        user_media_progress: Option<serde_json::Value>,
    }
    impl<T> Item<T> {
        fn check(&self, expected: &Id, media_type: MediaType) -> Result<(), Error> {
            let unusable = self.is_missing || self.is_invalid;
            check_fields(&self.id, self.media_type, unusable, expected, media_type)
        }
    }
    #[derive(Deserialize)]
    struct Book {
        // Absent for a podcast, whose kind is checked below.
        #[serde(default)]
        tracks: Vec<File>,
        metadata: Option<Title>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct File {
        ino: Id,
        title: Option<String>,
        mime_type: Option<String>,
        metadata: Option<Size>,
        start_offset: Option<f64>,
        duration: Option<f64>,
    }
    #[derive(Deserialize)]
    struct Size {
        size: Option<u64>,
    }
    #[derive(Deserialize)]
    struct Podcast {
        #[serde(default, deserialize_with = "expanded_episode_rows")]
        episodes: Vec<Row>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: Id,
        title: Option<String>,
        audio_track: Option<File>,
    }

    let (files, progress, title) = match &target.episode {
        None => {
            let wire: Item<Book> = decode(body)?;
            wire.check(&target.item, MediaType::Book)?;
            let title = wire.media.metadata.and_then(|metadata| metadata.title);
            (wire.media.tracks, wire.user_media_progress, title)
        }
        Some(id) => {
            let wire: Item<Podcast> = decode(body)?;
            wire.check(&target.item, MediaType::Podcast)?;
            let progress = wire.user_media_progress;
            let mut rows = wire.media.episodes.into_iter().filter(|row| row.id == *id);
            let row = rows.next().ok_or(Error::NotFound)?;
            if rows.next().is_some() {
                return Err(Error::Malformed);
            }
            let file = row.audio_track.ok_or(Error::Unplayable)?;
            let title = row.title.clone();
            let file = File {
                title: row.title.or(file.title),
                ..file
            };
            (vec![file], progress, title)
        }
    };
    if files.is_empty() {
        return Err(Error::Unplayable);
    }
    if files.len() > MAX_ENTRIES {
        return Err(Error::Malformed);
    }
    label(title.as_deref())?;
    let mut ids = HashSet::with_capacity(files.len());
    for file in &files {
        label(file.title.as_deref())?;
        label(file.mime_type.as_deref())?;
        if !ids.insert(&file.ino) {
            return Err(Error::Malformed);
        }
    }
    let size = |file: &File| file.metadata.as_ref()?.size;
    let bytes = files
        .iter()
        .try_fold(0_u64, |sum, file| sum.checked_add(size(file)?));
    // Missing lengths are allowed. Invalid timing must not turn into an
    // unbounded resume, but does not prevent copying the original files.
    let spans: Vec<_> = files
        .iter()
        .map(|file| (file.start_offset, file.duration))
        .collect();
    let valid = |seconds: f64| seconds.is_finite() && seconds >= 0.0;
    let start = progress
        .filter(|_| {
            spans
                .iter()
                .all(|(at, len)| at.is_none_or(valid) && len.is_none_or(valid))
        })
        .and_then(|progress| start(progress, target, &spans));
    let track = |file: File| super::Track {
        id: file.ino,
        title: file.title,
        mime_type: file.mime_type,
    };
    Ok(Files {
        tracks: files.into_iter().map(track).collect(),
        spans,
        bytes,
        start,
        title,
    })
}

/// `files` have their start in the item and their length, in seconds.
fn start(
    progress: serde_json::Value,
    target: &Target,
    files: &[(Option<f64>, Option<f64>)],
) -> Option<Start> {
    let progress: ProgressWire = serde_json::from_value(progress).ok()?;
    let ours = progress.library_item_id == target.item && progress.episode_id == target.episode;
    let time = progress.current_time;
    if !ours || progress.is_finished || !time.is_finite() || time <= 0.0 {
        return None;
    }
    let begins: Option<Vec<f64>> = files.iter().map(|(start, _)| *start).collect();
    let begins = begins.filter(|begins| begins.is_sorted())?;
    let file = begins.iter().rposition(|start| *start <= time)?;
    let begin = begins[file];
    let (_, duration) = files[file];
    // Compare in item time: subtracting the start can put an exact end just
    // inside the file. A cursor below the rounded end still resumes normally.
    if duration.is_some_and(|duration| time >= begin + duration) {
        return None;
    }
    // The cast cannot fail: it saturates, and the player has a limit.
    let milliseconds = ((time - begin) * 1000.0) as u64;
    (file > 0 || milliseconds > 0).then_some(Start { file, milliseconds })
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

#[cfg(test)]
mod page_scalar_tests {
    use super::*;

    #[test]
    fn page_scalar_matches_previous_json_grammar() {
        // Only run the buffering reference decoder on these small fixed inputs.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Previous<'a> {
            Number(u32),
            String(&'a str),
        }
        #[derive(Deserialize)]
        #[serde(transparent)]
        struct Current(#[serde(deserialize_with = "page_value")] u32);

        for (raw, expected) in [
            ("0", Some(0)),
            (" 100 ", Some(100)),
            ("4294967295", Some(u32::MAX)),
            (r#""4294967295""#, Some(u32::MAX)),
            (r#""00000000000000000000000000000042""#, Some(42)),
            (r#""0""#, Some(0)),
            ("4294967296", None),
            (r#""4294967296""#, None),
            ("18446744073709551616", None),
            ("-1", None),
            ("-0", None),
            ("1.0", None),
            ("1e0", None),
            ("01", None),
            (r#""""#, None),
            (r#""+1""#, None),
            (r#""-0""#, None),
            (r#"" 1""#, None),
            (r#""１""#, None),
            (r#""\u0031""#, None),
            ("null", None),
            ("true", None),
            ("[0]", None),
            ("{}", None),
        ] {
            let old = match serde_json::from_slice::<Previous<'_>>(raw.as_bytes()) {
                Ok(Previous::Number(n)) => Some(n),
                Ok(Previous::String(s)) if s.bytes().all(|c| c.is_ascii_digit()) => s.parse().ok(),
                _ => None,
            };
            assert_eq!(old, expected, "previous: {raw}");
            assert_eq!(
                decode::<Current>(raw.as_bytes()).ok().map(|v| v.0),
                expected,
                "current: {raw}"
            );
        }
    }

    #[test]
    fn page_scalar_rejects_containers_before_reading_their_contents() {
        use std::io::Read;

        // A lazy, valid JSON container near the transport cap. Stop even a
        // regressed decoder after 16 bytes instead of allocating the whole tree.
        for (start, end) in [(r#"[""#, r#""]"#), (r#"{"x":""#, r#""}"#)] {
            let mut reader = start
                .as_bytes()
                .chain(std::io::repeat(b'x').take(2_000_000))
                .chain(end.as_bytes())
                .take(16);
            let error =
                page_value(&mut serde_json::Deserializer::from_reader(&mut reader)).unwrap_err();
            assert!(error.is_data());
            assert!(16 - reader.limit() <= 2);
        }

        let library = Id::new("lib").unwrap();
        for raw in [
            r#"{"page":[0,"#,
            r#"{"results":[],"total":0,"page":0,"limit":{"x":"#,
            r#"[[],0,{},1]"#,
            r#"[[],0,0,[1]]"#,
        ] {
            assert_eq!(
                page(raw.as_bytes(), &library, 0, 1).err(),
                Some(Error::Malformed)
            );
        }
    }
}

#[cfg(test)]
mod start_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_position_becomes_a_place_in_a_file() {
        let target = Target::book(Id::new("book-1").unwrap());
        let at = |time: f64, finished: bool| {
            json!({"libraryItemId": "book-1", "episodeId": null, "duration": 60, "progress": 0.5,
                   "currentTime": time, "lastUpdate": 1, "isFinished": finished})
        };
        let files = [(0.0, 20.0), (20.0, 20.0), (40.0, 20.0)];
        let files = files.map(|(start, length)| (Some(start), Some(length)));
        let found = |progress| {
            start(progress, &target, &files).map(|start| (start.file, start.milliseconds))
        };
        assert_eq!(found(at(5.25, false)), Some((0, 5_250)));
        assert_eq!(found(at(20.0, false)), Some((1, 0)));
        assert_eq!(found(at(47.5, false)), Some((2, 7_500)));
        // From the beginning, or nothing usable.
        for progress in [
            at(0.0, false),
            at(47.5, true),
            at(60.0, false),
            at(1e300, false),
            at(-1.0, false),
            json!(null),
            json!({"currentTime": 47.5}),
            json!({"libraryItemId": "book-2", "episodeId": null, "duration": 60, "progress": 0.5,
                   "currentTime": 47.5, "lastUpdate": 1, "isFinished": false}),
        ] {
            assert_eq!(found(progress.clone()), None, "{progress}");
        }
        for files in [[(None, None); 2], [(Some(20.0), None), (Some(0.0), None)]] {
            assert_eq!(start(at(5.0, false), &target, &files), None);
        }
        // Without a length, the last file is taken to be long enough.
        let files = [(Some(0.0), None)];
        let place = start(at(5.0, false), &target, &files).unwrap();
        assert_eq!((place.file, place.milliseconds), (0, 5_000));
    }

    #[test]
    fn a_fractional_file_end_is_not_a_resume_position() {
        let target = Target::book(Id::new("book-1").unwrap());
        let at = |time: f64| {
            json!({"libraryItemId": "book-1", "episodeId": null, "duration": 20.5,
                   "progress": 1, "currentTime": time, "lastUpdate": 1, "isFinished": false})
        };
        let files = [(Some(0.0), Some(20.1)), (Some(20.1), Some(0.4))];
        let found = |time| start(at(time), &target, &files).map(|s| (s.file, s.milliseconds));
        assert_eq!(found(20.1), Some((1, 0)));
        assert_eq!(found(20.5_f64.next_down()), Some((1, 399)));
        assert_eq!(found(20.5), None);
        assert_eq!(found(20.5_f64.next_up()), None);
    }
}
