// SPDX-License-Identifier: Apache-2.0
//! The addresses that Cassist has in Open Sound Control. See `engine/osc.md`.
//!
//! Each value is told at the same address at which it is set, as controllers with moving
//! faders expect it. Whatever is not in this file cannot be reached: no pairing, no setup, no
//! secrets, no network addresses.

use super::{matches, parse, Arg, Message};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, PoisonError},
};

/// More than that in one message is rather a mistake in its pattern.
const MAX_MATCHES: usize = 64;
/// Memory for messages that wait for their time, and for how long at most, in seconds.
const MAX_LATER_BYTES: usize = 64 * 1024;
const MAX_AHEAD: u64 = 60;
/// Bytes of an address that is told back.
const MAX_TOLD: usize = 256;
/// In tenths of a decibel.
const GAIN: std::ops::RangeInclusive<f64> = -900.0..=120.0;
const MAX_FADE_SECONDS: f64 = 600.0;

/// What a controller can see. Ids consist of letters, digits, `-` and `_`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub inputs: Vec<Input>,
    pub outputs: Vec<Output>,
    pub groups: Vec<Group>,
    pub routes: Vec<Route>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub id: String,
    pub name: String,
    /// Such as `playing` or `paused`.
    pub state: &'static str,
    /// Only a player can be played, paused and so on.
    pub is_player: bool,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub is_available: bool,
    /// From 0 to 1. `None` if it has none, and then there is no address for it.
    pub volume: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub volume: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub from: String,
    pub to: String,
    /// In tenths of a decibel.
    pub gain: i16,
    pub is_muted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Play,
    Pause,
    Next,
    Previous,
    Stop,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Transport {
        input: String,
        action: Transport,
    },
    Seek {
        input: String,
        ms: u64,
    },
    Volume {
        /// An output or a group.
        to: String,
        volume: f32,
    },
    /// Exactly these on this output or group.
    Sources {
        to: String,
        from: Vec<String>,
    },
    /// Refused if something else plays there.
    Connect {
        from: String,
        to: String,
    },
    Disconnect {
        from: String,
        to: String,
    },
    Gain {
        from: String,
        to: String,
        gain: i16,
    },
    Mute {
        from: String,
        to: String,
        is_muted: bool,
    },
    Fade {
        from: String,
        to: String,
        gain: i16,
        ms: u32,
    },
}

/// The one place in the engine that carries out commands.
pub trait Router: Send + Sync {
    /// The same one again as long as nothing has changed, so that nobody makes anything of it
    /// twice.
    fn state(&self) -> Arc<State>;
    /// Takes it, or refuses it with a word such as `output_busy`. Must not wait for a device.
    fn apply(&self, command: Command) -> Result<(), &'static str>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    View,
    Control,
}

type Value = Vec<Arg<'static>>;
/// Shared by all who get it.
pub type Packet = Arc<[u8]>;

/// Everything that can be told about one state. Made once for all who listen, with each
/// message as it is sent.
#[derive(Default)]
struct Told {
    /// By address. Titles are apart, for those who may not have them.
    packets: BTreeMap<String, Packet>,
    titles: BTreeMap<String, Packet>,
}

/// Keeps what was made for the state that is there now.
pub struct Teller {
    router: Arc<dyn Router>,
    last: Mutex<Option<(Arc<State>, Arc<Told>)>>,
}

impl Teller {
    pub fn new(router: Arc<dyn Router>) -> Self {
        let last = Mutex::default();
        Self { router, last }
    }

    fn router(&self) -> &dyn Router {
        &*self.router
    }

    fn told(&self) -> Arc<Told> {
        let state = self.router.state();
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, told)) = last.as_ref().filter(|(of, _)| Arc::ptr_eq(of, &state)) {
            return Arc::clone(told);
        }
        let told = Arc::new(Told::new(&state));
        *last = Some((state, Arc::clone(&told)));
        told
    }
}

/// One sender: a computer over UDP, or one TCP connection. It never answers by itself: what it
/// has to say is collected until somebody asks for it, so that many requests are one answer.
pub struct Session {
    access: Access,
    with_titles: bool,
    is_subscribed: bool,
    /// Asked for the whole state, and did not get it yet.
    wants_all: bool,
    /// Something can have changed since `told`.
    has_news: bool,
    /// What it was told last, whether it subscribed or only asked once.
    told: Option<Arc<Told>>,
    /// The first one since the last answer.
    refusal: Option<Packet>,
    /// Bundles that are not due yet, the earliest first, with their size in memory.
    later: VecDeque<Later>,
    later_bytes: usize,
}

struct Later {
    due: u64,
    bytes: usize,
    messages: Vec<(String, Value)>,
}

/// What has to be told to somebody who knows the first ones.
fn changes(
    told: &BTreeMap<String, Packet>,
    packets: &BTreeMap<String, Packet>,
    out: &mut Vec<Packet>,
) {
    let gone = told
        .keys()
        .filter(|address| !packets.contains_key(*address));
    out.extend(gone.filter_map(|address| Some(write(address, value_when_gone(address)?))));
    let changed = packets
        .iter()
        .filter(|(address, packet)| told.get(*address) != Some(packet));
    out.extend(changed.map(|(_, packet)| packet.clone()));
}

impl Session {
    pub fn new(access: Access, with_titles: bool) -> Self {
        Self {
            access,
            with_titles,
            is_subscribed: false,
            wants_all: false,
            has_news: false,
            told: None,
            refusal: None,
            later: VecDeque::new(),
            later_bytes: 0,
        }
    }

    pub fn wants_all(&self) -> bool {
        self.wants_all
    }

    /// Whether there is something to say, apart from the whole state.
    pub fn wants_to_speak(&self) -> bool {
        self.refusal.is_some() || self.has_changes()
    }

    /// Without having been told the whole state, changes alone would only confuse.
    fn has_changes(&self) -> bool {
        self.is_subscribed && self.has_news && self.told.is_some()
    }

    /// The router has another state.
    pub fn notice(&mut self) {
        self.has_news = true;
    }

    /// When the next bundle is due, as in NTP.
    pub fn next_due(&self) -> Option<u64> {
        self.later.front().map(|later| later.due)
    }

    /// Takes a packet. `now` is the time as in NTP.
    pub fn take(&mut self, packet: &[u8], now: u64, teller: &Teller) {
        let Some(bundles) = parse(packet) else {
            self.refuse("", "packet_invalid");
            return;
        };
        for bundle in bundles {
            match bundle.time.filter(|time| *time > now) {
                None => {
                    for message in &bundle.messages {
                        self.run(message.address, &message.args, teller.router());
                    }
                }
                Some(time) if time - now > MAX_AHEAD << 32 => self.refuse("", "too_far_ahead"),
                Some(due) => self.keep(due, &bundle.messages),
            }
        }
    }

    fn keep(&mut self, due: u64, messages: &[Message<'_>]) {
        let bytes = size_of::<Later>() + messages.iter().map(bytes_of).sum::<usize>();
        if self.later_bytes + bytes > MAX_LATER_BYTES {
            self.refuse("", "too_many");
            return;
        }
        let messages = messages.iter().map(|message| {
            let args = message.args.iter().map(owned).collect();
            (message.address.to_owned(), args)
        });
        let later = Later {
            due,
            bytes,
            messages: messages.collect(),
        };
        self.later_bytes += bytes;
        let at = self.later.partition_point(|other| other.due <= due);
        self.later.insert(at, later);
    }

    /// Carries out what is due by now.
    pub fn run_due(&mut self, now: u64, teller: &Teller) {
        while self.next_due().is_some_and(|due| due <= now) {
            let later = self.later.pop_front().expect("one is due");
            self.later_bytes -= later.bytes;
            for (address, args) in later.messages {
                self.run(&address, &args, teller.router());
            }
        }
    }

    fn refuse(&mut self, address: &str, reason: &str) {
        // No address here is longer. A long one would only make a flood of its own.
        let mut end = address.len().min(MAX_TOLD);
        while !address.is_char_boundary(end) {
            end -= 1;
        }
        let address = &address[..end];
        self.refusal.get_or_insert_with(|| {
            let args = vec![text(address), text(reason)];
            write("/cassist/error", args)
        });
    }

    /// All that there is to say now: a refusal, and the whole state if it was asked for and
    /// `may_tell_all`, or else what has changed.
    pub fn answer(&mut self, teller: &Teller, may_tell_all: bool) -> Vec<Packet> {
        let mut packets = Vec::from_iter(self.refusal.take());
        let tells_all = self.wants_all && may_tell_all;
        if !tells_all && !self.has_changes() {
            return packets;
        }
        if tells_all {
            self.told = None;
            self.wants_all = false;
        }
        self.has_news = false;
        let news = teller.told();
        let before = self.told.replace(Arc::clone(&news)).unwrap_or_default();
        if !Arc::ptr_eq(&before, &news) {
            changes(&before.packets, &news.packets, &mut packets);
            if self.with_titles {
                changes(&before.titles, &news.titles, &mut packets);
            }
        }
        packets
    }

    fn run(&mut self, address: &str, args: &[Arg<'_>], router: &dyn Router) {
        let is_wanted = is_pressed(args);
        match address {
            "/cassist/subscribe" | "/cassist/state" if is_wanted => {
                self.is_subscribed |= address == "/cassist/subscribe";
                self.wants_all = true;
                self.has_news = true;
                return;
            }
            "/cassist/unsubscribe" if is_wanted => {
                self.is_subscribed = false;
                return;
            }
            "/cassist/subscribe" | "/cassist/unsubscribe" | "/cassist/state" => return,
            _ => {}
        }
        if self.access != Access::Control {
            self.refuse(address, "not_allowed");
            return;
        }
        match commands(address, args, &router.state()) {
            Err(reason) => self.refuse(address, reason),
            Ok(commands) => {
                for command in commands {
                    if let Err(reason) = router.apply(command) {
                        self.refuse(address, reason);
                    }
                }
            }
        }
    }
}

/// About what it takes in memory while it waits.
fn bytes_of(message: &Message<'_>) -> usize {
    let texts = message.args.iter().map(|arg| match arg {
        Arg::Text(text) => text.len(),
        _ => 0,
    });
    let fixed = size_of::<(String, Value)>() + message.args.len() * size_of::<Arg<'_>>();
    fixed + message.address.len() + texts.sum::<usize>()
}

fn owned(arg: &Arg<'_>) -> Arg<'static> {
    match arg {
        Arg::Int(number) => Arg::Int(*number),
        Arg::Long(number) => Arg::Long(*number),
        Arg::Float(number) => Arg::Float(*number),
        Arg::Double(number) => Arg::Double(*number),
        Arg::Text(text) => Arg::Text(text.clone().into_owned().into()),
        Arg::Bool(is_true) => Arg::Bool(*is_true),
        Arg::Bang => Arg::Bang,
        Arg::Nil => Arg::Nil,
        // No address takes one, but the others keep their places.
        Arg::Blob(_) => Arg::Blob(&[]),
    }
}

fn write(address: &str, args: Value) -> Packet {
    Message { address, args }.write().into()
}

fn text(text: &str) -> Arg<'static> {
    Arg::Text(text.to_owned().into())
}

fn flag(is_on: bool) -> Value {
    vec![Arg::Int(is_on.into())]
}

impl Told {
    fn new(state: &State) -> Self {
        let mut told = Self::default();
        let Self { packets, titles } = &mut told;
        let mut add = |address: String, value: Value| {
            let packet = write(&address, value);
            packets.insert(address, packet);
        };
        for input in &state.inputs {
            let at = format!("/cassist/input/{}", input.id);
            add(format!("{at}/name"), vec![text(&input.name)]);
            add(format!("{at}/state"), vec![text(input.state)]);
            // For a lamp in a button.
            add(format!("{at}/playing"), flag(input.state == "playing"));
            let title = text(input.title.as_deref().unwrap_or_default());
            let address = format!("{at}/title");
            let packet = write(&address, vec![title]);
            titles.insert(address, packet);
        }
        let ends = state.outputs.iter().map(|output| {
            let is_available = Some(output.is_available);
            (
                "output",
                &output.id,
                &output.name,
                output.volume,
                is_available,
            )
        });
        let groups = state.groups.iter();
        let groups = groups.map(|group| ("group", &group.id, &group.name, group.volume, None));
        for (kind, id, name, volume, is_available) in ends.chain(groups) {
            let at = format!("/cassist/{kind}/{id}");
            add(format!("{at}/name"), vec![text(name)]);
            if let Some(is_available) = is_available {
                add(format!("{at}/available"), flag(is_available));
                let routes = state.routes.iter().filter(|route| route.to == *id);
                let mut sources: Value = routes.map(|route| text(&route.from)).collect();
                if sources.is_empty() {
                    sources.push(text(""));
                }
                add(format!("{at}/source"), sources);
            }
            if let Some(volume) = volume {
                add(format!("{at}/volume"), vec![Arg::Float(volume)]);
            }
        }
        for route in &state.routes {
            let at = format!("/cassist/route/{}/{}", route.from, route.to);
            add(format!("{at}/on"), flag(true));
            add(format!("{at}/mute"), flag(route.is_muted));
            let gain = f32::from(route.gain) / 10.0;
            add(format!("{at}/gain"), vec![Arg::Float(gain)]);
        }
        told
    }
}

/// So that a lamp goes out when its input, output or route is removed.
fn value_when_gone(address: &str) -> Option<Value> {
    match address.rsplit('/').next()? {
        "on" | "playing" | "available" => Some(flag(false)),
        "state" => Some(vec![text("removed")]),
        _ => None,
    }
}

/// Buttons send 1 when they are pressed and 0 when they are released. Without an argument,
/// it is pressed too.
fn is_pressed(args: &[Arg<'_>]) -> bool {
    match args {
        [] | [Arg::Bang | Arg::Nil, ..] => true,
        [arg, ..] => arg.number().is_some_and(|number| number != 0.0),
    }
}

const INVALID: &str = "value_invalid";

fn number(args: &[Arg<'_>], range: std::ops::RangeInclusive<f64>) -> Result<f64, &'static str> {
    let number = args.first().and_then(Arg::number);
    number
        .filter(|number| range.contains(number))
        .ok_or(INVALID)
}

fn gain(args: &[Arg<'_>]) -> Result<i16, &'static str> {
    let decibels = args.first().and_then(Arg::number).ok_or(INVALID)?;
    let tenths = (decibels * 10.0).round();
    GAIN.contains(&tenths)
        .then_some(tenths as i16)
        .ok_or(INVALID)
}

fn on_or_off(args: &[Arg<'_>]) -> Result<bool, &'static str> {
    Ok(number(args, f64::MIN..=f64::MAX)? != 0.0)
}

/// What a message does, at every address that its pattern matches.
fn commands(pattern: &str, args: &[Arg<'_>], state: &State) -> Result<Vec<Command>, &'static str> {
    const UNKNOWN: &str = "address_unknown";
    let parts: Vec<&str> = pattern.split('/').skip(1).collect();
    let mut commands = Vec::new();
    let mut is_known = false;
    let mut add = |command: Result<Option<Command>, &'static str>| {
        is_known = true;
        commands.extend(command?);
        match commands.len() > MAX_MATCHES {
            true => Err("too_many"),
            false => Ok(()),
        }
    };
    match parts[..] {
        [root, kind, id, method] if matches(root, "cassist") => {
            let players = state.inputs.iter().filter(|input| input.is_player);
            if matches(kind, "input") {
                for input in players.filter(|input| matches(id, &input.id)) {
                    for name in ["play", "pause", "next", "previous", "stop", "seek"] {
                        if matches(method, name) {
                            add(on_player(&input.id, name, args))?;
                        }
                    }
                }
            }
            let outputs = state.outputs.iter();
            let outputs = outputs.map(|output| ("output", &output.id, output.volume));
            let groups = state.groups.iter();
            let groups = groups.map(|group| ("group", &group.id, group.volume));
            for (its_kind, to, volume) in outputs.chain(groups) {
                if !matches(kind, its_kind) || !matches(id, to) {
                    continue;
                }
                let to = || to.clone();
                if volume.is_some() && matches(method, "volume") {
                    // Never louder than meant: 40 is no volume, and not the highest one.
                    let volume = number(args, 0.0..=1.0)? as f32;
                    add(Ok(Some(Command::Volume { to: to(), volume })))?;
                }
                if matches(method, "source") {
                    let from = sources(args)?;
                    add(Ok(Some(Command::Sources { to: to(), from })))?;
                }
            }
        }
        [root, kind, from, to, method] if matches(root, "cassist") && matches(kind, "route") => {
            // Each id is compared only once, and not once for each pair or route.
            let inputs = state.inputs.iter().map(|input| &input.id);
            let mut from_ids: BTreeSet<_> = inputs.collect();
            from_ids.extend(state.routes.iter().map(|route| &route.from));
            from_ids.retain(|id| matches(from, id));
            let outputs = state.outputs.iter().map(|output| &output.id);
            let mut to_ids: BTreeSet<_> = outputs.collect();
            to_ids.extend(state.groups.iter().map(|group| &group.id));
            to_ids.retain(|id| matches(to, id));
            let (from, to) = (from_ids, to_ids);
            if matches(method, "on") {
                for (from, to) in from
                    .iter()
                    .flat_map(|from| to.iter().map(move |to| (from, to)))
                {
                    let (from, to) = (from.to_string(), to.to_string());
                    add(on_or_off(args).map(|is_on| {
                        Some(match is_on {
                            true => Command::Connect { from, to },
                            false => Command::Disconnect { from, to },
                        })
                    }))?;
                }
            }
            for route in &state.routes {
                if !from.contains(&route.from) || !to.contains(&route.to) {
                    continue;
                }
                for name in ["gain", "mute", "fade"] {
                    if matches(method, name) {
                        add(on_route(route, name, args).map(Some))?;
                    }
                }
            }
        }
        _ => {}
    }
    match is_known {
        true => Ok(commands),
        false => Err(UNKNOWN),
    }
}

fn on_route(route: &Route, name: &str, args: &[Arg<'_>]) -> Result<Command, &'static str> {
    let (from, to) = (route.from.clone(), route.to.clone());
    Ok(match name {
        "gain" => Command::Gain {
            from,
            to,
            gain: gain(args)?,
        },
        "mute" => Command::Mute {
            from,
            to,
            is_muted: on_or_off(args)?,
        },
        _ => {
            let gain = gain(args)?;
            let seconds = number(&args[1..], 0.0..=MAX_FADE_SECONDS)?;
            let ms = (seconds * 1_000.0).round() as u32;
            Command::Fade { from, to, gain, ms }
        }
    })
}

fn on_player(id: &str, name: &str, args: &[Arg<'_>]) -> Result<Option<Command>, &'static str> {
    let input = id.to_owned();
    let action = match name {
        "play" => Transport::Play,
        "pause" => Transport::Pause,
        "next" => Transport::Next,
        "previous" => Transport::Previous,
        "stop" => Transport::Stop,
        _ => {
            let seconds = number(args, 0.0..=1e9)?;
            let ms = (seconds * 1_000.0).round() as u64;
            return Ok(Some(Command::Seek { input, ms }));
        }
    };
    Ok(is_pressed(args).then_some(Command::Transport { input, action }))
}

/// Ids of inputs. One empty text means none, so that a message without arguments cannot
/// silence a room by mistake.
fn sources(args: &[Arg<'_>]) -> Result<Vec<String>, &'static str> {
    let ids = args.iter().map(|arg| match arg {
        Arg::Text(id) => Ok(id.clone().into_owned()),
        _ => Err(INVALID),
    });
    let ids = ids.collect::<Result<Vec<String>, _>>()?;
    match &ids[..] {
        [] => Err(INVALID),
        [only] if only.is_empty() => Ok(Vec::new()),
        _ if ids.iter().any(String::is_empty) => Err(INVALID),
        _ => Ok(ids),
    }
}

#[cfg(test)]
mod tests;
