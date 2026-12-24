// SPDX-License-Identifier: Apache-2.0
//! The addresses that Cassist has in Open Sound Control. See `engine/osc.md`.
//!
//! Each value is told at the same address at which it is set, as controllers with moving
//! faders expect it. Whatever is not in this file cannot be reached: no pairing, no setup, no
//! secrets, no network addresses.

use super::{matches, parse, Arg, Message};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

/// More than that in one message is rather a mistake in its pattern.
const MAX_MATCHES: usize = 64;
/// Messages that wait for their time, over all bundles, and for how long at most, in seconds.
const MAX_LATER: usize = 256;
const MAX_AHEAD: u64 = 60;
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
    fn state(&self) -> Arc<State>;
    /// Takes it, or refuses it with a word such as `output_busy`. Must not wait for a device.
    fn apply(&self, command: Command) -> Result<(), &'static str>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    View,
    Control,
}

type Value = Vec<Arg<'static>>;

/// One sender: a computer over UDP, or one TCP connection.
pub struct Session {
    access: Access,
    with_titles: bool,
    /// What it was told last. `None` if it does not want to be told.
    told: Option<BTreeMap<String, Value>>,
    /// Messages of bundles that are not due yet, the earliest first.
    later: VecDeque<(u64, Vec<(String, Value)>)>,
}

/// Messages for the sender. What a small packet asks for must not make a flood, since its
/// address can be forged: the whole state comes only once, and after that what has changed.
#[derive(Default)]
pub struct Answers {
    pub packets: Vec<Vec<u8>>,
    /// What these packets tell.
    state: Option<BTreeMap<String, Value>>,
    has_refusal: bool,
}

impl Answers {
    /// Only the first refusal of each packet.
    fn refuse(&mut self, address: &str, reason: &str) {
        if !std::mem::replace(&mut self.has_refusal, true) {
            let args = vec![text(address), text(reason)];
            self.packets.push(write("/cassist/error", args));
        }
    }

    fn tell(&mut self, values: &BTreeMap<String, Value>) {
        let told = self.state.take().unwrap_or_default();
        self.packets.extend(changes(&told, values));
        self.state = Some(values.clone());
    }
}

/// What has to be told to somebody who knows the first ones.
fn changes(told: &BTreeMap<String, Value>, values: &BTreeMap<String, Value>) -> Vec<Vec<u8>> {
    let gone = told.keys().filter(|address| !values.contains_key(*address));
    let gone = gone.filter_map(|address| Some((address, value_when_gone(address)?)));
    let changed = values
        .iter()
        .filter(|(address, value)| told.get(*address) != Some(value));
    gone.map(|(address, value)| write(address, value))
        .chain(changed.map(|(address, value)| write(address, value.clone())))
        .collect()
}

impl Session {
    pub fn new(access: Access, with_titles: bool) -> Self {
        Self {
            access,
            with_titles,
            told: None,
            later: VecDeque::new(),
        }
    }

    pub fn wants_news(&self) -> bool {
        self.told.is_some()
    }

    fn waiting(&self) -> usize {
        self.later.iter().map(|(_, messages)| messages.len()).sum()
    }

    /// When the next bundle is due, as in NTP.
    pub fn next_due(&self) -> Option<u64> {
        self.later.front().map(|(time, _)| *time)
    }

    /// Takes a packet. `now` is the time as in NTP. Packets that come together can share
    /// their answers.
    pub fn take(&mut self, packet: &[u8], now: u64, router: &dyn Router, answers: &mut Answers) {
        answers.has_refusal = false;
        let Some(bundles) = parse(packet) else {
            answers.refuse("", "packet_invalid");
            return;
        };
        for bundle in bundles {
            match bundle.time.filter(|time| *time > now) {
                None => {
                    for message in &bundle.messages {
                        self.run(message.address, &message.args, router, answers);
                    }
                }
                Some(time) if time - now > MAX_AHEAD << 32 => {
                    answers.refuse("", "too_far_ahead");
                }
                Some(_) if self.waiting() + bundle.messages.len() > MAX_LATER => {
                    answers.refuse("", "too_many");
                }
                Some(time) => {
                    let messages = bundle.messages.iter().map(|message| {
                        let args = message.args.iter().map(owned).collect();
                        (message.address.to_owned(), args)
                    });
                    let at = self.later.partition_point(|(other, _)| *other <= time);
                    self.later.insert(at, (time, messages.collect()));
                }
            }
        }
    }

    /// Carries out what is due by now.
    pub fn run_due(&mut self, now: u64, router: &dyn Router) -> Vec<Vec<u8>> {
        let mut answers = Answers::default();
        while self.next_due().is_some_and(|time| time <= now) {
            let (_, messages) = self.later.pop_front().expect("one is due");
            for (address, args) in messages {
                self.run(&address, &args, router, &mut answers);
            }
        }
        answers.packets
    }

    /// What has changed since the last time, if the sender wants to know.
    pub fn news(&mut self, router: &dyn Router) -> Vec<Vec<u8>> {
        let Some(told) = &mut self.told else {
            return Vec::new();
        };
        let values = values(&router.state(), self.with_titles);
        let news = changes(told, &values);
        *told = values;
        news
    }

    fn run(&mut self, address: &str, args: &[Arg<'_>], router: &dyn Router, out: &mut Answers) {
        let is_wanted = is_pressed(args);
        match address {
            "/cassist/subscribe" | "/cassist/state" if is_wanted => {
                let values = values(&router.state(), self.with_titles);
                out.tell(&values);
                if address == "/cassist/subscribe" {
                    self.told = Some(values);
                }
                return;
            }
            "/cassist/unsubscribe" if is_wanted => {
                self.told = None;
                return;
            }
            "/cassist/subscribe" | "/cassist/unsubscribe" | "/cassist/state" => return,
            _ => {}
        }
        if self.access != Access::Control {
            out.refuse(address, "not_allowed");
            return;
        }
        match commands(address, args, &router.state()) {
            Err(reason) => out.refuse(address, reason),
            Ok(commands) => {
                for command in commands {
                    if let Err(reason) = router.apply(command) {
                        out.refuse(address, reason);
                    }
                }
            }
        }
    }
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

fn write(address: &str, args: Value) -> Vec<u8> {
    Message { address, args }.write()
}

fn text(text: &str) -> Arg<'static> {
    Arg::Text(text.to_owned().into())
}

fn flag(is_on: bool) -> Value {
    vec![Arg::Int(is_on.into())]
}

/// All addresses that tell something, with their values.
fn values(state: &State, with_titles: bool) -> BTreeMap<String, Value> {
    let mut values = BTreeMap::new();
    let mut add = |address: String, value: Value| {
        values.insert(address, value);
    };
    for input in &state.inputs {
        let at = format!("/cassist/input/{}", input.id);
        add(format!("{at}/name"), vec![text(&input.name)]);
        add(format!("{at}/state"), vec![text(input.state)]);
        // For a lamp in a button.
        add(format!("{at}/playing"), flag(input.state == "playing"));
        if with_titles {
            let title = input.title.as_deref().unwrap_or_default();
            add(format!("{at}/title"), vec![text(title)]);
        }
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
    values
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
            // Each id is compared only once, and not once for each pair.
            let inputs = state.inputs.iter().map(|input| &input.id);
            let from: BTreeSet<_> = inputs
                .chain(state.routes.iter().map(|route| &route.from))
                .filter(|id| matches(from, id))
                .collect();
            let ends = state.outputs.iter().map(|output| &output.id);
            let to: BTreeSet<_> = ends
                .chain(state.groups.iter().map(|group| &group.id))
                .filter(|id| matches(to, id))
                .collect();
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
