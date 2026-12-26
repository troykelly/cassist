// SPDX-License-Identifier: Apache-2.0
//! One description for each object, command and message, for reading and for writing.

/// An object of the protocol. Each field says once what it is called, whether it can be missing,
/// its type here, and how it is read, which holds its limits:
///
/// - `need`: must be there. `may`: can be missing, and `null` is not missing.
/// - `known`: can be missing, and a value that is not known here counts as missing.
/// - `needs`: when a field that can be missing must be there all the same.
/// - `check`: what must hold between the fields.
macro_rules! object {
    (@type need $type:ty) => { $type };
    (@type $may:ident $type:ty) => { Option<$type> };
    (@key $field:ident) => { stringify!($field) };
    (@key $field:ident $key:literal) => { $key };
    (@write need $map:ident, $key:expr, $value:expr) => {
        $map.serialize_entry($key, $value)?;
    };
    (@write $may:ident $map:ident, $key:expr, $value:expr) => {
        if let Some(value) = $value {
            $map.serialize_entry($key, value)?;
        }
    };
    ($(#[$about:meta])* pub struct $name:ident {
        $($(#[$note:meta])* $how:ident $field:ident $(as $key:literal)?: $type:ty = $read:expr,)*
    } $(needs { $($wanted:ident: $when:expr,)+ })? $(check $check:expr)?) => {
        $(#[$about])*
        #[derive(Clone, Debug, PartialEq)]
        pub struct $name {
            $($(#[$note])* pub $field: object!(@type $how $type),)*
        }

        impl $name {
            #[allow(unused_variables, reason = "some have no fields")]
            pub fn read(json: &$crate::sendspin::wire::json::Object) -> Result<Self> {
                let read = Self {
                    $($field: json.$how(object!(@key $field $($key)?), $read)?,)*
                };
                $($(
                    let when: fn(&Self) -> bool = $when;
                    if read.$wanted.is_none() && when(&read) {
                        return Err(Fault::MISSING.at(stringify!($wanted)));
                    }
                )+)?
                $(
                    let check: fn(&Self) -> bool = $check;
                    if !check(&read) {
                        return Err(Fault::VALUE);
                    }
                )?
                Ok(read)
            }

            pub fn inner(json: &$crate::sendspin::wire::json::Json) -> Result<Self> {
                Self::read(json.object()?)
            }
        }

        impl serde::Serialize for $name {
            #[allow(unused_mut, reason = "some have no fields")]
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(None)?;
                $(object!(@write $how map, object!(@key $field $($key)?), &self.$field);)*
                map.end()
            }
        }
    };
}
pub(super) use object;

/// Commands, each with at most one value of its own, and their words, for lists of what is
/// offered. What nobody offered must be taken out before this is read. The value of another
/// command means nothing, but if it is there, it must be a good one (§8).
macro_rules! commands {
    ($(#[$about:meta])* pub enum $name:ident with words $word:ident {
        $($(#[$note:meta])* $one:ident = $text:literal
            $(($how:ident $key:ident: $type:ty = $read:expr))?),+ $(,)?
    }) => {
        words! {
            pub enum $word {
                $($one = $text),+
            }
        }

        $(#[$about])*
        #[derive(Clone, Debug, PartialEq)]
        pub enum $name {
            $($(#[$note])* $one $((object!(@type $how $type)))?),+
        }

        impl $name {
            pub fn inner(json: &$crate::sendspin::wire::json::Json) -> Result<Self> {
                let json = json.object()?;
                let word = json.need("command", <$word as $crate::sendspin::wire::Word>::read)?;
                $($(json.may(stringify!($key), $read)?;)?)+
                Ok(match word {
                    $($word::$one => Self::$one $((json.$how(stringify!($key), $read)?))?),+
                })
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(None)?;
                match self {
                    $(Self::$one $(($key))? => {
                        map.serialize_entry("command", $text)?;
                        $(object!(@write $how map, stringify!($key), $key);)?
                    })+
                }
                map.end()
            }
        }
    };
}
pub(super) use commands;

/// All that one side can send once the connection is encrypted. Those of pairing stand apart:
/// after a pairing has ended, late ones are left out without a look at them (§11.3).
macro_rules! messages {
    ($(#[$about:meta])* pub enum Message, read with Expect, not from $others:path {
        $($kind:literal => $one:ident($type:ty),)+
        pairing: $($pair_kind:literal => $pair:ident($pair_type:ty),)+
    }) => {
        $(#[$about])*
        #[derive(Clone, Debug, PartialEq)]
        #[allow(clippy::large_enum_variant, reason = "each is used at once and not kept")]
        pub enum Message {
            $($one($type),)+
            $($pair($pair_type),)+
        }

        impl Message {
            pub(super) const KINDS: &[&str] = &[$($kind,)+ $($pair_kind,)+];

            /// The body of a message of the binary type 0. `None` if it has to be ignored.
            pub fn read(body: &[u8], expect: &Expect) -> Result<Option<Self>> {
                if body.len() > MAX_JSON {
                    return Err(Fault::TOO_LARGE);
                }
                let (kind, mut payload) = $crate::sendspin::wire::Json::parse(body)?.envelope()?;
                expect.leave_out(&kind, &mut payload);
                match kind.as_str() {
                    $($kind => <$type>::read(&payload).map(Self::$one).map(Some),)+
                    $($pair_kind)|+ if !expect.is_pairing => Ok(None),
                    $($pair_kind => <$pair_type>::read(&payload).map(Self::$pair).map(Some),)+
                    // Known, but never from this side, or never here.
                    kind if CLEAR.contains(&kind) || <$others>::KINDS.contains(&kind) => {
                        Err(Fault::SEQUENCE)
                    }
                    _ => Ok(None),
                }
            }

            /// As it is sent, without the byte for its binary type.
            pub fn json(&self) -> Vec<u8> {
                match self {
                    $(Self::$one(message) => envelope($kind, message),)+
                    $(Self::$pair(message) => envelope($pair_kind, message),)+
                }
            }
        }
    };
}
pub(super) use messages;
