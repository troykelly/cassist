//! Book-only native paging and metadata evidence. No library-wide facet cache.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BookSort {
    Title,
    Author,
    PublishedYear,
    Added,
}

impl BookSort {
    fn key(self) -> &'static str {
        match self {
            Self::Title => "media.metadata.title",
            Self::Author => "media.metadata.authorName",
            Self::PublishedYear => "media.metadata.publishedYear",
            Self::Added => "addedAt",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BookProgress {
    NotStarted,
    InProgress,
    Finished,
}

/// Provider-side single predicate; the caller must bind the value to an
/// authorized browse scope before accepting it from a controller.
pub enum BookFilter<'a> {
    Genre(&'a str),
    Author(&'a Id),
    Series(&'a Id),
    Narrator(&'a str),
    Language(&'a str),
    Publisher(&'a str),
    PublishedDecade(u16),
    Progress(BookProgress),
}

impl BookFilter<'_> {
    fn encode(&self) -> Result<String, Error> {
        let decade;
        let (group, value) = match self {
            Self::Genre(v) => ("genres", *v),
            Self::Author(v) => ("authors", v.as_str()),
            Self::Series(v) => ("series", v.as_str()),
            Self::Narrator(v) => ("narrators", *v),
            Self::Language(v) => ("languages", *v),
            Self::Publisher(v) => ("publishers", *v),
            Self::PublishedDecade(v) if *v < 3000 && *v % 10 == 0 => {
                decade = v.to_string();
                ("publishedDecades", decade.as_str())
            }
            Self::PublishedDecade(_) => return Err(Error::Page),
            Self::Progress(v) => (
                "progress",
                match v {
                    BookProgress::NotStarted => "not-started",
                    BookProgress::InProgress => "in-progress",
                    BookProgress::Finished => "finished",
                },
            ),
        };
        if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
            return Err(Error::Page);
        }
        Ok(format!("{group}.{}", STANDARD.encode(value)))
    }
}

/// Allowlisted metadata from an authorized page, not a complete category
/// inventory. Missing or ambiguous values never manufacture a category.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookFields {
    pub title: Option<String>,
    pub title_ignore_prefix: Option<String>,
    pub author_name: Option<String>,
    pub series_name: Option<String>,
    pub narrator_name: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    pub language: Option<String>,
    pub publisher: Option<String>,
    published_year: Option<String>,
}

impl BookFields {
    pub fn publication_year(&self) -> Option<u16> {
        let raw = self.published_year.as_deref()?;
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse().ok().filter(|y| (1..3000).contains(y))
    }

    pub fn publication_decade(&self) -> Option<u16> {
        self.publication_year().map(|y| y / 10 * 10)
    }

    fn validate(&self) -> Result<(), Error> {
        for field in [
            &self.title,
            &self.title_ignore_prefix,
            &self.author_name,
            &self.series_name,
            &self.narrator_name,
            &self.language,
            &self.publisher,
            &self.published_year,
        ] {
            if field.as_ref().is_some_and(|s| s.len() > 4096) {
                return Err(Error::Malformed);
            }
        }
        if self.genres.len() > 256 || self.genres.iter().any(|s| s.len() > 4096) {
            return Err(Error::Malformed);
        }
        Ok(())
    }
}

pub struct BookRow {
    pub id: Id,
    pub fields: BookFields,
    pub added_at_ms: Option<u64>,
    pub unavailable: bool,
}

pub struct BookPage {
    pub rows: Vec<BookRow>,
    /// Provider total for this exact predicate only, never a category count.
    pub total: u32,
    pub next_page: Option<u32>,
}

/// Exact values observed on this page only. This is positive evidence,
/// not an exhaustive list, and does not attach counts to values.
pub struct ObservedBookCategories<'a> {
    pub genres: BTreeSet<&'a str>,
    pub languages: BTreeSet<&'a str>,
    pub publishers: BTreeSet<&'a str>,
    pub publication_years: BTreeSet<u16>,
    pub publication_decades: BTreeSet<u16>,
}

fn usable_value(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

impl BookPage {
    pub fn observed_categories(&self) -> ObservedBookCategories<'_> {
        let fields = self.rows.iter().map(|r| &r.fields);
        let publication_years: BTreeSet<_> = fields
            .clone()
            .filter_map(BookFields::publication_year)
            .collect();
        ObservedBookCategories {
            genres: fields
                .clone()
                .flat_map(|f| f.genres.iter().map(String::as_str))
                .filter(|v| usable_value(v))
                .collect(),
            languages: fields
                .clone()
                .filter_map(|f| f.language.as_deref())
                .filter(|v| usable_value(v))
                .collect(),
            publishers: fields
                .filter_map(|f| f.publisher.as_deref())
                .filter(|v| usable_value(v))
                .collect(),
            publication_decades: publication_years.iter().map(|y| y / 10 * 10).collect(),
            publication_years,
        }
    }
}

/// Exact relationships on one authorized book. IDs remain engine-local.
#[derive(Deserialize)]
pub struct BookCredit {
    pub id: Id,
    pub name: String,
}

#[derive(Deserialize)]
pub struct BookRelationships {
    pub authors: Vec<BookCredit>,
    pub series: Vec<BookCredit>,
    pub narrators: Vec<String>,
}

#[derive(Deserialize)]
struct RelationshipMedia {
    metadata: BookRelationships,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelationshipItem {
    id: Id,
    library_id: Id,
    media_type: MediaType,
    media: RelationshipMedia,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: Id,
    library_id: Id,
    media_type: MediaType,
    added_at: Option<u64>,
    #[serde(default)]
    is_missing: bool,
    #[serde(default)]
    is_invalid: bool,
    media: Media,
}

#[derive(Deserialize)]
struct Media {
    metadata: BookFields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    results: Vec<Row>,
    total: u32,
    #[serde(deserialize_with = "super::wire::page_value")]
    page: u32,
    #[serde(deserialize_with = "super::wire::page_value")]
    limit: u32,
    sort_by: String,
    sort_desc: bool,
    filter_by: Option<String>,
    media_type: MediaType,
    minified: bool,
    collapseseries: bool,
}

impl Client {
    /// Explicit per-item lookup; never fan out automatically from a page.
    pub async fn book_relationships(
        &self,
        library: &Id,
        item: &Id,
    ) -> Result<BookRelationships, Error> {
        let _permit = self.acquire()?;
        let bytes = self
            .request(
                self.endpoint(&format!("items/{}", item.as_str()), Some("expanded=1")),
                None,
            )
            .await?;
        let response: RelationshipItem = wire::decode(&bytes)?;
        if response.media_type != MediaType::Book {
            return Err(Error::Unsupported);
        }
        if response.id != *item || response.library_id != *library {
            return Err(Error::Malformed);
        }
        let fields = response.media.metadata;
        for group in [&fields.authors, &fields.series] {
            let mut ids = HashSet::with_capacity(group.len().min(256));
            if group.len() > 256
                || group
                    .iter()
                    .any(|c| !usable_value(&c.name) || !ids.insert(&c.id))
            {
                return Err(Error::Malformed);
            }
        }
        if fields.narrators.len() > 256 || fields.narrators.iter().any(|v| !usable_value(v)) {
            return Err(Error::Malformed);
        }
        Ok(fields)
    }

    /// One authenticated page. Server pagination is not a stable snapshot.
    /// Suggestions may use only returned row evidence; never `/filterdata`,
    /// which is cached per library rather than per user in ABS v2.39.
    pub async fn book_page(
        &self,
        library: &Id,
        page: u32,
        limit: u32,
        sort: BookSort,
        descending: bool,
        filter: Option<BookFilter<'_>>,
    ) -> Result<BookPage, Error> {
        if !(1..=MAX_PAGE_SIZE).contains(&limit) || page > i32::MAX as u32 / limit {
            return Err(Error::Page);
        }
        let encoded = filter.as_ref().map(BookFilter::encode).transpose()?;
        let _permit = self.acquire()?;
        let mut url = self.endpoint(&format!("libraries/{}/items", library.as_str()), None);
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("limit", &limit.to_string())
                .append_pair("page", &page.to_string())
                .append_pair("minified", "1")
                .append_pair("sort", sort.key())
                .append_pair("desc", if descending { "1" } else { "0" });
            if let Some(value) = encoded.as_deref() {
                q.append_pair("filter", value);
            }
        }
        let bytes = self.request(url, None).await?;
        let response: Response = wire::decode(&bytes)?;
        if response.media_type != MediaType::Book {
            return Err(Error::Unsupported);
        }
        let offset = u64::from(page) * u64::from(limit);
        let expected = u64::from(response.total)
            .saturating_sub(offset)
            .min(u64::from(limit));
        if response.page != page
            || response.limit != limit
            || response.results.len() as u64 != expected
            || response.sort_by != sort.key()
            || response.sort_desc != descending
            || response.filter_by != encoded
            || !response.minified
            || response.collapseseries
        {
            return Err(Error::Malformed);
        }
        let mut ids = HashSet::with_capacity(response.results.len());
        let mut rows = Vec::with_capacity(response.results.len());
        for row in response.results {
            if row.library_id != *library
                || row.media_type != MediaType::Book
                || !ids.insert(row.id.clone())
            {
                return Err(Error::Malformed);
            }
            row.media.metadata.validate()?;
            // Verify predicates for which minified metadata provides exact evidence.
            let fields = row.media.metadata;
            let matches = match filter.as_ref() {
                Some(BookFilter::Genre(v)) => fields.genres.iter().any(|g| g == v),
                Some(BookFilter::Language(v)) => fields.language.as_deref() == Some(*v),
                Some(BookFilter::Publisher(v)) => fields.publisher.as_deref() == Some(*v),
                Some(BookFilter::PublishedDecade(v)) => fields.publication_decade() == Some(*v),
                _ => true, // IDs, narrator arrays and progress are absent in minified rows.
            };
            if !matches {
                return Err(Error::Malformed);
            }
            rows.push(BookRow {
                id: row.id,
                fields,
                added_at_ms: row.added_at,
                unavailable: row.is_missing || row.is_invalid,
            });
        }
        Ok(BookPage {
            rows,
            total: response.total,
            next_page: (offset + expected < u64::from(response.total)).then(|| page + 1),
        })
    }
}
