//! Client-side Quantara wallet. The seed is returned to the page and never sent anywhere by this module.

use quantara::crypto::WalletKeys;
use quantara::params::parse_amount;
use quantara::wallet::{create_payment, scan_blocks};
use quantara::wire::Block;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub fn create_wallet() -> String {
    let keys = WalletKeys::generate();
    wallet_json(&keys)
}

#[wasm_bindgen]
pub fn wallet_from_seed(seed_hex: &str) -> String {
    match seed_bytes(seed_hex) {
        Ok(seed) => wallet_json(&WalletKeys::from_master(seed)),
        Err(e) => error_json(&e),
    }
}

#[wasm_bindgen]
pub fn scan(seed_hex: &str, blocks_json: &str, tip: u64) -> String {
    let keys = match keys_from(seed_hex) {
        Ok(keys) => keys,
        Err(e) => return error_json(&e),
    };
    let blocks = match parse_blocks(blocks_json) {
        Ok(blocks) => blocks,
        Err(e) => return error_json(&e),
    };
    match scan_blocks(&keys, &blocks, tip) {
        Ok(scan) => {
            let (mature, immature) = scan.balance();
            let outputs: Vec<_> = scan
                .outputs
                .iter()
                .map(|o| {
                    serde_json::json!({
                        "height": o.height,
                        "value": o.value,
                        "memo": o.memo,
                        "spent": o.spent,
                        "mature": scan.is_mature(o),
                        "txid": o.outpoint.txid.to_string(),
                    })
                })
                .collect();
            serde_json::json!({
                "mature": mature,
                "immature": immature,
                "outputs": outputs,
            })
            .to_string()
        }
        Err(e) => error_json(&e.to_string()),
    }
}

#[wasm_bindgen]
pub fn build_payment(
    seed_hex: &str,
    blocks_json: &str,
    tip: u64,
    to: &str,
    amount: &str,
    memo: &str,
) -> String {
    let keys = match keys_from(seed_hex) {
        Ok(keys) => keys,
        Err(e) => return error_json(&e),
    };
    let blocks = match parse_blocks(blocks_json) {
        Ok(blocks) => blocks,
        Err(e) => return error_json(&e),
    };
    let amount = match parse_amount(amount) {
        Ok(amount) => amount,
        Err(e) => return error_json(&e.to_string()),
    };
    let scan = match scan_blocks(&keys, &blocks, tip) {
        Ok(scan) => scan,
        Err(e) => return error_json(&e.to_string()),
    };
    match create_payment(&keys, &scan, to, amount, memo) {
        Ok(tx) => serde_json::json!({
            "tx_hex": hex::encode(tx.encode()),
            "txid": tx.txid().to_string(),
        })
        .to_string(),
        Err(e) => error_json(&e.to_string()),
    }
}

fn wallet_json(keys: &WalletKeys) -> String {
    serde_json::json!({
        "seed_hex": hex::encode(keys.master_seed()),
        "address": keys.address(),
        "paycode": keys.paycode(),
    })
    .to_string()
}

fn keys_from(seed_hex: &str) -> Result<WalletKeys, String> {
    Ok(WalletKeys::from_master(seed_bytes(seed_hex)?))
}

fn seed_bytes(seed_hex: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(seed_hex.trim()).map_err(|e| e.to_string())?;
    bytes
        .try_into()
        .map_err(|_| "seed must be 32 bytes".to_string())
}

fn parse_blocks(blocks_json: &str) -> Result<Vec<(u64, Block)>, String> {
    let value: serde_json::Value = serde_json::from_str(blocks_json).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for item in value.as_array().ok_or("blocks must be a list")? {
        let height = item["height"].as_u64().ok_or("block height")?;
        let raw = hex::decode(item["hex"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
        let block = Block::decode(&raw).map_err(|e| e.to_string())?;
        out.push((height, block));
    }
    Ok(out)
}

fn error_json(message: &str) -> String {
    serde_json::json!({"error": message}).to_string()
}
