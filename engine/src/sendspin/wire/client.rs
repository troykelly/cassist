// SPDX-License-Identifier: Apache-2.0
//! What a client sends.

use super::{
    clear, commands, envelope,
    json::{flag, from, integer, list, nearest, plain, small, whole, Fault, Json, Object},
    messages, object, pair, streams, words, Artwork, ClientStream, Format, GroupId, Handshake, Id,
    Result, Role, Roles, Set, Sight, Spectrum, StreamFormat, Text, Version, Word, CLEAR, MAX_JSON,
    MAX_NAME,
};

words! {
    /// The ciphers of a connection (§7.2). A server has to know both.
    pub enum Suite {
        ChaChaPoly = "25519_ChaChaPoly_SHA256",
        AesGcm = "25519_AESGCM_SHA256",
    }
}

words! {
    /// Why a server refuses the first message of a client (§10.4).
    pub enum Refusal {
        UnsupportedVersion = "unsupported_version",
        UnsupportedSuite = "unsupported_suite",
        Malformed = "malformed",
    }
}

object! {
    /// `client/init`, in the clear. Its exact bytes go into the handshake, so keep them.
    pub struct Init {
        need client_id: Id = Id::read,
        need version: Version = Version::read,
        need suite: Suite = Suite::read,
    }
}

impl Init {
    /// The order of §7.7: first the version, then the suite, then everything else.
    pub fn from_clear(text: &[u8]) -> std::result::Result<Self, Refusal> {
        let malformed = |_| Refusal::Malformed;
        let (kind, payload) = clear(text).map_err(malformed)?;
        if kind != "client/init" {
            return Err(Refusal::Malformed);
        }
        let version = payload.need("version", nearest).map_err(malformed)?;
        if version != Version::ONLY {
            return Err(Refusal::UnsupportedVersion);
        }
        let suite = payload.need("suite", Suite::known).map_err(malformed)?;
        if suite.is_none() {
            return Err(Refusal::UnsupportedSuite);
        }
        Self::read(&payload).map_err(malformed)
    }

    pub fn clear(&self) -> Vec<u8> {
        envelope("client/init", self)
    }
}

object! {
    /// `client/hello` (§10.6). A role whose support object is missing must not be activated, and
    /// one that is there without its role means nothing.
    pub struct Hello {
        need name: Text = plain(MAX_NAME),
        may device_info: Device = Device::inner,
        need supported_roles: Roles = Roles::read,
        may player as "player@v1_support": PlayerSupport = PlayerSupport::inner,
        may visualizer as "visualizer@v1_support": VisualizerSupport = VisualizerSupport::inner,
        need supported_pair_methods: pair::Methods = pair::Methods::inner,
        need unpaired_access: Access = Access::inner,
    }
}

object! {
    /// Whether a server that is not paired may play here.
    pub struct Access {
        need enabled: bool = flag,
    }
}

object! {
    /// What a device says about itself.
    pub struct Device {
        may product_name: Text = plain(MAX_NAME),
        may manufacturer: Text = plain(MAX_NAME),
        may software_version: Text = plain(MAX_NAME),
        may mac_address: Text = plain(MAX_NAME),
    }
}

object! {
    pub struct PlayerSupport {
        /// The best one first. Those with a codec that is not known here are left out, so this
        /// can be empty.
        need supported_formats: Vec<Format> = |formats| {
            let formats = list(1..=usize::MAX, Format::known)(formats)?;
            Ok(formats.into_iter().flatten().collect())
        },
        /// In bytes, headers included.
        need buffer_capacity: u32 = small,
    }
}

object! {
    pub struct VisualizerSupport {
        /// In bytes, with the type and the time of each message.
        need buffer_capacity: u32 = small,
    }
}

impl PlayerSupport {
    /// The wish of a player, if it is one of those that it can play. Otherwise it counts as none.
    pub fn wished(&self, player: &Player) -> Option<Format> {
        player
            .format
            .filter(|wish| self.supported_formats.contains(wish))
    }
}

object! {
    pub struct Time {
        need client_transmitted: i64 = whole,
    }
}

object! {
    /// `client/state` (§10.10). What is not in it has not changed.
    #[derive(Default)]
    pub struct State {
        need available: bool = flag,
        may client: Itself = Itself::inner,
        may player: Player = Player::inner,
        may source: Source = Source::inner,
        may artwork: Artwork = |artwork| {
            Artwork::inner(artwork).and_then(|artwork| {
                if artwork.channels.is_empty() {
                    return Err(Fault::VALUE);
                }
                Ok(artwork)
            })
        },
        may visualizer: Visualizer = Visualizer::inner,
    }
}

commands! {
    /// What a server wants from the client as such.
    pub enum ClientCommand with words ClientOrder {
        SetName = "set_name" (need name: Text = plain(MAX_NAME)),
    }
}

object! {
    /// The client as such, whatever its roles.
    pub struct Itself {
        need supported_commands: Set<ClientOrder> = Set::known,
        need name: Text = plain(MAX_NAME),
    }
}

commands! {
    /// What a server wants from a player (§12.3).
    pub enum PlayerCommand with words PlayerOrder {
        /// Never ends a mute.
        Volume = "volume" (need volume: u8 = percent),
        Mute = "mute" (need mute: bool = flag),
        SetOutputDelay = "set_output_delay" (need output_delay_ms: u16 = delay),
        /// Without a value: out of its group.
        SetMultichannelGroup = "set_multichannel_group"
            (may multichannel_group: Multichannel = Multichannel::inner),
    }
}

pub(super) fn percent(json: &Json) -> Result<u8> {
    integer(0..=100)(json).map(|percent| percent as u8)
}

fn delay(json: &Json) -> Result<u16> {
    integer(0..=5_000)(json).map(|ms| ms as u16)
}

object! {
    /// §12.2
    pub struct Player {
        /// 0 to 100. Can be there without the command: then it is only to be shown.
        may volume: u8 = percent,
        may muted: bool = flag,
        need output_delay_ms: u16 = delay,
        need required_lead_time_ms: u32 = from(0),
        need min_buffer_ms: u16 = delay,
        need supported_commands: Set<PlayerOrder> = Set::known,
        /// Counts only if it is one of [`PlayerSupport::supported_formats`]. Not checked here.
        known format: Format = Format::wish,
        may multichannel_group: Multichannel = Multichannel::inner,
    } needs {
        volume: |player| player.supported_commands.has(PlayerOrder::Volume),
        muted: |player| player.supported_commands.has(PlayerOrder::Mute),
    }
}

object! {
    /// Players that together play one layout, such as a stereo pair (§13).
    pub struct Multichannel {
        need id: GroupId = GroupId::read,
        may name: Text = plain(MAX_NAME),
        /// In the order of the channels of its stream.
        need speakers: Vec<Speaker> = list(1..=8, Speaker::inner),
    }
}

object! {
    pub struct Speaker {
        /// Such as `front_left`. One that is not known has to be kept as it is, so this is not
        /// cleaned: never show it to anybody.
        need channel: Text = |channel| match channel.text()? {
            channel if channel.len() <= 32 => Ok(Text(channel.to_owned())),
            _ => Err(Fault::VALUE),
        },
    }
}

words! {
    pub enum Signal {
        Present = "present",
        Absent = "absent",
    }
}

commands! {
    /// What a server wants from a source (§15.3).
    pub enum SourceCommand with words SourceOrder {
        Start = "start",
        /// With `true`, the format was the reason.
        Stop = "stop" (may unsupported_format: bool = flag),
        /// Empty takes the name away.
        SetName = "set_name" (need name: Text = plain(MAX_NAME)),
    }
}

object! {
    /// §15.2
    pub struct Source {
        need signal: Signal = Signal::read,
        /// Besides start and stop, which every source takes.
        may supported_commands: Set<SourceOrder> = Set::known,
        /// Of the input, such as "Record player". The device has a name of its own.
        may name: Text = plain(MAX_NAME),
    }
}

object! {
    /// §19.2
    pub struct Visualizer {
        need types: Set<Sight> = Set::known,
        /// The most messages in a second, for each kind that comes regularly.
        need rate_max: u32 = from(1),
        may spectrum: Spectrum = Spectrum::inner,
    } needs {
        spectrum: |visualizer| visualizer.types.has(Sight::Spectrum),
    }
}

commands! {
    /// What a remote control asks for (§16.1).
    pub enum Control with words Order {
        Play = "play",
        Pause = "pause",
        Stop = "stop",
        Next = "next",
        Previous = "previous",
        Volume = "volume" (need volume: u8 = percent),
        Mute = "mute" (need mute: bool = flag),
        RepeatOff = "repeat_off",
        RepeatOne = "repeat_one",
        RepeatAll = "repeat_all",
        Shuffle = "shuffle",
        Unshuffle = "unshuffle",
        Switch = "switch",
        /// Out of the range that the server named, it has to be ignored.
        Seek = "seek" (need position_ms: i64 = nearest),
        SeekRelative = "seek_relative" (need offset_ms: i64 = nearest),
    }
}

object! {
    /// `client/command`. A command that was not offered is left out: it has to be ignored.
    #[derive(Default)]
    pub struct Command {
        may controller: Control = Control::inner,
    }
}

object! {
    pub struct Leave {}
}

object! {
    pub struct StreamStart {
        may source: StreamFormat = StreamFormat::inner,
    }
}

object! {
    pub struct StreamEnd {
        /// `None` ends all of them.
        may roles: Set<ClientStream> = streams,
    }
}

words! {
    /// Why a client goes (§10.23).
    pub enum Farewell {
        AnotherServer = "another_server",
        Shutdown = "shutdown",
        Restart = "restart",
        UserRequest = "user_request",
        Unauthorized = "unauthorized",
        PairingRequired = "pairing_required",
        ConcurrentAttempt = "concurrent_attempt",
        Unpaired = "unpaired",
    }
}

object! {
    pub struct Goodbye {
        /// `None` for a reason that is not known here. Never sent so.
        need reason: Option<Farewell> = Farewell::known,
    }
}

/// What a server knows about a connection, and needs for reading.
#[derive(Clone, Copy, Debug, Default)]
pub struct Expect {
    /// The roles that are active. The state and the commands of others are ignored.
    pub roles: Set<Role>,
    /// The commands of the last `server/state` with a `controller`.
    pub orders: Set<Order>,
    /// Whether messages about pairing count now. `false` only where late ones have to be left out
    /// in silence (§11.3): everywhere else, one that must not come closes the connection.
    pub is_pairing: bool,
}

impl Expect {
    /// A stream can still begin after its role went (§15.6), so that is not left out.
    fn leave_out(&self, kind: &str, payload: &mut Object) {
        if matches!(kind, "client/state" | "client/command") {
            payload.only(self.roles);
        }
        if kind == "client/command" {
            payload.only_offered("controller", |word| {
                Order::of(word).is_some_and(|order| self.orders.has(order))
            });
        }
    }
}

messages! {
    /// What a client can send.
    pub enum Message, read with Expect, not from super::server::Message {
        "noise/handshake" => Handshake(Handshake),
        "client/hello" => Hello(Hello),
        "client/time" => Time(Time),
        "client/state" => State(State),
        "client/command" => Command(Command),
        "client/leave" => Leave(Leave),
        "client-stream/start" => StreamStart(StreamStart),
        "client-stream/end" => StreamEnd(StreamEnd),
        "client/goodbye" => Goodbye(Goodbye),
        pairing:
        "client/pair-pending" => PairPending(pair::Pending),
        "client/pair-init" => PairInit(pair::ClientInit),
        "client/pair-auth" => PairAuth(pair::ClientAuth),
        "client/pair-retry" => PairRetry(pair::Retry),
        "client/pair-confirm" => PairConfirm(pair::ClientConfirm),
        "client/pair-finalize" => PairFinalize(pair::ClientFinalize),
        "pair/abort" => PairAbort(pair::ClientAbort),
    }
}
