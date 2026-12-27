// SPDX-License-Identifier: Apache-2.0
//! Pairing tokens (§11.10): a text that a person copies, or that a picture carries.

use super::{
    super::wire::{Id, Raw, Secret},
    Code,
};
use zeroize::Zeroizing;

const START: &str = "SP:";
/// Base32 of RFC 4648, with a 9 in place of the 2.
const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ934567";
/// The longest one has 104 letters. Some more may come, for later versions.
const MAX: usize = 1_024;

/// What a token says.
pub enum Token {
    /// Whoever has it can pair with this device, at any time. Use the key only on a connection whose
    /// client has this very `id`: the caller has to compare them.
    Device { id: Id, psk: Secret },
    /// The code of one pairing.
    Code(Code),
}

/// Reads what a person has pasted or scanned: also in small letters, and without the beginning.
/// `None` if it is no token that is known here.
pub fn read(text: &str) -> Option<Token> {
    let text = text.trim();
    if text.len() > MAX {
        return None;
    }
    let text = Zeroizing::new(text.to_ascii_uppercase());
    let text = text.strip_prefix(START).unwrap_or(&text);
    let (version, body) = text.split_at_checked(1)?;
    let bytes = decode(body)?;
    // More than is known here belongs to a later version, and is left out.
    match version {
        "0" => Some(Token::Device {
            id: Raw(*bytes.first_chunk()?),
            psk: Secret(*bytes.get(32..)?.first_chunk()?),
        }),
        "1" => bytes
            .first_chunk()
            .map(|code| Token::Code(Code::seen(*code))),
        _ => None,
    }
}

/// The token of a device of ours. It is a secret.
pub fn of_device(id: Id, psk: &Secret) -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0; 64]);
    bytes[..32].copy_from_slice(&id.0);
    bytes[32..].copy_from_slice(&psk.0);
    write('0', &*bytes)
}

/// The token for the picture of a code.
pub fn of_code(code: &Code) -> Zeroizing<String> {
    write('1', code.bytes())
}

fn write(version: char, bytes: &[u8]) -> Zeroizing<String> {
    // At its full length from the beginning, as growing would leave a part behind.
    let mut text = Zeroizing::new(String::with_capacity(4 + bytes.len() * 8 / 5 + 1));
    text.push_str(START);
    text.push(version);
    for part in bytes.chunks(5) {
        let mut all = [0; 8];
        all[3..3 + part.len()].copy_from_slice(part);
        let number = u64::from_be_bytes(all);
        for letter in 0..(part.len() * 8).div_ceil(5) {
            let index = number >> (35 - 5 * letter) & 31;
            text.push(LETTERS[index as usize].into());
        }
    }
    text
}

fn decode(body: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(body.len() * 5 / 8 + 1));
    let (mut number, mut bits) = (0_u32, 0);
    for letter in body.bytes() {
        let index = LETTERS.iter().position(|one| *one == letter)?;
        number = number << 5 | index as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((number >> bits) as u8);
            number &= (1 << bits) - 1;
        }
    }
    // As RFC 4648 has it: no letter too many, and nothing in the bits that are left over.
    (bits < 5 && number == 0).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: &str = "SP:0AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQTCQKRMFYYDENBWHA5DYP6BYPC4PSOLZXH5DU6V97M5XXO74HR6LZ7J5PW674PT6X37T6757Y";
    const CODE: &str = "SP:14DQ6FY7E4XTOP9HJ5LV6Z3PO57YPD4XT6T97N5Y";

    /// Both examples of the specification.
    #[test]
    fn the_published_tokens_come_out() {
        let id = Raw(std::array::from_fn(|at| at as u8));
        let psk = Secret(std::array::from_fn(|at| 0xe0 + at as u8));
        assert_eq!(*of_device(id, &psk), DEVICE);
        let Some(Token::Device {
            id: read_id,
            psk: read_psk,
        }) = read(DEVICE)
        else {
            panic!("not read");
        };
        assert!(read_id == id && read_psk == psk);
        let code = Code::seen(std::array::from_fn(|at| 0xe0 + at as u8));
        assert_eq!(*of_code(&code), CODE);
        let Some(Token::Code(read)) = read(CODE) else {
            panic!("not read");
        };
        assert_eq!(read.bytes(), code.bytes());
    }

    #[test]
    fn people_and_later_versions_are_treated_kindly() {
        let small = format!("  {}\n", DEVICE.to_lowercase());
        assert!(read(&small).is_some() && read(&DEVICE[3..]).is_some());
        // More bytes at the end: 64 and 5 more.
        let longer = format!("{}AAAAAAAA", &DEVICE[..DEVICE.len() - 7]);
        assert!(read(&longer).is_some());
        for bad in [
            "",
            "SP:",
            "SP:0",
            "SP:2AAAA",
            "SP:0AAAA",
            "SP:0 AAA",
            "SP:0ÄÄÄÄ",
            "Ä",
        ] {
            assert!(read(bad).is_none(), "{bad}");
        }
        // One letter too few, one that does not exist, and bits that belong to nothing.
        assert!(read(&DEVICE[..DEVICE.len() - 1]).is_none());
        assert!(read(&DEVICE.replace("QEAY", "Q1AY")).is_none());
        assert!(read(&format!("{}Z", &DEVICE[..DEVICE.len() - 1])).is_none());
        assert!(read(&"A".repeat(2_000)).is_none());
    }
}
