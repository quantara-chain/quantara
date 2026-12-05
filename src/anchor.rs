//! Post the latest Quantara tip to Solana's Memo program.
//!
//! The signer is a Solana ed25519 key supplied in the environment. It is not a
//! Quantara spend key, and Quantara consensus still has no elliptic-curve signatures.
//! Anyone can read the memo and compare the height and hash with a Quantara node.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde_json::{json, Value};

use crate::error::{Result, err};
use crate::hashutil::Hash;

pub const MEMO_PROGRAM: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";

/// Solana address that signs anchors. The keypair is not in this repo.
pub const ANCHOR_PUBKEY: &str = "F4HpJ9q4RUvVNp53LKDtPB52KFTVGN2ui9q7ZmnjUe5D";

#[derive(Clone, Debug)]
pub struct AnchorRecord {
    pub height: u64,
    pub block_hash: String,
    pub genesis: String,
    pub memo: String,
    pub signature: Option<String>,
    pub solscan: Option<String>,
    pub dry_run: bool,
}

pub fn memo_text(height: u64, block_hash: &Hash, genesis: &Hash) -> String {
    format!(
        "Quantara anchor height={height} hash={} genesis={}",
        block_hash.to_hex(),
        genesis.to_hex()
    )
}

/// Load the anchor signer. `ANCHOR_KEYPAIR` is a filesystem path, or the secret
/// material itself when it is not a path. `SOLANA_ANCHOR_SECRET` is the same
/// material with no path. Nothing here writes the key.
pub fn load_anchor_key() -> Result<Option<SigningKey>> {
    if let Ok(value) = std::env::var("ANCHOR_KEYPAIR") {
        let value = value.trim();
        if !value.is_empty() {
            let path = std::path::Path::new(value);
            if path.is_file() {
                let bytes = std::fs::read(path)?;
                return Ok(Some(key_from_stored_bytes(&bytes)?));
            }
            if value.contains('/') || value.ends_with(".json") {
                return Err(err("ANCHOR_KEYPAIR is a path and that file does not exist"));
            }
            return Ok(Some(expect_anchor_pubkey(signing_key_from_secret(value)?)?));
        }
    }
    if let Ok(value) = std::env::var("SOLANA_ANCHOR_SECRET") {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(Some(expect_anchor_pubkey(signing_key_from_secret(value)?)?));
        }
    }
    Ok(None)
}

fn key_from_stored_bytes(bytes: &[u8]) -> Result<SigningKey> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let key = if trimmed.starts_with('[') {
        let values: Vec<u8> = serde_json::from_str(trimmed)
            .map_err(|_| err("ANCHOR_KEYPAIR file is not a Solana keypair JSON array"))?;
        key_from_bytes(&values)?
    } else {
        signing_key_from_secret(trimmed)?
    };
    expect_anchor_pubkey(key)
}

fn expect_anchor_pubkey(key: SigningKey) -> Result<SigningKey> {
    let pubkey = bs58::encode(key.verifying_key().as_bytes()).into_string();
    if pubkey != ANCHOR_PUBKEY {
        return Err(err(format!(
            "anchor keypair is for {pubkey}, expected {ANCHOR_PUBKEY}"
        )));
    }
    Ok(key)
}

pub fn signing_key_from_secret(secret: &str) -> Result<SigningKey> {
    let secret = secret.trim();
    if let Ok(bytes) = hex::decode(secret) {
        return key_from_bytes(&bytes);
    }
    let bytes = bs58::decode(secret)
        .into_vec()
        .map_err(|_| err("SOLANA_ANCHOR_SECRET is not hex or base58"))?;
    key_from_bytes(&bytes)
}

fn key_from_bytes(bytes: &[u8]) -> Result<SigningKey> {
    let seed: [u8; 32] = match bytes.len() {
        32 => bytes.try_into().unwrap(),
        64 => bytes[..32].try_into().unwrap(),
        _ => return Err(err("Solana anchor secret must be 32 or 64 bytes")),
    };
    Ok(SigningKey::from_bytes(&seed))
}

pub fn solscan_tx(signature: &str, rpc_url: &str) -> String {
    if rpc_url.contains("devnet") {
        format!("https://solscan.io/tx/{signature}?cluster=devnet")
    } else if rpc_url.contains("testnet") {
        format!("https://solscan.io/tx/{signature}?cluster=testnet")
    } else {
        format!("https://solscan.io/tx/{signature}")
    }
}

/// Build a signed legacy transaction whose only instruction is a Memo.
pub fn signed_memo_transaction(secret: &SigningKey, blockhash: [u8; 32], memo: &str) -> String {
    let message = memo_message(secret.verifying_key().as_bytes(), &blockhash, memo.as_bytes());
    let signature = secret.sign(&message);
    let mut tx = compact_len(1);
    tx.extend_from_slice(&signature.to_bytes());
    tx.extend_from_slice(&message);
    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, tx)
}

pub fn memo_message(signer: &[u8; 32], blockhash: &[u8; 32], memo: &[u8]) -> Vec<u8> {
    let program = bs58::decode(MEMO_PROGRAM)
        .into_vec()
        .expect("memo program id is valid base58");
    let mut out = Vec::new();
    out.push(1);
    out.push(0);
    out.push(1);
    out.extend(compact_len(2));
    out.extend_from_slice(signer);
    out.extend_from_slice(&program);
    out.extend_from_slice(blockhash);
    out.extend(compact_len(1));
    out.push(1);
    out.extend(compact_len(0));
    out.extend(compact_len(memo.len()));
    out.extend_from_slice(memo);
    out
}

fn compact_len(len: usize) -> Vec<u8> {
    let mut val = len;
    let mut out = Vec::new();
    loop {
        let mut elem = (val & 0x7f) as u8;
        val >>= 7;
        if val == 0 {
            out.push(elem);
            break;
        }
        elem |= 0x80;
        out.push(elem);
    }
    out
}

pub fn submit_memo(rpc_url: &str, secret: &str, memo: &str) -> Result<String> {
    submit_memo_key(rpc_url, &signing_key_from_secret(secret)?, memo)
}

pub fn submit_memo_key(rpc_url: &str, key: &SigningKey, memo: &str) -> Result<String> {
    let blockhash = latest_blockhash(rpc_url)?;
    let tx = signed_memo_transaction(key, blockhash, memo);
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "sendTransaction",
        "params": [tx, {"encoding": "base64", "skipPreflight": false}]
    });
    let response = ureq::post(rpc_url)
        .set("content-type", "application/json")
        .send_string(&body.to_string())
        .map_err(|e| err(format!("solana rpc: {e}")))?;
    let text = response
        .into_string()
        .map_err(|e| err(format!("solana rpc body: {e}")))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| err(format!("solana rpc json: {e}")))?;
    if let Some(error) = value.get("error") {
        return Err(err(format!("solana rejected the anchor: {error}")));
    }
    value["result"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| err("solana response had no signature"))
}

fn latest_blockhash(rpc_url: &str) -> Result<[u8; 32]> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getLatestBlockhash",
        "params": [{"commitment": "finalized"}]
    });
    let response = ureq::post(rpc_url)
        .set("content-type", "application/json")
        .send_string(&body.to_string())
        .map_err(|e| err(format!("solana rpc: {e}")))?;
    let text = response
        .into_string()
        .map_err(|e| err(format!("solana rpc body: {e}")))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| err(format!("solana rpc json: {e}")))?;
    let text = value["result"]["value"]["blockhash"]
        .as_str()
        .ok_or_else(|| err(format!("missing blockhash: {value}")))?;
    let bytes = bs58::decode(text)
        .into_vec()
        .map_err(|_| err("blockhash is not base58"))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| err("blockhash is not 32 bytes"))?;
    Ok(arr)
}

pub fn verify_memo_signature(pubkey: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> Result<()> {
    let key = VerifyingKey::from_bytes(pubkey).map_err(|_| err("bad solana pubkey"))?;
    let sig = Signature::from_bytes(signature);
    key.verify(message, &sig)
        .map_err(|_| err("anchor signature did not verify"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memo_transaction_signature_covers_the_message() {
        let secret = SigningKey::from_bytes(&[7u8; 32]);
        let memo = b"Quantara anchor height=3 hash=aa genesis=bb";
        let blockhash = [9u8; 32];
        let message = memo_message(secret.verifying_key().as_bytes(), &blockhash, memo);
        let raw = signed_memo_transaction(&secret, blockhash, std::str::from_utf8(memo).unwrap());
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, raw).unwrap();
        assert_eq!(bytes[0], 1);
        let signature: [u8; 64] = bytes[1..65].try_into().unwrap();
        assert_eq!(&bytes[65..], message.as_slice());
        verify_memo_signature(secret.verifying_key().as_bytes(), &message, &signature).unwrap();
        assert_eq!(bs58::decode(MEMO_PROGRAM).into_vec().unwrap().len(), 32);
    }
}
