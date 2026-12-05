//! Solana RPC client for the wQNTA mint. Used only when dry-run is off.
//! Tests use `MockSolana` and do not open a network connection.

use std::path::Path;

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use quantara::error::{Result, err};

use qnta_relayer::{Burn, Solana, MINT_AUTHORITY, TOKEN_2022_PROGRAM, WQNTA_MINT};

const ATA_PROGRAM: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";

pub struct LiveSolana {
    pub rpc: String,
    pub mint_authority: SigningKey,
}

impl LiveSolana {
    pub fn from_env() -> Result<Option<Self>> {
        let rpc = std::env::var("SOLANA_RPC_URL").unwrap_or_default();
        let path = std::env::var("SOLANA_MINT_KEYPAIR").unwrap_or_default();
        if rpc.trim().is_empty() || path.trim().is_empty() {
            return Ok(None);
        }
        let key = load_keypair(Path::new(path.trim()))?;
        let pubkey = bs58::encode(key.verifying_key().as_bytes()).into_string();
        if pubkey != MINT_AUTHORITY {
            return Err(err(format!(
                "SOLANA_MINT_KEYPAIR is for {pubkey}, expected {MINT_AUTHORITY}"
            )));
        }
        Ok(Some(Self {
            rpc,
            mint_authority: key,
        }))
    }
}

fn load_keypair(path: &Path) -> Result<SigningKey> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim();
    let raw: Vec<u8> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).map_err(|_| err("mint keypair file is not a JSON byte array"))?
    } else if let Ok(hexed) = hex::decode(trimmed) {
        hexed
    } else {
        bs58::decode(trimmed)
            .into_vec()
            .map_err(|_| err("mint keypair file is not JSON, hex, or base58"))?
    };
    let seed: [u8; 32] = match raw.len() {
        32 => raw.try_into().unwrap(),
        64 => raw[..32].try_into().unwrap(),
        _ => return Err(err("mint keypair must be 32 or 64 bytes")),
    };
    Ok(SigningKey::from_bytes(&seed))
}

fn rpc(url: &str, method: &str, params: Value) -> Result<Value> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let response = ureq::post(url)
        .set("content-type", "application/json")
        .send_string(&body.to_string())
        .map_err(|e| err(format!("solana rpc: {e}")))?;
    let text = response
        .into_string()
        .map_err(|e| err(format!("solana rpc body: {e}")))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| err(format!("solana rpc json: {e}")))?;
    if let Some(error) = value.get("error") {
        return Err(err(format!("solana rpc error: {error}")));
    }
    Ok(value["result"].clone())
}

impl Solana for LiveSolana {
    fn token_supply(&self) -> Result<u64> {
        let result = rpc(&self.rpc, "getTokenSupply", json!([WQNTA_MINT]))?;
        result["value"]["amount"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| err("token supply missing"))
    }

    fn mint_to(&mut self, owner: &str, amount: u64, qnta_txid: &str) -> Result<String> {
        let owner_bytes = decode_pubkey(owner)?;
        let mint = decode_pubkey(WQNTA_MINT)?;
        let token_program = decode_pubkey(TOKEN_2022_PROGRAM)?;
        let ata = associated_token_address(&owner_bytes, &token_program, &mint);
        let blockhash = latest_blockhash(&self.rpc)?;
        let message = mint_message(
            self.mint_authority.verifying_key().as_bytes(),
            &mint,
            &ata,
            &owner_bytes,
            &blockhash,
            amount,
        );
        let signature = self.mint_authority.sign(&message);
        let mut tx = compact_len(1);
        tx.extend_from_slice(&signature.to_bytes());
        tx.extend_from_slice(&message);
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, tx);
        let result = rpc(
            &self.rpc,
            "sendTransaction",
            json!([encoded, {"encoding": "base64", "skipPreflight": false}]),
        )?;
        result
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| err(format!("mint for {qnta_txid} was not accepted")))
    }

    fn burns(&self) -> Result<Vec<Burn>> {
        let sigs = rpc(
            &self.rpc,
            "getSignaturesForAddress",
            json!([WQNTA_MINT, {"limit": 100, "commitment": "finalized"}]),
        )?;
        let mut out = Vec::new();
        for row in sigs.as_array().cloned().unwrap_or_default() {
            let Some(signature) = row["signature"].as_str() else {
                continue;
            };
            if row.get("err").is_some_and(|v| !v.is_null()) {
                continue;
            }
            let tx = rpc(
                &self.rpc,
                "getTransaction",
                json!([signature, {"encoding": "jsonParsed", "commitment": "finalized", "maxSupportedTransactionVersion": 0}]),
            )?;
            out.extend(qnta_relayer::burns_from_parsed(signature, &tx, WQNTA_MINT));
        }
        Ok(out)
    }
}

fn latest_blockhash(rpc_url: &str) -> Result<[u8; 32]> {
    let result = rpc(
        rpc_url,
        "getLatestBlockhash",
        json!([{"commitment": "finalized"}]),
    )?;
    let text = result["value"]["blockhash"]
        .as_str()
        .ok_or_else(|| err("missing blockhash"))?;
    let bytes = bs58::decode(text)
        .into_vec()
        .map_err(|_| err("blockhash is not base58"))?;
    bytes
        .try_into()
        .map_err(|_| err("blockhash is not 32 bytes"))
}

fn decode_pubkey(text: &str) -> Result<[u8; 32]> {
    let bytes = bs58::decode(text)
        .into_vec()
        .map_err(|_| err("pubkey is not base58"))?;
    bytes
        .try_into()
        .map_err(|_| err("pubkey is not 32 bytes"))
}

pub fn associated_token_address(owner: &[u8; 32], token_program: &[u8; 32], mint: &[u8; 32]) -> [u8; 32] {
    let program = decode_pubkey(ATA_PROGRAM).expect("ata program id");
    find_program_address(&[owner, token_program, mint], &program).0
}

fn find_program_address(seeds: &[&[u8]], program: &[u8; 32]) -> ([u8; 32], u8) {
    for bump in (0..=255).rev() {
        let mut hasher = Sha256::new();
        for seed in seeds {
            hasher.update(seed);
        }
        hasher.update([bump]);
        hasher.update(program);
        hasher.update(b"ProgramDerivedAddress");
        let hash: [u8; 32] = hasher.finalize().into();
        if VerifyingKey::from_bytes(&hash).is_err() {
            return (hash, bump);
        }
    }
    panic!("no PDA bump");
}

fn mint_message(
    authority: &[u8; 32],
    mint: &[u8; 32],
    ata: &[u8; 32],
    owner: &[u8; 32],
    blockhash: &[u8; 32],
    amount: u64,
) -> Vec<u8> {
    let system = decode_pubkey(SYSTEM_PROGRAM).unwrap();
    let token_program = decode_pubkey(TOKEN_2022_PROGRAM).unwrap();
    let ata_program = decode_pubkey(ATA_PROGRAM).unwrap();
    let mut out = Vec::new();
    out.push(1);
    out.push(0);
    out.push(4);
    out.extend(compact_len(7));
    out.extend_from_slice(authority);
    out.extend_from_slice(mint);
    out.extend_from_slice(ata);
    out.extend_from_slice(owner);
    out.extend_from_slice(&system);
    out.extend_from_slice(&token_program);
    out.extend_from_slice(&ata_program);
    out.extend_from_slice(blockhash);
    out.extend(compact_len(2));
    out.push(6);
    out.extend(compact_len(6));
    for index in [0u8, 2, 3, 1, 4, 5] {
        out.push(index);
    }
    out.extend(compact_len(1));
    out.push(1);
    out.push(5);
    out.extend(compact_len(3));
    for index in [1u8, 2, 0] {
        out.push(index);
    }
    let mut data = vec![7u8];
    data.extend_from_slice(&amount.to_le_bytes());
    out.extend(compact_len(data.len()));
    out.extend_from_slice(&data);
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
