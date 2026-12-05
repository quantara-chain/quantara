//! CLI wallet. Keys stay on the client. The node never sees a spend seed.
//!
//! Scanning tries every output. A hit needs a successful ML-KEM decapsulation,
//! an AEAD open, and a spend-commitment match against this wallet's long-term key.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::chain::Chain;
use crate::crypto::{WalletKeys, open_output, seal_output, SealedOutput};
use crate::error::{Result, err};
use crate::hashutil::Hash;
use crate::params::{COINBASE_MATURITY, TICKER, format_amount};
use crate::wire::{Block, OutPoint, Transaction, TxIn, TxOut, Witness, inputs_hash};

#[derive(Clone, Debug)]
pub struct OwnedOutput {
    pub outpoint: OutPoint,
    pub height: u64,
    pub value: u64,
    pub memo: String,
    pub rho: [u8; 32],
    pub spent: bool,
    pub coinbase: bool,
}

#[derive(Clone, Debug)]
pub struct Scan {
    pub tip_height: u64,
    pub outputs: Vec<OwnedOutput>,
}

impl Scan {
    pub fn unspent_mature(&self) -> Vec<&OwnedOutput> {
        self.outputs
            .iter()
            .filter(|o| !o.spent && self.is_mature(o))
            .collect()
    }

    pub fn is_mature(&self, output: &OwnedOutput) -> bool {
        if !output.coinbase {
            return true;
        }
        self.tip_height + 1 >= output.height + COINBASE_MATURITY
    }

    pub fn balance(&self) -> (u64, u64) {
        let mut mature = 0u64;
        let mut immature = 0u64;
        for output in &self.outputs {
            if output.spent {
                continue;
            }
            if self.is_mature(output) {
                mature += output.value;
            } else {
                immature += output.value;
            }
        }
        (mature, immature)
    }
}

#[derive(Serialize, Deserialize)]
struct WalletFile {
    version: u32,
    label: String,
    master_seed_hex: String,
}

pub fn save_wallet(path: &Path, label: &str, keys: &WalletKeys) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let file = WalletFile {
        version: 1,
        label: label.to_string(),
        master_seed_hex: hex::encode(keys.master_seed()),
    };
    let json = serde_json::to_vec_pretty(&file)?;
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(path)?;
    f.write_all(&json)?;
    Ok(())
}

pub fn load_wallet(path: &Path) -> Result<WalletKeys> {
    let file: WalletFile = serde_json::from_slice(&fs::read(path)?)?;
    if file.version != 1 {
        return Err(err("unsupported wallet version"));
    }
    let bytes = hex::decode(file.master_seed_hex.trim())?;
    let seed: [u8; 32] = bytes
        .try_into()
        .map_err(|_| err("wallet seed must be 32 bytes"))?;
    Ok(WalletKeys::from_master(seed))
}

pub fn scan_chain(keys: &WalletKeys, chain: &Chain) -> Result<Scan> {
    let blocks = chain.blocks_from(0, usize::MAX);
    let owned: Vec<(u64, Block)> = blocks.into_iter().map(|(h, b)| (h, b.clone())).collect();
    scan_blocks(keys, &owned, chain.height())
}

pub fn scan_blocks(keys: &WalletKeys, blocks: &[(u64, Block)], tip_height: u64) -> Result<Scan> {
    let mut outputs = Vec::new();
    for (height, block) in blocks {
        for tx in &block.txs {
            let coinbase = tx.is_coinbase();
            for input in &tx.inputs {
                if let Some(found) = outputs.iter_mut().find(|o: &&mut OwnedOutput| o.outpoint == input.prev) {
                    found.spent = true;
                }
            }
            let ih = inputs_hash(&tx.inputs);
            let txid = tx.txid();
            for (vout, output) in tx.outputs.iter().enumerate() {
                let TxOut::Pay {
                    value,
                    kem_ct,
                    view_tag,
                    payload,
                    spend_commit,
                } = output
                else {
                    continue;
                };
                let sealed = SealedOutput {
                    kem_ct: kem_ct.clone(),
                    view_tag: *view_tag,
                    payload: payload.clone(),
                    spend_commit: *spend_commit,
                };
                if let Some(opened) = open_output(keys, &ih, vout as u32, *value, &sealed)? {
                    outputs.push(OwnedOutput {
                        outpoint: OutPoint {
                            txid,
                            vout: vout as u32,
                        },
                        height: *height,
                        value: *value,
                        memo: opened.memo,
                        rho: opened.rho,
                        spent: false,
                        coinbase,
                    });
                }
            }
        }
    }
    Ok(Scan { tip_height, outputs })
}

pub fn create_payment(
    keys: &WalletKeys,
    scan: &Scan,
    to_address: &str,
    amount: u64,
    memo: &str,
) -> Result<Transaction> {
    let recipient = crate::crypto::decode_address(to_address)?;
    build_spend(keys, scan, amount, None, None, |ih, inputs_value| {
        let mut outputs = vec![pay_output(&recipient, ih, 0, amount, memo)?];
        let change = inputs_value - amount;
        if change > 0 {
            outputs.push(pay_output(&keys.address_keys(), ih, 1, change, "")?);
        }
        Ok(outputs)
    })
}

/// Destroy `amount` base units. The burn output is not a UTXO, so the coins
/// are permanently unspendable and the circulating supply falls.
/// Issue or transfer a native token. `kept` QNTA stays on the pay outputs and `fee` is the QNTA fee.
pub fn create_token_tx(
    keys: &WalletKeys,
    scan: &Scan,
    kept: u64,
    fee: u64,
    pin: Option<OutPoint>,
    token: crate::wire::TokenOp,
    outputs_for: impl FnOnce(&[u8; 32], u64) -> Result<Vec<TxOut>>,
) -> Result<Transaction> {
    let need = kept.checked_add(fee).ok_or_else(|| err("amount overflows"))?;
    build_spend(keys, scan, need, pin, Some(token), outputs_for)
}

pub fn pay_to(
    recipient: &crate::crypto::AddressKeys,
    inputs_hash: &[u8; 32],
    index: u32,
    value: u64,
    memo: &str,
) -> Result<TxOut> {
    pay_output(recipient, inputs_hash, index, value, memo)
}

pub fn create_burn(keys: &WalletKeys, scan: &Scan, amount: u64) -> Result<Transaction> {
    build_spend(keys, scan, amount, None, None, |ih, inputs_value| {
        let mut outputs = vec![TxOut::Burn { value: amount }];
        let change = inputs_value - amount;
        if change > 0 {
            outputs.push(pay_output(&keys.address_keys(), ih, 1, change, "")?);
        }
        Ok(outputs)
    })
}

/// Move already-minted coins into the reward vault. This does not mint.
pub fn create_vault_deposit(keys: &WalletKeys, scan: &Scan, amount: u64) -> Result<Transaction> {
    build_spend(keys, scan, amount, None, None, |ih, inputs_value| {
        let mut outputs = vec![TxOut::Vault { value: amount }];
        let change = inputs_value - amount;
        if change > 0 {
            outputs.push(pay_output(&keys.address_keys(), ih, 1, change, "")?);
        }
        Ok(outputs)
    })
}

fn build_spend<F>(
    keys: &WalletKeys,
    scan: &Scan,
    amount: u64,
    pin: Option<OutPoint>,
    token: Option<crate::wire::TokenOp>,
    outputs_for: F,
) -> Result<Transaction>
where
    F: FnOnce(&[u8; 32], u64) -> Result<Vec<TxOut>>,
{
    let mut coins: Vec<&OwnedOutput> = scan.unspent_mature();
    if let Some(pin) = pin {
        coins.sort_by_key(|o| o.outpoint != pin);
    } else {
        coins.sort_by_key(|o| std::cmp::Reverse(o.value));
    }
    let mut selected = Vec::new();
    let mut total = 0u64;
    for coin in coins {
        total = total.saturating_add(coin.value);
        selected.push(coin);
        if total >= amount {
            break;
        }
    }
    if total < amount {
        let (mature, immature) = scan.balance();
        return Err(err(format!(
            "not enough mature {TICKER}: need {}, have {} mature and {} still confirming",
            format_amount(amount),
            format_amount(mature),
            format_amount(immature)
        )));
    }
    let mut inputs = Vec::new();
    for coin in &selected {
        inputs.push(TxIn {
            prev: coin.outpoint,
            sequence: u32::MAX,
            witness: Witness::Spend {
                auth_pk: keys.spend_pk().to_vec(),
                rho: coin.rho,
                sig: vec![0u8; crate::params::SIG_LEN],
            },
        });
    }
    let ih = inputs_hash(&inputs);
    let outputs = outputs_for(&ih, total)?;
    let mut tx = Transaction {
        version: if token.is_none() {
            crate::params::TX_VERSION
        } else {
            crate::params::TX_VERSION_TOKEN
        },
        inputs,
        outputs,
        lock_time: 0,
        token,
    };
    for index in 0..tx.inputs.len() {
        let message = tx.signing_message(index as u32);
        let sig = keys.sign(&message)?;
        let Witness::Spend { sig: slot, .. } = &mut tx.inputs[index].witness else {
            return Err(err("internal: expected a spend witness"));
        };
        *slot = sig;
    }
    Ok(tx)
}

fn pay_output(
    recipient: &crate::crypto::AddressKeys,
    inputs_hash: &[u8; 32],
    index: u32,
    value: u64,
    memo: &str,
) -> Result<TxOut> {
    let sealed = seal_output(inputs_hash, index, value, recipient, memo)?;
    Ok(TxOut::Pay {
        value,
        kem_ct: sealed.kem_ct,
        view_tag: sealed.view_tag,
        payload: sealed.payload,
        spend_commit: sealed.spend_commit,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn scan_rpc(keys: &WalletKeys, rpc: &str) -> Result<Scan> {
    let (status, blocks) = fetch_chain(rpc)?;
    scan_blocks(keys, &blocks, status)
}

/// Accept a full payment code, or a short address registered on `rpc`.
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_paycode(rpc: &str, to: &str) -> Result<String> {
    if crate::crypto::decode_address(to).is_ok() {
        return Ok(to.trim().to_string());
    }
    let _ = crate::crypto::decode_address_id(to)?;
    let (code, body) = crate::http::request(
        "GET",
        &format!("{rpc}/paycode?id={to}"),
        None,
    )?;
    if code != 200 {
        return Err(err(format!(
            "address is not registered: {}",
            String::from_utf8_lossy(&body)
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&body)?;
    v["paycode"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| err("paycode response was empty"))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn publish_paycode(rpc: &str, paycode: &str) -> Result<()> {
    let (code, body) = crate::http::request("POST", &format!("{rpc}/paycode"), Some(paycode.as_bytes()))?;
    if code != 200 {
        return Err(err(format!(
            "could not register address: {}",
            String::from_utf8_lossy(&body)
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn submit_tx(rpc: &str, tx: &Transaction) -> Result<Hash> {
    let (code, body) = crate::http::request(
        "POST",
        &format!("{rpc}/tx"),
        Some(hex::encode(tx.encode()).as_bytes()),
    )?;
    let text = String::from_utf8_lossy(&body);
    if code != 200 {
        return Err(err(format!("node rejected the transaction: {text}")));
    }
    let v: serde_json::Value = serde_json::from_slice(&body)?;
    Hash::from_hex(v["txid"].as_str().unwrap_or(""))
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_chain(rpc: &str) -> Result<(u64, Vec<(u64, Block)>)> {
    let (code, body) = crate::http::request("GET", &format!("{rpc}/status"), None)?;
    if code != 200 {
        return Err(err(format!("status failed: {}", String::from_utf8_lossy(&body))));
    }
    let status: serde_json::Value = serde_json::from_slice(&body)?;
    let tip = status["height"].as_u64().unwrap_or(0);
    let mut blocks = Vec::new();
    let mut from = 0u64;
    while from <= tip {
        let (code, body) = crate::http::request(
            "GET",
            &format!("{rpc}/blocks?from={from}&limit=20"),
            None,
        )?;
        if code != 200 {
            return Err(err(format!(
                "blocks failed: {}",
                String::from_utf8_lossy(&body)
            )));
        }
        let page: serde_json::Value = serde_json::from_slice(&body)?;
        let arr = page["blocks"].as_array().cloned().unwrap_or_default();
        if arr.is_empty() {
            break;
        }
        for item in arr {
            let height = item["height"].as_u64().unwrap_or(0);
            let raw = hex::decode(item["hex"].as_str().unwrap_or(""))?;
            blocks.push((height, Block::decode(&raw)?));
            from = height + 1;
        }
    }
    Ok((tip, blocks))
}
