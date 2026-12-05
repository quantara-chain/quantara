//! Bech32m (BIP-350) without the 90-character limit.
//!
//! Quantara payment codes carry full ML-KEM and ML-DSA keys, so the string is
//! long. The checksum is the standard bech32m polymod. Short address ids use
//! the same encoding and fit in a normal address length.

use crate::error::{Result, err};

const CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GEN: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
const BECH32M_CONST: u32 = 0x2bc830a3;

pub fn encode(hrp: &str, payload: &[u8]) -> Result<String> {
    if hrp.is_empty() || !hrp.bytes().all(|b| (33..=126).contains(&b) && b != b'A' && !b.is_ascii_uppercase()) {
        return Err(err("address prefix is invalid"));
    }
    let data = convert_bits(payload, 8, 5, true)?;
    let checksum = create_checksum(hrp, &data);
    let mut out = String::with_capacity(hrp.len() + 1 + data.len() + 6);
    out.push_str(hrp);
    out.push('1');
    for v in data.iter().chain(checksum.iter()) {
        out.push(CHARSET[*v as usize] as char);
    }
    Ok(out)
}

pub fn decode(expected_hrp: &str, address: &str) -> Result<Vec<u8>> {
    let address = address.trim();
    if address.bytes().any(|b| b.is_ascii_uppercase()) && address.bytes().any(|b| b.is_ascii_lowercase()) {
        return Err(err("address mixes upper and lower case"));
    }
    let lower = address.to_ascii_lowercase();
    let (hrp, data) = lower
        .rsplit_once('1')
        .ok_or_else(|| err("address is missing the separator"))?;
    if hrp != expected_hrp {
        return Err(err(format!("address must start with {expected_hrp}1")));
    }
    if data.len() < 6 {
        return Err(err("address checksum is missing"));
    }
    let mut values = Vec::with_capacity(data.len());
    for byte in data.bytes() {
        let pos = CHARSET
            .iter()
            .position(|c| *c == byte)
            .ok_or_else(|| err("address has a character outside bech32m"))?;
        values.push(pos as u8);
    }
    if polymod(&hrp_expand(hrp).into_iter().chain(values.iter().copied()).collect::<Vec<_>>()) != BECH32M_CONST {
        return Err(err("address checksum does not match"));
    }
    values.truncate(values.len() - 6);
    convert_bits(&values, 5, 8, false)
}

fn create_checksum(hrp: &str, data: &[u8]) -> [u8; 6] {
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(data);
    values.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let poly = polymod(&values) ^ BECH32M_CONST;
    let mut out = [0u8; 6];
    for (i, item) in out.iter_mut().enumerate() {
        *item = ((poly >> (5 * (5 - i))) & 31) as u8;
    }
    out
}

fn polymod(values: &[u8]) -> u32 {
    let mut chk: u32 = 1;
    for value in values {
        let b = chk >> 25;
        chk = ((chk & 0x1ff_ffff) << 5) ^ (*value as u32);
        for (i, gen) in GEN.iter().enumerate() {
            if (b >> i) & 1 == 1 {
                chk ^= gen;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hrp.len() * 2 + 1);
    for byte in hrp.bytes() {
        out.push(byte >> 5);
    }
    out.push(0);
    for byte in hrp.bytes() {
        out.push(byte & 31);
    }
    out
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Result<Vec<u8>> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let maxv = (1u32 << to) - 1;
    let mut out = Vec::new();
    for value in data {
        if *value as u32 >= (1u32 << from) {
            return Err(err("bech32m value is out of range"));
        }
        acc = (acc << from) | (*value as u32);
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else if bits >= from || ((acc << (to - bits)) & maxv) != 0 {
        return Err(err("address payload has leftover bits"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bip350_empty_bech32m_vector() {
        assert_eq!(encode("a", &[]).unwrap(), "a1lqfn3a");
        assert!(decode("a", "a1lqfn3a").unwrap().is_empty());
        assert!(decode("a", "A1LQFN3A").unwrap().is_empty());
    }

    #[test]
    fn roundtrip_long_payload() {
        let payload: Vec<u8> = (0..4000).map(|i| (i % 251) as u8).collect();
        let encoded = encode("qnta", &payload).unwrap();
        assert!(encoded.starts_with("qnta1"));
        assert_eq!(decode("qnta", &encoded).unwrap(), payload);
        let mut bad = encoded.clone();
        let idx = bad.len() - 1;
        let ch = if bad.as_bytes()[idx] == b'q' { b'p' } else { b'q' };
        bad.replace_range(idx..idx + 1, std::str::from_utf8(&[ch]).unwrap());
        assert!(decode("qnta", &bad).is_err());
    }
}
