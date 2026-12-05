//! Creator-fee engine for the Quantara pump.fun token.
//!
//! There is one pump.fun memecoin and it is branded Quantara ($QNTA). It is not
//! wQNTA. wQNTA is the SPL token backed by native QNTA locked at the bridge.
//!
//! Claimed creator fees are SOL. The default SOL split is 80% / 20%:
//! - 80% (`QNTA_BURN_BPS`) is the buyback budget. It is swapped to wQNTA.
//!   Of that wQNTA, half (`QNTA_DISTRIBUTE_BPS`, default 5000) is paid pro-rata
//!   to holders of the Quantara pump.fun token, and half is burned. The bridge
//!   destroys the same native QNTA as the burned wQNTA.
//! - 20% is transferred as SOL to the owner address from the environment.
//!   No owner address is compiled into the binary.
//!
//! The buyback buys wQNTA on the wQNTA/SOL pool. A second pool, the pump.fun
//! token against wQNTA, is a separate market. It is not a hop in the default
//! route. `QNTA_BUYBACK_ROUTE=via-pump-pool` does take that hop, and that hop
//! buys the pump.fun token briefly on the way to wQNTA.
//!
//! Holder rows come from an operator snapshot file. Nothing here fabricates a
//! holder list or a Solana signature.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::error::{Result, err};
use crate::params::{TICKER, WRAPPED_TICKER};
use crate::payouts::DEFAULT_DISTRIBUTE_BPS;

pub const DEFAULT_BURN_BPS: u32 = 8_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Split {
    pub claimed_lamports: u64,
    pub burn_bps: u32,
    pub burn_lamports: u64,
    pub owner_lamports: u64,
}

#[derive(Clone, Debug)]
pub struct FeeConfig {
    pub burn_bps: u32,
    pub distribute_bps: u32,
    pub owner_address: String,
    pub dry_run: bool,
    pub claimed_lamports: u64,
    pub pump_mint: String,
    pub wqnta_mint: String,
    pub pool_wqnta_sol: String,
    pub pool_pump_wqnta: String,
    pub buyback_route: String,
    pub solana_rpc: String,
    pub native_rpc: String,
    pub log_path: PathBuf,
}

pub fn split_lamports(claimed: u64, burn_bps: u32) -> Result<Split> {
    if burn_bps > 10_000 {
        return Err(err("burn basis points must be between 0 and 10000"));
    }
    let burn = (claimed as u128)
        .checked_mul(burn_bps as u128)
        .ok_or_else(|| err("split overflow"))?
        / 10_000;
    let burn_lamports = burn as u64;
    Ok(Split {
        claimed_lamports: claimed,
        burn_bps,
        burn_lamports,
        owner_lamports: claimed - burn_lamports,
    })
}

pub fn config_from_env() -> Result<FeeConfig> {
    let owner_address = std::env::var("QNTA_OWNER_ADDRESS")
        .map_err(|_| err("QNTA_OWNER_ADDRESS is required and has no default"))?;
    if owner_address.trim().is_empty() {
        return Err(err("QNTA_OWNER_ADDRESS is empty"));
    }
    let burn_bps = match std::env::var("QNTA_BURN_BPS") {
        Ok(raw) => raw
            .parse::<u32>()
            .map_err(|_| err("QNTA_BURN_BPS is not a number"))?,
        Err(_) => DEFAULT_BURN_BPS,
    };
    let distribute_bps = match std::env::var("QNTA_DISTRIBUTE_BPS") {
        Ok(raw) => raw
            .parse::<u32>()
            .map_err(|_| err("QNTA_DISTRIBUTE_BPS is not a number"))?,
        Err(_) => DEFAULT_DISTRIBUTE_BPS,
    };
    if distribute_bps > 10_000 {
        return Err(err("QNTA_DISTRIBUTE_BPS must be between 0 and 10000"));
    }
    let buyback_route = std::env::var("QNTA_BUYBACK_ROUTE").unwrap_or_else(|_| "wqnta-sol".into());
    if buyback_route != "wqnta-sol" && buyback_route != "via-pump-pool" {
        return Err(err(
            "QNTA_BUYBACK_ROUTE must be wqnta-sol or via-pump-pool",
        ));
    }
    let dry_run = std::env::var("QNTA_FEE_DRY_RUN").unwrap_or_else(|_| "1".into()) != "0";
    let claimed_lamports = std::env::var("QNTA_CLAIMED_LAMPORTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    Ok(FeeConfig {
        burn_bps,
        distribute_bps,
        owner_address,
        dry_run,
        claimed_lamports,
        pump_mint: std::env::var("QNTA_PUMP_MINT").unwrap_or_default(),
        wqnta_mint: std::env::var("QNTA_WQNTA_MINT").unwrap_or_default(),
        pool_wqnta_sol: std::env::var("QNTA_POOL_WQNTA_SOL").unwrap_or_default(),
        pool_pump_wqnta: std::env::var("QNTA_POOL_PUMP_WQNTA").unwrap_or_default(),
        buyback_route,
        solana_rpc: std::env::var("SOLANA_RPC_URL").unwrap_or_default(),
        native_rpc: std::env::var("QNTA_NATIVE_RPC").unwrap_or_default(),
        log_path: std::env::var("QNTA_FEE_LOG")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("qnta-fee-log.jsonl")),
    })
}

/// One claim cycle. Dry-run writes the transparency log and does not sign or send.
/// Live mode still refuses to invent a pump.fun signature: it records the plan and,
/// when a native node and amount are configured, the operator burns native QNTA
/// with `qnta-wallet burn` (the only step this process can prove on the L1).
pub fn run_once(config: &FeeConfig) -> Result<Split> {
    let split = split_lamports(config.claimed_lamports, config.burn_bps)?;
    let mode = if config.dry_run { "dry-run" } else { "live" };
    append_log(
        config,
        json!({
            "kind": "claim",
            "mode": mode,
            "source": "pump.fun creator fees",
            "token": format!("Quantara pump.fun token ({TICKER})"),
            "not": format!("{WRAPPED_TICKER} is the bridged native coin, not this pump token"),
            "sol_lamports": split.claimed_lamports,
            "tx": Value::Null,
        }),
    )?;
    append_log(
        config,
        json!({
            "kind": "split",
            "burn_bps": split.burn_bps,
            "burn_lamports": split.burn_lamports,
            "owner_lamports": split.owner_lamports,
            "owner": config.owner_address,
        }),
    )?;
    let via_pump = config.buyback_route == "via-pump-pool";
    append_log(
        config,
        json!({
            "kind": "swap",
            "route": config.buyback_route,
            "in_lamports": split.burn_lamports,
            "out_asset": WRAPPED_TICKER,
            "pump_mint": empty_note(&config.pump_mint),
            "wqnta_mint": empty_note(&config.wqnta_mint),
            "pools": [
                {
                    "pair": format!("{WRAPPED_TICKER}/SOL"),
                    "pool": empty_note(&config.pool_wqnta_sol),
                    "role": "buyback",
                },
                {
                    "pair": format!("Quantara pump.fun token/{WRAPPED_TICKER}"),
                    "pool": empty_note(&config.pool_pump_wqnta),
                    "role": if via_pump { "buyback hop" } else { "secondary market, not a default hop" },
                }
            ],
            "buys_pump_token": via_pump,
            "tx": Value::Null,
            "note": if via_pump {
                "Route is SOL to the pump.fun token, then that token to wQNTA on the second pool. The treasury holds the pump.fun token only between those two swaps. The output that is split is wQNTA."
            } else {
                "Route is SOL to wQNTA on the wQNTA/SOL pool. The pump.fun token/wQNTA pool is not used. Set QNTA_BUYBACK_ROUTE=via-pump-pool to take that hop."
            },
        }),
    )?;
    append_log(
        config,
        json!({
            "kind": "holder_split",
            "distribute_bps": config.distribute_bps,
            "burn_bps_of_acquired_wqnta": 10_000 - config.distribute_bps,
            "of": "wQNTA bought with the burn-budget SOL, not of the owner SOL",
            "payout_asset": WRAPPED_TICKER,
            "holders_of": format!("Quantara pump.fun token ({TICKER})"),
            "tx": Value::Null,
            "note": "No holders are listed in this claim. qnta-fees --snapshot <file> --acquired <raw wQNTA units> writes the pro-rata plan from that file.",
        }),
    )?;
    append_log(
        config,
        json!({
            "kind": "burn_wqnta",
            "asset": WRAPPED_TICKER,
            "fraction_of_swap": format!("{} bps", 10_000 - config.distribute_bps),
            "tx": Value::Null,
            "note": "Burn this share of the swapped wQNTA, plus rounding dust and any distribute share that had no eligible holder. Do not redeem it to a spender.",
        }),
    )?;
    append_log(
        config,
        json!({
            "kind": "burn_native",
            "asset": TICKER,
            "native_rpc": empty_note(&config.native_rpc),
            "tx": Value::Null,
            "note": "The bridge must move the matching native QNTA into a consensus burn output. That output is never added to the UTXO set.",
        }),
    )?;
    append_log(
        config,
        json!({
            "kind": "owner_transfer",
            "asset": "SOL",
            "lamports": split.owner_lamports,
            "to": config.owner_address,
            "tx": Value::Null,
        }),
    )?;
    if !config.dry_run {
        if config.solana_rpc.is_empty() || config.wqnta_mint.is_empty() || std::env::var("QNTA_FEE_KEYPAIR").is_err() {
            return Err(err(
                "live mode needs SOLANA_RPC_URL, QNTA_WQNTA_MINT, and QNTA_FEE_KEYPAIR (path only, never commit the key). The dry-run log was still written.",
            ));
        }
        return Err(err(
            "live Solana submission is not sent by this binary: pump.fun claim and Jupiter swap transactions must be signed by QNTA_FEE_KEYPAIR in an operator environment. The transparency log records the plan. Native QNTA is burned with `qnta-wallet burn` against the bridge wallet.",
        ));
    }
    Ok(split)
}

pub fn append_log(config: &FeeConfig, mut entry: Value) -> Result<()> {
    if let Some(parent) = config.log_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Some(obj) = entry.as_object_mut() {
        obj.insert("ts".into(), json!(ts));
        obj.insert("dry_run".into(), json!(config.dry_run));
        obj.insert(
            "explorer".into(),
            json!("solana tx links are filled when a live signature exists; native burn txids are the Quantara transaction id"),
        );
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&config.log_path)?;
    writeln!(file, "{entry}")?;
    Ok(())
}

fn empty_note(value: &str) -> String {
    if value.is_empty() {
        "(not set)".into()
    } else {
        value.to_string()
    }
}

/// HTML table of the transparency log. Missing signatures stay "not submitted".
/// A Solscan link is emitted only for a real-looking Solana signature.
pub fn transparency_html(jsonl: &str, rpc_url: &str) -> String {
    let mut rows = String::new();
    let mut shown = 0u32;
    let lines: Vec<&str> = jsonl.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(200);
    for line in &lines[start..] {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        shown += 1;
        let kind = value["kind"].as_str().unwrap_or("");
        let tx = match value.get("tx") {
            Some(Value::String(s)) if !s.is_empty() => s.as_str(),
            _ => "",
        };
        let proof = if let Some(link) = crate::payouts::solana_tx_link(tx, rpc_url) {
            format!("<a href=\"{}\">Solscan</a>", crate::payouts::html_escape(&link))
        } else if tx.is_empty() {
            "not submitted".to_string()
        } else {
            format!("<code>{}</code>", crate::payouts::html_escape(tx))
        };
        let mode = if value["dry_run"].as_bool().unwrap_or(true) {
            "dry-run"
        } else {
            "live"
        };
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            crate::payouts::html_escape(&value["ts"].to_string()),
            crate::payouts::html_escape(kind),
            mode,
            proof,
            crate::payouts::html_escape(&summarize(&value)),
        ));
    }
    format!(
        "<p>Lines in this log: {}. Showing the last {shown}. A row without a signature was not sent.</p>
         <table><tr><th>Time</th><th>Kind</th><th>Mode</th><th>Proof</th><th>Detail</th></tr>{rows}</table>",
        lines.len()
    )
}

fn summarize(value: &Value) -> String {
    let mut parts = Vec::new();
    for key in [
        "token",
        "route",
        "owner",
        "to",
        "snapshot_id",
        "amount",
        "lamports",
        "sol_lamports",
        "burn_lamports",
        "owner_lamports",
        "note",
    ] {
        if let Some(item) = value.get(key).filter(|v| !v.is_null()) {
            let text = match item {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if !text.is_empty() {
                parts.push(format!("{key}={text}"));
            }
        }
    }
    parts.join(" ")
}
