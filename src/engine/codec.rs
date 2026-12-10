//! The binary encoding of segment files: varints, length-prefixed bytes, JSON scalars, and a
//! CRC-32 checksum.

use serde_json::{Number, Value as Json};

/// Appends values to a buffer.
#[derive(Default)]
pub(crate) struct Writer(pub Vec<u8>);

impl Writer {
    pub(crate) fn varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push((value as u8) | 0x80);
            value >>= 7;
        }
        self.0.push(value as u8);
    }

    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        self.varint(bytes.len() as u64);
        self.0.extend_from_slice(bytes);
    }

    /// A JSON value: scalars in a compact form, anything else as JSON text.
    pub(crate) fn json(&mut self, value: &Json) {
        match value {
            Json::Null => self.0.push(0),
            Json::Bool(false) => self.0.push(1),
            Json::Bool(true) => self.0.push(2),
            Json::Number(number) => {
                if let Some(value) = number.as_u64() {
                    self.0.push(3);
                    self.varint(value);
                } else if let Some(value) = number.as_i64() {
                    self.0.push(4);
                    // `value` is negative, so `-(value + 1)` fits...
                    self.varint((-(value + 1)) as u64);
                } else {
                    self.0.push(5);
                    self.0
                        .extend_from_slice(&number.as_f64().unwrap_or(f64::NAN).to_le_bytes());
                }
            }
            Json::String(text) => {
                self.0.push(6);
                self.bytes(text.as_bytes());
            }
            other => {
                self.0.push(7);
                self.bytes(other.to_string().as_bytes());
            }
        }
    }
}

/// Reads values from a buffer, failing on a truncated or malformed one.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.position >= self.bytes.len()
    }

    pub(crate) fn take(&mut self, length: usize) -> laravel::Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(corrupt)?;
        let taken = &self.bytes[self.position..end];
        self.position = end;
        Ok(taken)
    }

    pub(crate) fn byte(&mut self) -> laravel::Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn varint(&mut self) -> laravel::Result<u64> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(corrupt())
    }

    pub(crate) fn u32(&mut self) -> laravel::Result<u32> {
        u32::try_from(self.varint()?).map_err(|_| corrupt())
    }

    /// A count of items that each take at least one byte, so a corrupt count can't allocate
    /// more than the buffer holds.
    pub(crate) fn count(&mut self) -> laravel::Result<usize> {
        let count = usize::try_from(self.varint()?).map_err(|_| corrupt())?;
        if count > self.bytes.len() - self.position {
            return Err(corrupt());
        }
        Ok(count)
    }

    pub(crate) fn bytes(&mut self) -> laravel::Result<&'a [u8]> {
        let length = usize::try_from(self.varint()?).map_err(|_| corrupt())?;
        self.take(length)
    }

    pub(crate) fn str(&mut self) -> laravel::Result<&'a str> {
        std::str::from_utf8(self.bytes()?).map_err(|_| corrupt())
    }

    pub(crate) fn json(&mut self) -> laravel::Result<Json> {
        Ok(match self.byte()? {
            0 => Json::Null,
            1 => Json::Bool(false),
            2 => Json::Bool(true),
            3 => Json::Number(self.varint()?.into()),
            4 => {
                let magnitude = i64::try_from(self.varint()?).map_err(|_| corrupt())?;
                Json::Number((-magnitude - 1).into())
            }
            5 => {
                let bytes: [u8; 8] = self.take(8)?.try_into().map_err(|_| corrupt())?;
                Number::from_f64(f64::from_le_bytes(bytes)).map_or(Json::Null, Json::Number)
            }
            6 => Json::String(self.str()?.to_owned()),
            7 => serde_json::from_slice(self.bytes()?)?,
            _ => return Err(corrupt()),
        })
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `bytes` in standard base64, with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |group, (position, byte)| {
                group | (u32::from(*byte) << (16 - 8 * position))
            });
        for position in 0..4 {
            if position <= chunk.len() {
                out.push(char::from(
                    BASE64[((group >> (18 - 6 * position)) & 63) as usize],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The bytes of standard base64 text, or `None` when it isn't base64.
pub(crate) fn unbase64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut group, mut bits) = (0_u32, 0);
    for character in text.bytes() {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        group = (group << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((group >> bits) as u8);
            group &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub(crate) fn corrupt() -> laravel::Error {
    laravel::Error::msg("a Lexicon segment file is truncated or corrupt")
}

/// The CRC-32 (IEEE) checksum of `bytes`.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    crc32_extend(0, bytes)
}

/// The CRC-32 of some bytes whose checksum is `crc`, followed by `bytes`.
pub(crate) fn crc32_extend(crc: u32, bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0_u32; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 8 {
                value = if value & 1 == 1 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };

    !bytes.iter().fold(!crc, |crc, byte| {
        TABLE[((crc ^ u32::from(*byte)) & 0xff) as usize] ^ (crc >> 8)
    })
}
