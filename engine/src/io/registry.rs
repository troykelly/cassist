// SPDX-License-Identifier: Apache-2.0
use super::{Control, Format, Input, Output, Reason};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

/// Both sides of one input or output. Dropping `stream` ends it and frees all that it holds,
/// also while somebody still has `control`, which then only says so. The core never drops it
/// on the thread of the renderer.
pub struct Opened<T: ?Sized> {
    pub stream: Box<T>,
    pub control: Arc<dyn Control>,
}

/// Makes inputs of one kind.
pub trait InputKind: Send + Sync {
    /// Begins to connect and returns at once, with `Starting`. Fails only for what is known
    /// without asking anybody: wrong settings, or something that exists once on this computer
    /// and is taken, such as a port. Take that here. The settings are of this kind alone;
    /// they can hold secrets, so never log them.
    fn open(&self, settings: &Value) -> Result<Opened<dyn Input>, Reason>;
}

/// Makes outputs of one kind.
pub trait OutputKind: Send + Sync {
    /// The same. `format` is what the core would like to give. An output that needs another
    /// one says so in its own `format`, and gets that if the core can convert it.
    fn open(&self, settings: &Value, format: Format) -> Result<Opened<dyn Output>, Reason>;
    /// Whether it takes a device from others, such as a speaker that somebody else could use.
    /// Then the core opens it only when an input that plays is routed to it, by somebody's
    /// wish, and drops it after that. All others stay open while they are enabled.
    fn takes_a_device(&self) -> bool {
        false
    }
}

const UNKNOWN: Reason = Reason::new("kind_unknown");

/// All kinds that this engine has, each under its own word.
#[derive(Default)]
pub struct Registry {
    inputs: BTreeMap<&'static str, Box<dyn InputKind>>,
    outputs: BTreeMap<&'static str, Box<dyn OutputKind>>,
}

impl Registry {
    /// With every kind of `kinds/`.
    pub fn new() -> Self {
        let mut registry = Self::default();
        super::kinds::register(&mut registry);
        registry
    }

    /// Panics if the word is taken: two kinds are never one.
    pub fn add_input(&mut self, kind: Reason, maker: impl InputKind + 'static) {
        let before = self.inputs.insert(kind.word(), Box::new(maker));
        assert!(before.is_none(), "two inputs of one kind");
    }

    pub fn add_output(&mut self, kind: Reason, maker: impl OutputKind + 'static) {
        let before = self.outputs.insert(kind.word(), Box::new(maker));
        assert!(before.is_none(), "two outputs of one kind");
    }

    pub fn inputs(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.inputs.keys().copied()
    }

    pub fn outputs(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.outputs.keys().copied()
    }

    pub fn open_input(&self, kind: &str, settings: &Value) -> Result<Opened<dyn Input>, Reason> {
        self.inputs.get(kind).ok_or(UNKNOWN)?.open(settings)
    }

    pub fn open_output(
        &self,
        kind: &str,
        settings: &Value,
        format: Format,
    ) -> Result<Opened<dyn Output>, Reason> {
        self.outputs
            .get(kind)
            .ok_or(UNKNOWN)?
            .open(settings, format)
    }

    pub fn takes_a_device(&self, kind: &str) -> bool {
        self.outputs
            .get(kind)
            .is_some_and(|kind| kind.takes_a_device())
    }
}
