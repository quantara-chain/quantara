//! Pro-rata wQNTA payouts to holders of the Quantara pump.fun token.
//!
//! The pump.fun token is not wQNTA. Holders are whoever the operator's snapshot
//! file lists. This module does not query Solana and does not invent holders,
//! balances, or transaction signatures.
//!
//! Rounding dust is not paid to the last wallet. It is added to the burn so the
//! sum of transfers never exceeds the distribute share.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::error::{Result, err};

/// Default share of bought wQNTA that is distributed. The rest of that wQNTA is burned.
pub const DEFAULT_DISTRIBUTE_BPS: u32 = 5_000;

/// Recipients per planned batch. `spl-token transfer` still sends one transaction each.
pub const DEFAULT_BATCH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub owner: String,
    pub amount: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub owner: String,
    pub amount: u64,
    pub batch: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoutPlan {
    pub snapshot_id: String,
    pub mint: String,
    pub slot: u64,
    pub eligible_supply: u64,
    pub distribute_amount: u64,
    pub burn_amount: u64,
    pub rounding_dust: u64,
    pub transfers: Vec<Transfer>,
    pub excluded: Vec<String>,
    pub below_min: u64,
}

/// Split acquired wQNTA. Remainder from integer division stays on the burn side.
pub fn split_acquired(acquired: u64, distribute_bps: u32) -> Result<(u64, u64)> {
    if distribute_bps > 10_000 {
        return Err(err("distribute basis points must be between 0 and 10000"));
    }
    let distribute = (acquired as u128)
        .checked_mul(distribute_bps as u128)
        .ok_or_else(|| err("split overflow"))?
        / 10_000;
    let distribute = distribute as u64;
    Ok((distribute, acquired - distribute))
}

pub fn parse_snapshot(bytes: &[u8]) -> Result<(String, u64, Vec<Holder>)> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| err(e.to_string()))?;
    let mint = value["mint"].as_str().unwrap_or("").trim().to_string();
    if mint.is_empty() {
        return Err(err("snapshot mint is required; this tool does not assume one"));
    }
    let slot = value["slot"].as_u64().unwrap_or(0);
    let rows = value["holders"]
        .as_array()
        .ok_or_else(|| err("snapshot holders must be a list"))?;
    let mut holders = Vec::with_capacity(rows.len());
    let mut seen = BTreeSet::new();
    for row in rows {
        let owner = row["owner"].as_str().unwrap_or("").trim().to_string();
        if owner.is_empty() || owner.chars().any(|c| c.is_whitespace()) {
            return Err(err("holder owner is empty or contains whitespace"));
        }
        if !seen.insert(owner.clone()) {
            return Err(err(format!("duplicate holder {owner}")));
        }
        let amount = match &row["amount"] {
            Value::Number(n) => n.as_u64().ok_or_else(|| err("holder amount does not fit u64"))?,
            Value::String(s) => s
                .parse::<u64>()
                .map_err(|_| err("holder amount is not an integer"))?,
            _ => return Err(err("holder amount must be an integer")),
        };
        holders.push(Holder { owner, amount });
    }
    Ok((mint, slot, holders))
}

pub fn plan_payout(
    mint: &str,
    slot: u64,
    holders: &[Holder],
    acquired: u64,
    distribute_bps: u32,
    min_balance: u64,
    batch_size: usize,
    exclude: &BTreeSet<String>,
) -> Result<PayoutPlan> {
    if batch_size == 0 {
        return Err(err("payout batch size must be at least 1"));
    }
    let (mut distribute_amount, mut burn_amount) = split_acquired(acquired, distribute_bps)?;
    let mut eligible = Vec::new();
    let mut excluded = Vec::new();
    let mut below_min = 0u64;
    for holder in holders {
        if exclude.contains(&holder.owner) {
            excluded.push(holder.owner.clone());
            continue;
        }
        if holder.amount < min_balance || holder.amount == 0 {
            below_min += 1;
            continue;
        }
        eligible.push(holder.clone());
    }
    let snapshot_id = snapshot_id(mint, slot, holders);
    let eligible_supply: u128 = eligible.iter().map(|h| h.amount as u128).sum();
    if eligible_supply > u64::MAX as u128 {
        return Err(err("eligible supply does not fit in 64 bits"));
    }
    if eligible_supply == 0 {
        burn_amount = burn_amount.saturating_add(distribute_amount);
        return Ok(PayoutPlan {
            snapshot_id,
            mint: mint.to_string(),
            slot,
            eligible_supply: 0,
            distribute_amount: 0,
            burn_amount,
            rounding_dust: distribute_amount,
            transfers: Vec::new(),
            excluded,
            below_min,
        });
    }
    let mut transfers = Vec::new();
    let mut paid = 0u64;
    for (index, holder) in eligible.iter().enumerate() {
        let share = ((distribute_amount as u128) * (holder.amount as u128) / eligible_supply) as u64;
        if share == 0 {
            continue;
        }
        paid = paid.saturating_add(share);
        transfers.push(Transfer {
            owner: holder.owner.clone(),
            amount: share,
            batch: (index / batch_size) as u32,
        });
    }
    let dust = distribute_amount.saturating_sub(paid);
    burn_amount = burn_amount.saturating_add(dust);
    distribute_amount = paid;
    // Re-number batches after zero-share rows were dropped, so a batch is a
    // contiguous group of people who actually receive coins.
    for (index, transfer) in transfers.iter_mut().enumerate() {
        transfer.batch = (index / batch_size) as u32;
    }
    Ok(PayoutPlan {
        snapshot_id,
        mint: mint.to_string(),
        slot,
        eligible_supply: eligible_supply as u64,
        distribute_amount,
        burn_amount,
        rounding_dust: dust,
        transfers,
        excluded,
        below_min,
    })
}

pub fn snapshot_id(mint: &str, slot: u64, holders: &[Holder]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"QNTA/payout-snapshot/v1");
    hasher.update(mint.as_bytes());
    hasher.update(&slot.to_le_bytes());
    let mut rows = holders.to_vec();
    rows.sort_by(|a, b| a.owner.cmp(&b.owner).then(a.amount.cmp(&b.amount)));
    for row in rows {
        hasher.update(row.owner.as_bytes());
        hasher.update(&[0]);
        hasher.update(&row.amount.to_le_bytes());
    }
    hex::encode(hasher.finalize().as_bytes())
}

pub fn plan_json(plan: &PayoutPlan) -> Value {
    json!({
        "snapshot_id": plan.snapshot_id,
        "mint": plan.mint,
        "slot": plan.slot,
        "eligible_supply": plan.eligible_supply,
        "distribute_amount": plan.distribute_amount,
        "burn_amount": plan.burn_amount,
        "rounding_dust": plan.rounding_dust,
        "excluded": plan.excluded,
        "below_min": plan.below_min,
        "transfers": plan.transfers.iter().map(|t| json!({
            "owner": t.owner,
            "amount": t.amount,
            "batch": t.batch,
        })).collect::<Vec<_>>(),
    })
}

pub fn write_plan(path: &Path, plan: &PayoutPlan) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, serde_json::to_vec_pretty(&plan_json(plan))?)?;
    Ok(())
}

fn done_key(snapshot_id: &str, owner: &str) -> String {
    format!("{snapshot_id}:{owner}")
}

pub fn load_done(path: &Path) -> Result<BTreeMap<String, String>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let bytes = fs::read(path)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| err(e.to_string()))?;
    let mut out = BTreeMap::new();
    if let Some(map) = value.get("submitted").and_then(|v| v.as_object()) {
        for (key, sig) in map {
            if let Some(sig) = sig.as_str() {
                out.insert(key.clone(), sig.to_string());
            }
        }
    }
    Ok(out)
}

pub fn pending<'a>(plan: &'a PayoutPlan, done: &BTreeMap<String, String>) -> Vec<&'a Transfer> {
    plan.transfers
        .iter()
        .filter(|t| !done.contains_key(&done_key(&plan.snapshot_id, &t.owner)))
        .collect()
}

/// Record a signature that a Solana tool actually printed. Rejects anything that
/// is not a Solana transaction signature, so a dry-run note cannot become a link.
pub fn mark_submitted(path: &Path, snapshot_id: &str, owner: &str, signature: &str) -> Result<()> {
    if solana_tx_link(signature, "").is_none() {
        return Err(err(
            "signature is not a Solana transaction signature; nothing was recorded",
        ));
    }
    let mut done = load_done(path)?;
    done.insert(done_key(snapshot_id, owner), signature.to_string());
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let submitted = done
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect::<serde_json::Map<_, _>>();
    fs::write(path, serde_json::to_vec_pretty(&json!({ "submitted": submitted }))?)?;
    Ok(())
}

pub fn solana_tx_link(signature: &str, rpc_url: &str) -> Option<String> {
    if !is_solana_signature(signature) {
        return None;
    }
    let url = if rpc_url.contains("devnet") {
        format!("https://solscan.io/tx/{signature}?cluster=devnet")
    } else if rpc_url.contains("testnet") {
        format!("https://solscan.io/tx/{signature}?cluster=testnet")
    } else if rpc_url.is_empty() {
        format!("https://solscan.io/tx/{signature}")
    } else {
        format!("https://solscan.io/tx/{signature}")
    };
    Some(url)
}

fn is_solana_signature(signature: &str) -> bool {
    let n = signature.len();
    (86..=90).contains(&n)
        && signature.bytes().all(|b| {
            matches!(b,
                b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z'
            )
        })
}

pub fn exclude_from_env() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for key in [
        "QNTA_PAYOUT_EXCLUDE",
        "QNTA_BRIDGE_WALLET",
        "QNTA_BURN_WALLET",
        "QNTA_DEV_WALLET",
        "QNTA_LP_WALLETS",
        "QNTA_POOL_VAULTS",
        "QNTA_FEE_WALLET",
    ] {
        if let Ok(raw) = std::env::var(key) {
            for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
                let part = part.trim();
                if !part.is_empty() {
                    out.insert(part.to_string());
                }
            }
        }
    }
    out
}

pub fn html_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}
