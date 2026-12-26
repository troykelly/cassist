// SPDX-License-Identifier: Apache-2.0
//! JSON as strict as §8 wants it, and reading fields from it.
//!
//! Why not derived readers: here `48000.0` is an integer and `null` is never a value, not even
//! for a field that may be left out. Derived readers have both the other way round.

use super::{Result, Role, Set, Word};
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::{collections::BTreeMap, ops::RangeInclusive};

/// The levels that an object may have, itself included.
const MAX_LEVELS: usize = 10;

/// Why a connection has to be closed. For the diagnosis, so nothing that came from the other
/// side stands in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub what: What,
    /// The field, if it is one.
    pub field: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// No JSON, too many levels, or a key that comes twice.
    Json,
    /// No object with `type` and `payload`.
    Envelope,
    Missing,
    /// Another type of JSON than the field has, or `null`.
    Type,
    /// Out of its range, too long, or an unknown word.
    Value,
    TooLarge,
    /// A message, or a part of one, that must not come now or from this side.
    Sequence,
    /// A binary message of the wrong form.
    Binary,
}

impl Fault {
    pub(super) const JSON: Self = Self::new(What::Json);
    pub(super) const ENVELOPE: Self = Self::new(What::Envelope);
    pub(super) const TYPE: Self = Self::new(What::Type);
    pub(super) const VALUE: Self = Self::new(What::Value);
    pub(super) const MISSING: Self = Self::new(What::Missing);
    pub(super) const TOO_LARGE: Self = Self::new(What::TooLarge);
    pub(super) const SEQUENCE: Self = Self::new(What::Sequence);
    pub(super) const BINARY: Self = Self::new(What::Binary);

    const fn new(what: What) -> Self {
        Self { what, field: "" }
    }

    /// Names the field, unless one within it is named already.
    pub(super) fn at(self, field: &'static str) -> Self {
        if self.field.is_empty() {
            Self { field, ..self }
        } else {
            self
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Flag(bool),
    /// Every number without a fraction, however it is written. One that is too large becomes the
    /// largest: no field needs more.
    Integer(i64),
    Fraction,
    Text(String),
    List(Vec<Json>),
    Object(Object),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Object(BTreeMap<String, Json>);

impl Json {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = serde_json::Deserializer::from_slice(bytes);
        Tree { levels: MAX_LEVELS }
            .deserialize(&mut reader)
            .and_then(|json| reader.end().map(|()| json))
            .map_err(|_| Fault::JSON)
    }

    pub fn text(&self) -> Result<&str> {
        match self {
            Self::Text(text) => Ok(text),
            _ => Err(Fault::TYPE),
        }
    }

    pub fn list(&self) -> Result<&[Json]> {
        match self {
            Self::List(list) => Ok(list),
            _ => Err(Fault::TYPE),
        }
    }

    pub fn object(&self) -> Result<&Object> {
        match self {
            Self::Object(object) => Ok(object),
            _ => Err(Fault::TYPE),
        }
    }

    /// The `type` and the `payload` of a message.
    pub fn envelope(self) -> Result<(String, Object)> {
        let Self::Object(Object(mut fields)) = self else {
            return Err(Fault::ENVELOPE);
        };
        match (fields.remove("type"), fields.remove("payload")) {
            (Some(Self::Text(kind)), Some(Self::Object(payload))) => Ok((kind, payload)),
            _ => Err(Fault::ENVELOPE),
        }
    }
}

impl Object {
    /// A field that must be there.
    pub fn need<T>(&self, name: &'static str, read: impl FnOnce(&Json) -> Result<T>) -> Result<T> {
        self.may(name, read)?.ok_or(Fault::MISSING.at(name))
    }

    /// A field that can be left out. `null` is not left out.
    pub fn may<T>(
        &self,
        name: &'static str,
        read: impl FnOnce(&Json) -> Result<T>,
    ) -> Result<Option<T>> {
        self.0
            .get(name)
            .map(|json| read(json).map_err(|fault| fault.at(name)))
            .transpose()
    }

    /// A field that can be left out, and whose value need not be known here.
    pub fn known<T>(
        &self,
        name: &'static str,
        read: impl FnOnce(&Json) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        self.may(name, read).map(Option::flatten)
    }

    pub fn leave_out(&mut self, name: &str) {
        self.0.remove(name);
    }

    /// Leaves out all that belongs to roles that are not active.
    pub fn only(&mut self, active: Set<Role>) {
        for role in Role::ALL.iter().filter(|role| !active.has(**role)) {
            let name = role.word().split('@').next().unwrap_or_default();
            self.leave_out(name);
        }
    }

    /// Leaves out an object with a command that nobody offered.
    pub fn only_offered(&mut self, name: &str, is_offered: impl Fn(&str) -> bool) {
        if let Some(Json::Object(Self(inner))) = self.0.get(name) {
            if matches!(inner.get("command"), Some(Json::Text(word)) if !is_offered(word)) {
                self.leave_out(name);
            }
        }
    }

    /// Whether a list has this word.
    pub fn lists(&self, name: &str, word: &str) -> bool {
        matches!(self.0.get(name), Some(Json::List(list))
            if list.iter().any(|one| matches!(one, Json::Text(text) if text == word)))
    }
}

pub fn flag(json: &Json) -> Result<bool> {
    match json {
        Json::Flag(flag) => Ok(*flag),
        _ => Err(Fault::TYPE),
    }
}

pub fn integer(range: RangeInclusive<i64>) -> impl Fn(&Json) -> Result<i64> {
    move |json| match json {
        Json::Integer(number) if range.contains(number) => Ok(*number),
        Json::Integer(_) => Err(Fault::VALUE),
        _ => Err(Fault::TYPE),
    }
}

pub fn whole(json: &Json) -> Result<i64> {
    integer(i64::MIN..=i64::MAX)(json)
}

/// Any integer, moved into the range of an `u32`. For fields to which the specification gives no
/// range: an odd value is no fault there, but fits nothing either.
pub fn small(json: &Json) -> Result<u32> {
    whole(json).map(|number| number.clamp(0, u32::MAX.into()) as u32)
}

/// At least so much. One that is too large becomes the largest.
pub fn from(least: i64) -> impl Fn(&Json) -> Result<u32> {
    move |json| integer(least..=i64::MAX)(json).map(|number| number.min(u32::MAX.into()) as u32)
}

/// So many of them.
pub fn list<T>(
    count: RangeInclusive<usize>,
    read: impl Fn(&Json) -> Result<T>,
) -> impl Fn(&Json) -> Result<Vec<T>> {
    move |json| {
        let list = json.list()?;
        if !count.contains(&list.len()) {
            return Err(Fault::VALUE);
        }
        list.iter().map(&read).collect()
    }
}

/// A text for people, at most so many bytes long, without control characters.
pub fn plain(most: usize) -> impl Fn(&Json) -> Result<String> {
    move |json| {
        let text = json.text()?;
        if text.len() > most {
            return Err(Fault::VALUE);
        }
        Ok(cleaned(text))
    }
}

/// `char::is_control` is exactly the characters that §3 names.
pub fn cleaned(text: &str) -> String {
    text.chars().filter(|one| !one.is_control()).collect()
}

/// Reads one value with so many levels left for objects and lists.
struct Tree {
    levels: usize,
}

impl Tree {
    fn inner<E: Error>(&self) -> std::result::Result<usize, E> {
        self.levels
            .checked_sub(1)
            .ok_or_else(|| E::custom("too many levels"))
    }
}

impl<'de> DeserializeSeed<'de> for Tree {
    type Value = Json;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Json, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Tree {
    type Value = Json;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JSON")
    }

    fn visit_unit<E>(self) -> std::result::Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Json, E> {
        Ok(Json::Flag(value))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Json, E> {
        Ok(Json::Integer(value))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Json, E> {
        Ok(Json::Integer(value.try_into().unwrap_or(i64::MAX)))
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Json, E> {
        Ok(if value.fract() == 0.0 {
            // Stops at the ends of the range by itself.
            Json::Integer(value as i64)
        } else {
            Json::Fraction
        })
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Json, E> {
        Ok(Json::Text(value.to_owned()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> std::result::Result<Json, A::Error> {
        let levels = self.inner()?;
        let mut list = Vec::new();
        while let Some(item) = items.next_element_seed(Tree { levels })? {
            list.push(item);
        }
        Ok(Json::List(list))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> std::result::Result<Json, A::Error> {
        let levels = self.inner()?;
        let mut object = BTreeMap::new();
        while let Some(key) = fields.next_key::<String>()? {
            let value = fields.next_value_seed(Tree { levels })?;
            if object.insert(key, value).is_some() {
                return Err(A::Error::custom("a key comes twice"));
            }
        }
        Ok(Json::Object(Object(object)))
    }
}
