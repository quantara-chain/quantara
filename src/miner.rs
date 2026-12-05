//! CPU miner. Proof of work is a BLAKE3-256 hash of the header under the compact target.
//! The devnet target is intentionally easy so a laptop finds blocks immediately.

use crate::chain::Chain;
use crate::crypto::{WalletKeys, seal_output};
use crate::mempool::Mempool;
use crate::error::{Result, err};
use crate::hashutil::Hash;
use crate::params::{BLOCK_VERSION, TX_VERSION, subsidy};
use crate::pow::hash_meets_target;
use crate::hashutil::merkle_root;
use crate::wire::{
    Block, BlockHeader, OutPoint, Transaction, TxIn, TxOut, Witness, coinbase_script, inputs_hash,
};

pub struct Assembled {
    pub block: Block,
    pub hash: Hash,
}

pub struct Template {
    pub height: u64,
    pub prev: Hash,
    pub bits: u32,
    pub time: u64,
    pub subsidy: u64,
    pub fees: u64,
    pub coinbase_value: u64,
    pub txs: Vec<Transaction>,
}

pub fn build_template(chain: &Chain, mempool: &Mempool, now: u64) -> Result<Template> {
    let parent = chain.tip_hash();
    let mtp = chain.median_time_at(parent).unwrap_or(0);
    let time = now.max(mtp.saturating_add(1));
    let mut fees = 0u64;
    let mut txs = Vec::new();
    let spend_height = chain.height() + 1;
    for tx in mempool.transactions() {
        if chain.check_tx_contextual(&tx, spend_height).is_err() {
            continue;
        }
        fees = fees.saturating_add(chain.tx_fee(&tx)?);
        txs.push(tx);
    }
    let subsidy = crate::params::subsidy(spend_height);
    Ok(Template {
        height: spend_height,
        prev: parent,
        bits: chain.expected_bits_after(parent)?,
        time,
        subsidy,
        fees,
        coinbase_value: subsidy + fees + chain.vault_drip(),
        txs,
    })
}

/// Build and mine a block extending `parent`, paying `coinbase_value` to `wallet`.
pub fn assemble_on(
    chain: &Chain,
    parent: Hash,
    wallet: &WalletKeys,
    txs: &[Transaction],
    coinbase_value: u64,
    time: u64,
) -> Result<Assembled> {
    let parent_block = chain
        .block(&parent)
        .ok_or_else(|| err("mine: unknown parent"))?;
    let parent_height = chain
        .height_of(parent)
        .ok_or_else(|| err("mine: parent has no height"))?;
    let height = parent_height + 1;
    let bits = chain.expected_bits_after(parent)?;
    let coinbase = coinbase_tx(wallet, height, coinbase_value)?;
    let mut all = Vec::with_capacity(1 + txs.len());
    all.push(coinbase);
    all.extend_from_slice(txs);
    let merkle = merkle_root(&all.iter().map(|tx| tx.txid()).collect::<Vec<_>>());
    let mut header = BlockHeader {
        version: BLOCK_VERSION,
        prev: parent,
        merkle_root: merkle,
        time,
        bits,
        nonce: 0,
    };
    // Regtest difficulty hits in a handful of hashes. Cap the search so a
    // target bug fails the test instead of hanging it.
    for nonce in 0..5_000_000u64 {
        header.nonce = nonce;
        let hash = header.hash();
        if hash_meets_target(&hash, bits)? {
            let _ = parent_block;
            return Ok(Assembled {
                block: Block { header, txs: all },
                hash,
            });
        }
    }
    Err(err("miner gave up before finding a block"))
}

pub fn mine_one(chain: &Chain, wallet: &WalletKeys, txs: &[Transaction], time: u64) -> Result<Assembled> {
    let fees = txs.iter().try_fold(0u64, |acc, tx| {
        Ok::<u64, crate::error::Error>(acc + chain.tx_fee(tx)?)
    })?;
    let height = chain.height() + 1;
    let value = subsidy(height) + fees + chain.vault_drip();
    assemble_on(chain, chain.tip_hash(), wallet, txs, value, time)
}

fn coinbase_tx(wallet: &WalletKeys, height: u64, value: u64) -> Result<Transaction> {
    let input = TxIn {
        prev: OutPoint::coinbase(),
        sequence: u32::MAX,
        witness: Witness::Coinbase(coinbase_script(height, b"qnta")),
    };
    let ih = inputs_hash(&[input.clone()]);
    let mut outputs = Vec::new();
    if value > 0 {
        let sealed = seal_output(&ih, 0, value, &wallet.address_keys(), "")?;
        outputs.push(TxOut::Pay {
            value,
            kem_ct: sealed.kem_ct,
            view_tag: sealed.view_tag,
            payload: sealed.payload,
            spend_commit: sealed.spend_commit,
        });
    }
    Ok(Transaction {
        version: TX_VERSION,
        inputs: vec![input],
        outputs,
        lock_time: 0,
        token: None,
    })
}

/// Mine `count` blocks through a running node's RPC, paying the wallet.
pub fn mine_via_rpc(rpc: &str, wallet: &WalletKeys, count: u32) -> Result<Vec<Hash>> {
    let mut hashes = Vec::with_capacity(count as usize);
    for _ in 0..count {
        hashes.push(mine_one_via_rpc(rpc, wallet)?);
    }
    Ok(hashes)
}

pub fn mine_one_via_rpc(rpc: &str, wallet: &WalletKeys) -> Result<Hash> {
    let mut last_error = err("miner never submitted a block");
    for _ in 0..8 {
        let template = fetch_template(rpc)?;
        let coinbase = coinbase_tx(wallet, template.height, template.coinbase_value)?;
        let mut txs = Vec::with_capacity(1 + template.txs.len());
        txs.push(coinbase);
        txs.extend(template.txs);
        let merkle = merkle_root(&txs.iter().map(|tx| tx.txid()).collect::<Vec<_>>());
        let mut header = BlockHeader {
            version: BLOCK_VERSION,
            prev: template.prev,
            merkle_root: merkle,
            time: template.time,
            bits: template.bits,
            nonce: 0,
        };
        let mut found = None;
        for nonce in 0..5_000_000u64 {
            header.nonce = nonce;
            let hash = header.hash();
            if hash_meets_target(&hash, template.bits)? {
                found = Some(Block { header, txs });
                break;
            }
        }
        let Some(block) = found else {
            return Err(err("miner gave up before finding a block"));
        };
        let hash = block.hash();
        match submit_block(rpc, &block) {
            Ok(()) => return Ok(hash),
            Err(e) => last_error = e,
        }
    }
    Err(last_error)
}

fn fetch_template(rpc: &str) -> Result<Template> {
    let (status, body) = crate::http::request("GET", &format!("{rpc}/template"), None)?;
    if status != 200 {
        return Err(err(format!(
            "template request failed: {}",
            String::from_utf8_lossy(&body)
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&body)?;
    let txs_hex = v["txs_hex"].as_array().cloned().unwrap_or_default();
    let mut txs = Vec::new();
    for item in txs_hex {
        let hex_str = item.as_str().ok_or_else(|| err("template tx is not a string"))?;
        txs.push(Transaction::decode(&hex::decode(hex_str)?)?);
    }
    Ok(Template {
        height: v["height"].as_u64().ok_or_else(|| err("template height"))?,
        prev: Hash::from_hex(v["prev"].as_str().unwrap_or(""))?,
        bits: u32::from_str_radix(v["bits"].as_str().unwrap_or(""), 16)
            .map_err(|_| err("template bits"))?,
        time: v["time"].as_u64().ok_or_else(|| err("template time"))?,
        coinbase_value: v["coinbase_value"]
            .as_u64()
            .ok_or_else(|| err("template coinbase value"))?,
        subsidy: v["subsidy"].as_u64().unwrap_or(0),
        fees: v["fees"].as_u64().unwrap_or(0),
        txs,
    })
}

fn submit_block(rpc: &str, block: &Block) -> Result<()> {
    let body = hex::encode(block.encode());
    let (status, response) = crate::http::request("POST", &format!("{rpc}/block"), Some(body.as_bytes()))?;
    if status != 200 {
        return Err(err(format!(
            "block rejected: {}",
            String::from_utf8_lossy(&response)
        )));
    }
    Ok(())
}
