// SPDX-License-Identifier: Apache-2.0
//! The messages of Sendspin: read strictly, written exactly. No network, clock or state here.
//!
//! **What the specification calls a protocol error is a [`Fault`]:** whoever gets one closes the
//! connection. What it tells a receiver to ignore is left out here already, without a look at
//! what it holds. So whoever reads says which roles are active and which commands it offers.
//!
//! Everything that another device calls itself is cleaned here from control characters (§3,
//! "plain text"). It is still text of a stranger: never a link, never markup.

pub mod binary;
pub mod client;
mod json;
pub mod pair;
pub mod server;
mod table;
#[cfg(test)]
mod tests;
mod words;

pub use json::{Fault, What};
pub use words::{Set, Word};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use json::{at_least, from, integer, list, nearest, small, Json, Object};
use serde::{Serialize, Serializer};
use subtle::ConstantTimeEq;
use table::{commands, messages, object};
use words::words;
use zeroize::{Zeroize, Zeroizing};

/// The most bytes of a message in the clear (§8).
pub const MAX_CLEAR: usize = 16_384;
/// The most bytes of any other message in JSON that is taken: a choice of ours, which §8.2 allows.
/// The longest one that this edition knows is far shorter. Read, a message takes many times its
/// length in memory, and whoever sent it need not be paired.
pub const MAX_JSON: usize = 65_536;
/// The most bytes of a name.
pub const MAX_NAME: usize = 64;
/// The most bytes of a title, an artist or an album.
pub const MAX_TITLE: usize = 255;

type Result<T> = std::result::Result<T, Fault>;

/// Messages in the clear. None of them may come once the connection is encrypted.
const CLEAR: &[&str] = &["client/init", "server/init", "server/error"];

fn envelope(kind: &str, payload: &impl Serialize) -> Vec<u8> {
    #[derive(Serialize)]
    struct Envelope<'a, T> {
        r#type: &'a str,
        payload: &'a T,
    }
    serde_json::to_vec(&Envelope {
        r#type: kind,
        payload,
    })
    .expect("a message has only text as keys")
}

/// The version of the messages (§10.1). There is only this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version;

impl Version {
    const ONLY: i64 = 1;

    fn read(json: &Json) -> Result<Self> {
        integer(Self::ONLY..=Self::ONLY)(json).map(|_| Self)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_i64(Self::ONLY)
    }
}

/// Shortens a text to what a field may hold, never within a character.
pub fn fit(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

/// Public bytes of a fixed length, such as a public key. On the wire they are base64url without
/// padding, and each has only one spelling.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Raw<const N: usize>(pub [u8; N]);

/// The public key of a client or a server, which is also its name for programs (§7.3).
pub type Id = Raw<32>;

impl<const N: usize> Raw<N> {
    fn read(json: &Json) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD
            .decode(json.text()?)
            .map_err(|_| Fault::VALUE)?;
        bytes.try_into().map(Self).map_err(|_| Fault::VALUE)
    }

    pub fn text(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

/// Names a device for as long as it lives, so it must not get into a log by accident.
impl<const N: usize> std::fmt::Debug for Raw<N> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Raw<{N}>(..)")
    }
}

impl<const N: usize> Serialize for Raw<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

/// A secret of 32 bytes. Copies of it can stay in the memory of the JSON reader, and in what a
/// writer has made, unless whoever asked for that wipes it.
#[derive(Clone)]
pub struct Secret(pub [u8; 32]);

impl Secret {
    fn read(json: &Json) -> Result<Self> {
        Raw::read(json).map(|raw| Self(raw.0))
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// In constant time.
impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&Zeroizing::new(Raw(self.0).text()))
    }
}

/// Names a group, or a multichannel group. Any 43 characters of base64url: unlike a key, it is
/// never decoded, so another spelling is another group.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId([u8; 43]);

impl GroupId {
    pub fn new(random: [u8; 32]) -> Self {
        let text = Raw(random).text();
        Self(
            text.as_bytes()
                .try_into()
                .expect("32 bytes make 43 characters"),
        )
    }

    fn read(json: &Json) -> Result<Self> {
        let bytes: [u8; 43] = json
            .text()?
            .as_bytes()
            .try_into()
            .map_err(|_| Fault::VALUE)?;
        let is_good = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        if bytes.iter().all(is_good) {
            Ok(Self(bytes))
        } else {
            Err(Fault::VALUE)
        }
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.0).expect("only ASCII gets in")
    }
}

impl std::fmt::Debug for GroupId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GroupId(..)")
    }
}

impl Serialize for GroupId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.text())
    }
}

/// What another device calls itself, or says. `Debug` does not print it: names of rooms and
/// people belong into no log.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct Text(pub String);

impl std::fmt::Debug for Text {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Text(..)")
    }
}

words! {
    /// A role with its version (§4). There is only version 1 of each.
    pub enum Role {
        Player = "player@v1",
        Source = "source@v1",
        Controller = "controller@v1",
        Metadata = "metadata@v1",
        Artwork = "artwork@v1",
        Visualizer = "visualizer@v1",
        Color = "color@v1",
    }
}

/// A list of roles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Roles {
    pub known: Set<Role>,
    /// How many others there are, also those of a single maker, which begin with `_`.
    pub others: usize,
    /// How many of them belong to the specification, but not to this edition: the other side is
    /// newer (§4.2).
    pub newer: usize,
}

impl Roles {
    pub fn of(roles: &[Role]) -> Self {
        Self {
            known: Set::of(roles),
            ..Self::default()
        }
    }

    fn read(json: &Json) -> Result<Self> {
        let mut roles = Self::default();
        for role in json.list()? {
            let role = role.text()?;
            let is_good = |byte: u8| matches!(byte, 0x21..=0x7e) && byte != b'"' && byte != b'\\';
            if role.len() > 64 || !role.bytes().all(is_good) {
                return Err(Fault::VALUE);
            }
            if let Some(role) = Role::of(role) {
                roles.known.add(role);
            } else {
                // Names and versions of a single maker begin with `_` (§4.3).
                let is_private = role.split('@').any(|part| part.starts_with('_'));
                roles.others += 1;
                roles.newer += usize::from(!is_private);
            }
        }
        Ok(roles)
    }
}

/// Others cannot be sent: nobody here speaks them.
impl Serialize for Roles {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.known.serialize(serializer)
    }
}

words! {
    /// What a connection is used for (§10.7).
    pub enum Activity {
        Playback = "playback",
        Pairing = "pairing",
    }
}

words! {
    pub enum Codec {
        Opus = "opus",
        Flac = "flac",
        Pcm = "pcm",
    }
}

words! {
    /// A role that gets a stream from the server.
    pub enum Stream {
        Player = "player",
        Artwork = "artwork",
        Visualizer = "visualizer",
    }
}

words! {
    /// A role that sends a stream to the server.
    pub enum ClientStream {
        Source = "source",
    }
}

/// `roles` in a message that ends or clears streams. Without it, all of them are meant. Roles of a
/// single maker are left out, so the set can be empty: then the message means none of ours.
fn streams<W: Word>(json: &Json) -> Result<Set<W>> {
    let mut set = Set::default();
    for role in list(1..=usize::MAX, |role| match role.text()? {
        role if role.starts_with('_') => Ok(None),
        _ => W::read(role).map(Some),
    })(json)?
    .into_iter()
    .flatten()
    {
        set.add(role);
    }
    Ok(set)
}

/// How sound is written.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Format {
    pub codec: Codec,
    pub channels: u8,
    pub sample_rate: u32,
    /// Means nothing with Opus.
    pub bit_depth: u8,
}

/// The rule of §12.1. With Opus the depth does not count.
impl PartialEq for Format {
    fn eq(&self, other: &Self) -> bool {
        self.codec == other.codec
            && self.channels == other.channels
            && self.sample_rate == other.sample_rate
            && (self.codec == Codec::Opus || self.bit_depth == other.bit_depth)
    }
}

impl Format {
    fn read(json: &Object) -> Result<Self> {
        let codec = json.need("codec", Codec::read)?;
        let most = if codec == Codec::Opus { 2 } else { 8 };
        Ok(Self {
            codec,
            channels: json.need("channels", integer(1..=most))? as u8,
            sample_rate: json.need("sample_rate", small)?,
            bit_depth: json.need("bit_depth", small)?.min(255) as u8,
        })
    }

    /// `None` for a codec that is not known here. Then nothing else in it counts.
    fn known(json: &Json) -> Result<Option<Self>> {
        let json = json.object()?;
        match json.need("codec", Codec::known)? {
            None => Ok(None),
            Some(_) => Self::read(json).map(Some),
        }
    }

    /// What a player would like best. One that is not in its list counts as absent (§12.2), and
    /// what counts as absent is not checked (§8). So one that no list can hold is no fault.
    fn wish(json: &Json) -> Result<Option<Self>> {
        Ok(Self::read(json.object()?).ok())
    }
}

/// The length of a FLAC header: the word `fLaC` and one STREAMINFO block.
pub const FLAC_HEADER: usize = 42;

/// The format of a stream that begins, in both directions. With FLAC, the header belongs to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamFormat {
    pub format: Format,
    /// Only with FLAC, and always there with it.
    pub header: Option<[u8; FLAC_HEADER]>,
}

impl StreamFormat {
    fn inner(json: &Json) -> Result<Self> {
        let json = json.object()?;
        let format = Format::read(json)?;
        let header = if format.codec == Codec::Flac {
            Some(json.need("codec_header", |header| {
                let header: [u8; FLAC_HEADER] = STANDARD
                    .decode(header.text()?)
                    .ok()
                    .and_then(|bytes| bytes.try_into().ok())
                    .ok_or(Fault::VALUE)?;
                if fits(&header, &format) {
                    Ok(header)
                } else {
                    Err(Fault::VALUE)
                }
            })?)
        } else {
            // It means nothing here, but it still has to be a text.
            json.may("codec_header", |header| header.text().map(|_| ()))?;
            None
        };
        Ok(Self { format, header })
    }
}

/// Whether a FLAC header has the right form and names this format (RFC 9639, 8.1 and 8.2). The
/// mark for the last block does not count.
fn fits(header: &[u8; FLAC_HEADER], format: &Format) -> bool {
    // 20 bits for the rate, 3 for the channels less one, 5 for the depth less one.
    let packed = u32::from_be_bytes([header[18], header[19], header[20], header[21]]);
    header[..4] == *b"fLaC"
        && header[4] & 0x7f == 0
        && header[5..8] == [0, 0, 34]
        && packed >> 12 == format.sample_rate
        && (packed >> 9 & 7) + 1 == u32::from(format.channels)
        && (packed >> 4 & 31) + 1 == u32::from(format.bit_depth)
}

impl Serialize for StreamFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(flatten)]
            format: &'a Format,
            #[serde(skip_serializing_if = "Option::is_none")]
            codec_header: Option<String>,
        }
        Wire {
            format: &self.format,
            codec_header: self.header.map(|header| STANDARD.encode(header)),
        }
        .serialize(serializer)
    }
}

words! {
    pub enum Picture {
        Album = "album",
        Artist = "artist",
        /// The channel shows nothing.
        None = "none",
    }
}

words! {
    pub enum PictureFormat {
        Jpeg = "jpeg",
        Png = "png",
    }
}

object! {
    /// What a screen shows on one of its channels. With [`Picture::None`] the rest means nothing.
    #[derive(Copy)]
    pub struct ArtworkChannel {
        need source: Picture = Picture::read,
        may format: PictureFormat = PictureFormat::read,
        may width: u32 = from(1),
        may height: u32 = from(1),
    } needs {
        format: |channel| channel.source != Picture::None,
        width: |channel| channel.source != Picture::None,
        height: |channel| channel.source != Picture::None,
    }
}

object! {
    /// The channels of a screen, by their numbers. Those that are missing show nothing. A client
    /// names at least one, and a server can name none.
    pub struct Artwork {
        need channels: Vec<ArtworkChannel> = list(0..=4, ArtworkChannel::inner),
    }
}

words! {
    /// What a visualizer can show (§19).
    pub enum Sight {
        Beat = "beat",
        Loudness = "loudness",
        FPeak = "f_peak",
        Peak = "peak",
        Spectrum = "spectrum",
    }
}

words! {
    pub enum Scale {
        Mel = "mel",
        Log = "log",
        Lin = "lin",
    }
}

object! {
    /// How the bars of a spectrum lie.
    #[derive(Copy)]
    pub struct Spectrum {
        need n_disp_bins: u32 = from(1),
        need scale: Scale = Scale::read,
        need f_min: i64 = at_least(0),
        need f_max: i64 = nearest,
    } check |spectrum| spectrum.f_min < spectrum.f_max
}

object! {
    /// `noise/handshake`: one message of the Noise handshake, in both directions (§10.3).
    pub struct Handshake {
        need data: Bytes = Bytes::read,
    }
}

impl Handshake {
    /// From a message in the clear, during the first handshake.
    pub fn from_clear(text: &[u8]) -> Result<Self> {
        match clear(text)? {
            (kind, payload) if kind == "noise/handshake" => Self::read(&payload),
            _ => Err(Fault::SEQUENCE),
        }
    }

    pub fn clear(&self) -> Vec<u8> {
        envelope("noise/handshake", self)
    }
}

/// Any number of bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl std::fmt::Debug for Bytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Bytes({})", self.0.len())
    }
}

impl Bytes {
    fn read(json: &Json) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(json.text()?);
        bytes.map(Self).map_err(|_| Fault::VALUE)
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(&self.0))
    }
}

/// Reads a message in the clear.
fn clear(text: &[u8]) -> Result<(String, Object)> {
    if text.len() > MAX_CLEAR {
        return Err(Fault::TOO_LARGE);
    }
    Json::parse(text)?.envelope()
}
