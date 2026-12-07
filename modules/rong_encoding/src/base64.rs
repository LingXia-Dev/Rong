//! `atob` and `btoa` from the HTML standard. Both work on binary strings: one
//! code unit per byte, so a Rust `char` up to U+00FF is one byte.

use base64::{Engine as _, engine::general_purpose};
use rong::{Coerced, HostError, JSResult, RongJSError};

/// Decodes base64 with the forgiving-base64 rules into a binary string.
pub fn atob(input: Coerced<String>) -> JSResult<String> {
    let bytes = forgiving_base64_decode(&input.0)
        .ok_or_else(|| invalid_character("The string to be decoded is not correctly encoded."))?;
    Ok(bytes.into_iter().map(char::from).collect())
}

/// Encodes a binary string as base64; any code unit above 0xFF throws.
pub fn btoa(input: Coerced<String>) -> JSResult<String> {
    let bytes = input
        .0
        .chars()
        .map(|c| u8::try_from(u32::from(c)))
        .collect::<Result<Vec<u8>, _>>()
        .map_err(|_| {
            invalid_character(
                "The string to be encoded contains characters outside of the Latin1 range.",
            )
        })?;
    Ok(general_purpose::STANDARD.encode(bytes))
}

fn invalid_character(message: &str) -> RongJSError {
    HostError::new(rong::error::E_INVALID_ARG, message)
        .with_name("InvalidCharacterError")
        .into()
}

fn sextet(c: u8) -> Option<u32> {
    let value = match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

fn forgiving_base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0C' | b'\r' | b' '))
        .collect();
    if data.len().is_multiple_of(4) {
        for _ in 0..2 {
            if data.last() == Some(&b'=') {
                data.pop();
            }
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }

    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for &c in &data {
        buffer = (buffer << 6) | sextet(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}
