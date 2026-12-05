//! Quantara ($QNTA): a proof-of-work chain with Bitcoin-like issuance,
//! ML-DSA-65 signatures, and ML-KEM-768 stealth outputs.
//!
//! wQNTA is the name of the wrapped Solana asset. The pump.fun token is a
//! separate Solana memecoin that uses the same brand and ticker; it is not wQNTA.

#![forbid(unsafe_code)]

pub mod bech32m;
pub mod bridge;
pub mod chain;
pub mod crypto;
pub mod error;
pub mod fees;
pub mod hashutil;
pub mod payouts;
pub mod mempool;
pub mod params;
pub mod pow;
pub mod wallet;
pub mod wire;

#[cfg(not(target_arch = "wasm32"))]
pub mod anchor;
#[cfg(not(target_arch = "wasm32"))]
pub mod http;
#[cfg(not(target_arch = "wasm32"))]
pub mod miner;
#[cfg(not(target_arch = "wasm32"))]
pub mod node;

#[cfg(test)]
mod suite;
