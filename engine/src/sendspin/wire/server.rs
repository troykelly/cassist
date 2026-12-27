// SPDX-License-Identifier: Apache-2.0
//! What a server sends.

use super::{
    clear,
    client::{
        percent, ClientCommand, ClientOrder, Order, PlayerCommand, PlayerOrder, Refusal,
        SourceCommand, SourceOrder,
    },
    envelope,
    json::{at_least, flag, integer, list, nearest, plain, small, whole, Fault, Json, Object},
    messages, object, pair, streams, words, Activity, Artwork, Codec, GroupId, Handshake, Id, Raw,
    Result, Role, Roles, Set, Sight, Spectrum, Stream, StreamFormat, Text, Version, Word, CLEAR,
    MAX_JSON, MAX_NAME, MAX_TITLE,
};

object! {
    /// `server/init`, in the clear. Its exact bytes go into the handshake, so keep them.
    pub struct Init {
        need server_id: Id = Id::read,
        need version: Version = Version::read,
    }
}

object! {
    /// `server/error`, in the clear, in place of [`Init`].
    pub struct Error {
        /// `None` for a reason that is not known here. Anybody can have written it, so it is only
        /// a hint. Never sent so.
        need reason: Option<Refusal> = Refusal::known,
    }
}

/// The first answer of a server.
#[derive(Clone, Debug, PartialEq)]
pub enum First {
    Init(Init),
    Error(Error),
}

impl First {
    pub fn from_clear(text: &[u8]) -> Result<Self> {
        let (kind, payload) = clear(text)?;
        match kind.as_str() {
            "server/init" => Init::read(&payload).map(Self::Init),
            "server/error" => Error::read(&payload).map(Self::Error),
            _ => Err(Fault::SEQUENCE),
        }
    }

    pub fn clear(&self) -> Vec<u8> {
        match self {
            Self::Init(init) => envelope("server/init", init),
            Self::Error(error) => envelope("server/error", error),
        }
    }
}

words! {
    /// What kind of key a server means (§7.4).
    pub enum KeyKind {
        LongTerm = "lt",
        Pairing = "pr",
        /// The one that everybody knows.
        Sentinel = "sn",
    }
}

object! {
    /// Within the first message of a handshake: the key that the server is going to use. It has
    /// no `type`.
    pub struct KeyChoice {
        need psk_id: Raw<32> = Raw::read,
        need psk_category: KeyKind = KeyKind::read,
    }
}

impl KeyChoice {
    pub fn from_bytes(text: &[u8]) -> Result<Self> {
        Self::inner(&Json::parse(text)?)
    }

    pub fn bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("it has only text as keys")
    }
}

/// Within the second message of a handshake.
pub const KEY_ANSWER: &[u8] = b"{}";

/// Whether this is the inside of the second message.
pub fn is_key_answer(text: &[u8]) -> bool {
    text == KEY_ANSWER
}

object! {
    /// `server/hello` (§10.5)
    pub struct Hello {
        need name: Text = plain(MAX_NAME),
        /// Those that the owner understands, the best one first.
        may languages: Vec<Text> = list(1..=8, plain(35)),
        may source as "source@v1_support": SourceSupport = SourceSupport::inner,
    }
}

object! {
    /// The sound that a server takes from a source.
    pub struct SourceSupport {
        need supported_codecs: Set<Codec> = |codecs| {
            if codecs.list()?.is_empty() {
                return Err(Fault::VALUE);
            }
            Set::known(codecs)
        },
    }
}

object! {
    /// `server/activate` (§10.7). Whether it is allowed is not decided here.
    pub struct Activate {
        need activities: Set<Activity> = Set::unique,
        /// `None` leaves them as they are.
        may active_roles: Roles = Roles::read,
        may pairing: pair::Choice = pair::Choice::inner,
    } needs {
        pairing: |activate| activate.activities.has(Activity::Pairing),
    }
}

object! {
    /// `server/time`. All in microseconds.
    pub struct Time {
        need client_transmitted: i64 = whole,
        need server_received: i64 = whole,
        /// Read as late as possible, right before the message is encrypted.
        need server_transmitted: i64 = whole,
    }
}

object! {
    /// `server/state` (§10.14). What is not in it has not changed.
    #[derive(Default)]
    pub struct State {
        may metadata: Metadata = Metadata::inner,
        may controller: Controller = Controller::inner,
        may color: Color = Color::inner,
    }
}

object! {
    /// §17.1
    #[derive(Default)]
    pub struct Metadata {
        /// When this begins to count, on the clock of the server.
        need timestamp: i64 = whole,
        may title: Text = plain(MAX_TITLE),
        may artist: Text = plain(MAX_TITLE),
        may album_artist: Text = plain(MAX_TITLE),
        may album: Text = plain(MAX_TITLE),
        may year: i64 = nearest,
        may track: i64 = at_least(1),
        may progress: Progress = Progress::inner,
    }
}

object! {
    pub struct Progress {
        /// In milliseconds, at the `timestamp`.
        need track_progress: i64 = nearest,
        /// In milliseconds. 0 if it has no end, or nobody knows it.
        need track_duration: i64 = nearest,
        /// In thousandths. 0 while paused. Like all here it can be at the end of its range, so whoever
        /// calculates a position has to limit it.
        need playback_speed: i64 = nearest,
    }
}

words! {
    pub enum Repeat {
        Off = "off",
        One = "one",
        All = "all",
    }
}

object! {
    /// §16.2
    pub struct Controller {
        need supported_commands: Set<Order> = Set::known,
        /// 0 to 100, of the whole group.
        need volume: u8 = percent,
        need muted: bool = flag,
        need repeat: Repeat = Repeat::read,
        need shuffle: bool = flag,
        may seek_max_ms: i64 = nearest,
    } needs {
        seek_max_ms: |controller| controller.supported_commands.has(Order::Seek),
    }
}

/// Red, green and blue.
pub type Rgb = [u8; 3];

fn rgb(json: &Json) -> Result<Rgb> {
    let parts = list(3..=3, integer(0..=255))(json)?;
    Ok([parts[0] as u8, parts[1] as u8, parts[2] as u8])
}

object! {
    /// §20.1. Whoever makes one has to see to the contrast.
    #[derive(Default)]
    pub struct Color {
        /// When this begins to count, on the clock of the server.
        need timestamp: i64 = whole,
        may background_dark: Rgb = rgb,
        may background_light: Rgb = rgb,
        may primary: Rgb = rgb,
        may accent: Rgb = rgb,
        may on_dark: Rgb = rgb,
        may on_light: Rgb = rgb,
    }
}

object! {
    /// `server/command` (§10.15). What the client does not offer is left out.
    #[derive(Default)]
    pub struct Command {
        may client: ClientCommand = ClientCommand::inner,
        may player: PlayerCommand = PlayerCommand::inner,
        may source: SourceCommand = SourceCommand::inner,
    }
}

object! {
    /// `stream/start` (§10.16)
    #[derive(Default)]
    pub struct StreamStart {
        need server_transmitted: i64 = whole,
        may player: StreamFormat = StreamFormat::inner,
        may artwork: Artwork = Artwork::inner,
        may visualizer: Visualizer = Visualizer::inner,
    }
}

object! {
    /// §19.3
    pub struct Visualizer {
        /// Only what the client has asked for, so nothing that is not known here (§8).
        need types: Set<Sight> = Set::fixed,
        need rate_max: u32 = small,
        may tracks_downbeats: bool = flag,
        may spectrum: Spectrum = Spectrum::inner,
    } needs {
        tracks_downbeats: |visualizer| visualizer.types.has(Sight::Beat),
        spectrum: |visualizer| visualizer.types.has(Sight::Spectrum),
    }
}

object! {
    /// `stream/clear` (§10.17). Pictures cannot be cleared so.
    pub struct StreamClear {
        need server_transmitted: i64 = whole,
        /// What is due before this stays.
        may from_timestamp: i64 = whole,
        /// `None` means player and visualizer, whichever of them has a stream.
        may roles: Set<Stream> = streams,
    } check |clear| clear.roles.is_none_or(|roles| !roles.has(Stream::Artwork))
}

object! {
    /// `stream/end` (§10.18)
    pub struct StreamEnd {
        /// `None` ends all of them.
        may roles: Set<Stream> = streams,
    }
}

words! {
    /// A group that pauses is stopped.
    pub enum Playback {
        Playing = "playing",
        Stopped = "stopped",
    }
}

object! {
    /// `group/update` (§10.21)
    pub struct GroupUpdate {
        need playback_state: Playback = Playback::read,
        need group_id: GroupId = GroupId::read,
        need group_name: Text = plain(MAX_NAME),
    }
}

object! {
    pub struct Unpair {}
}

/// What a client knows about a connection, and needs for reading.
#[derive(Clone, Copy, Debug, Default)]
pub struct Expect {
    /// The roles that are active. What belongs to others is ignored.
    pub roles: Set<Role>,
    /// Whether the connection has [`Activity::Playback`]. Without it, a player and a visualizer
    /// get no stream.
    pub is_playing: bool,
    /// What the client offered in its last `client/state`.
    pub client_orders: Set<ClientOrder>,
    pub player_orders: Set<PlayerOrder>,
    /// Start and stop count always.
    pub source_orders: Set<SourceOrder>,
    /// Whether messages about pairing count now. See the same field for a server.
    pub is_pairing: bool,
}

impl Expect {
    fn leave_out(&self, kind: &str, payload: &mut Object) {
        match kind {
            "server/state" => payload.only(self.roles),
            "stream/start" => {
                payload.only(self.roles);
                if !self.is_playing {
                    payload.leave_out("player");
                    payload.leave_out("visualizer");
                }
            }
            "server/command" => {
                payload.only(self.roles);
                payload.only_offered("client", |word| {
                    ClientOrder::of(word).is_some_and(|order| self.client_orders.has(order))
                });
                payload.only_offered("player", |word| {
                    PlayerOrder::of(word).is_some_and(|order| self.player_orders.has(order))
                });
                // Any other word is no command of a source at all (§15.3).
                payload.only_offered("source", |word| {
                    word != SourceOrder::SetName.word()
                        || self.source_orders.has(SourceOrder::SetName)
                });
            }
            "server/activate" if !payload.lists("activities", Activity::Pairing.word()) => {
                payload.leave_out("pairing");
            }
            _ => {}
        }
    }
}

messages! {
    /// What a server can send.
    pub enum Message, read with Expect, not from super::client::Message {
        "noise/handshake" => Handshake(Handshake),
        "server/hello" => Hello(Hello),
        "server/activate" => Activate(Activate),
        "server/time" => Time(Time),
        "server/state" => State(State),
        "server/command" => Command(Command),
        "stream/start" => StreamStart(StreamStart),
        "stream/clear" => StreamClear(StreamClear),
        "stream/end" => StreamEnd(StreamEnd),
        "group/update" => GroupUpdate(GroupUpdate),
        "server/unpair" => Unpair(Unpair),
        pairing:
        "server/pair-init" => PairInit(pair::ServerInit),
        "server/pair-auth" => PairAuth(pair::ServerAuth),
        "server/pair-confirm" => PairConfirm(pair::ServerConfirm),
        "server/pair-finalize" => PairFinalize(pair::ServerFinalize),
        "pair/abort" => PairAbort(pair::ServerAbort),
    }
}
