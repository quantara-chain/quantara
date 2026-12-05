//! Domain-separated hashes.
//!
//! PoW, transaction ids, and Merkle nodes use BLAKE3-256 (fast, 256-bit output).
//! Key derivation and spend commitments use SHA3-256 / SHA3-512 (FIPS 202).
//! Neither hash is an elliptic-curve construction. A quantum adversary gets
//! Grover's quadratic speedup, so a 256-bit preimage costs about 2^128 work.
//! That is the standard symmetric margin; this code does not claim 256-bit
//! security against a quantum computer.

use sha3::{Digest, Sha3_256, Sha3_512};

use crate::error::{Result, err};

/// 32-byte hash. Displayed as lowercase hex.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    pub const ZERO: Hash = Hash([0u8; 32]);

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(s: &str) -> Result<Self> {
        let bytes = hex::decode(s.trim())?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| err("hash must be 32 bytes (64 hex chars)"))?;
        Ok(Hash(arr))
    }
}

impl std::fmt::Debug for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hash({})", &self.to_hex()[..16])
    }
}

impl std::fmt::Display for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

pub fn blake3_tagged(tag: &str, parts: &[&[u8]]) -> Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(tag.len() as u32).to_le_bytes());
    hasher.update(tag.as_bytes());
    for part in parts {
        hasher.update(&(*part).len().to_le_bytes());
        hasher.update(part);
    }
    Hash(*hasher.finalize().as_bytes())
}

pub fn sha3_256_tagged(tag: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha3_256::new();
    hasher.update(&(tag.len() as u32).to_le_bytes());
    hasher.update(tag.as_bytes());
    for part in parts {
        hasher.update(&(*part).len().to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

pub fn sha3_512_tagged(tag: &str, parts: &[&[u8]]) -> [u8; 64] {
    let mut hasher = Sha3_512::new();
    hasher.update(&(tag.len() as u32).to_le_bytes());
    hasher.update(tag.as_bytes());
    for part in parts {
        hasher.update(&(*part).len().to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// Bitcoin-style Merkle tree over transaction ids, with domain-separated nodes.
/// An odd trailing node is duplicated. The empty list is rejected by callers.
pub fn merkle_root(txids: &[Hash]) -> Hash {
    assert!(!txids.is_empty(), "merkle root of an empty block");
    let mut level: Vec<Hash> = txids
        .iter()
        .map(|id| blake3_tagged("QNTA/merkle/leaf/v1", &[id.as_bytes()]))
        .collect();
    while level.len() > 1 {
        if level.len() % 2 == 1 {
            level.push(level[level.len() - 1]);
        }
        let mut next = Vec::with_capacity(level.len() / 2);
        for pair in level.chunks(2) {
            next.push(blake3_tagged(
                "QNTA/merkle/node/v1",
                &[pair[0].as_bytes(), pair[1].as_bytes()],
            ));
        }
        level = next;
    }
    level[0]
}
