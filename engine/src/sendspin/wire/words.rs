// SPDX-License-Identifier: Apache-2.0
//! Fixed words, and sets of them.

use super::{Fault, Json, Result};
use serde::{Serialize, Serializer};
use std::marker::PhantomData;

/// One of a fixed list of words.
pub trait Word: Copy + PartialEq + std::fmt::Debug + 'static {
    const ALL: &'static [Self];

    fn word(self) -> &'static str;

    fn of(word: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|one| one.word() == word)
    }

    /// Any other word is a value out of range (§8), unless the field has a rule of its own.
    fn read(json: &Json) -> Result<Self> {
        Self::of(json.text()?).ok_or(Fault::VALUE)
    }

    /// `None` for a word that is not known here, where the field has that rule.
    fn known(json: &Json) -> Result<Option<Self>> {
        json.text().map(Self::of)
    }
}

macro_rules! words {
    ($(#[$about:meta])* pub enum $name:ident {
        $($(#[$note:meta])* $one:ident = $word:literal),+ $(,)?
    }) => {
        $(#[$about])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$note])* $one),+
        }

        impl $crate::sendspin::wire::Word for $name {
            const ALL: &'static [Self] = &[$(Self::$one),+];

            fn word(self) -> &'static str {
                match self {
                    $(Self::$one => $word),+
                }
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str($crate::sendspin::wire::Word::word(*self))
            }
        }
    };
}
pub(super) use words;

/// Some of the words, each at most once, without an order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Set<W>(u16, PhantomData<W>);

impl<W> Default for Set<W> {
    fn default() -> Self {
        Self(0, PhantomData)
    }
}

impl<W: Word> Set<W> {
    pub fn of(words: &[W]) -> Self {
        let mut set = Self::default();
        for word in words {
            set.add(*word);
        }
        set
    }

    fn bit(word: W) -> u16 {
        let place = W::ALL.iter().position(|one| *one == word);
        1 << place.expect("each word is in its list")
    }

    pub fn has(self, word: W) -> bool {
        self.0 & Self::bit(word) != 0
    }

    pub fn add(&mut self, word: W) {
        self.0 |= Self::bit(word);
    }

    pub fn remove(&mut self, word: W) {
        self.0 &= !Self::bit(word);
    }

    /// Those that are in both.
    pub fn both(self, other: Self) -> Self {
        Self(self.0 & other.0, PhantomData)
    }

    /// Those that are only in this one.
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0, PhantomData)
    }

    /// Those that are in one of them, or in both.
    pub fn either(self, other: Self) -> Self {
        Self(self.0 | other.0, PhantomData)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = W> {
        W::ALL.iter().copied().filter(move |word| self.has(*word))
    }

    /// Leaves out words that are not known here.
    pub(super) fn known(json: &Json) -> Result<Self> {
        let mut set = Self::default();
        for word in json.list()? {
            if let Some(word) = W::of(word.text()?) {
                set.add(word);
            }
        }
        Ok(set)
    }

    /// Refuses words that are not known here.
    pub(super) fn fixed(json: &Json) -> Result<Self> {
        let mut set = Self::default();
        for word in json.list()? {
            set.add(W::read(word)?);
        }
        Ok(set)
    }

    /// Refuses words that are not known here, and any that comes twice.
    pub(super) fn unique(json: &Json) -> Result<Self> {
        let set = Self::fixed(json)?;
        if set.iter().count() == json.list()?.len() {
            Ok(set)
        } else {
            Err(Fault::VALUE)
        }
    }
}

impl<W: Word> std::fmt::Debug for Set<W> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_set().entries(self.iter()).finish()
    }
}

impl<W: Word> Serialize for Set<W> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter().map(Word::word))
    }
}
