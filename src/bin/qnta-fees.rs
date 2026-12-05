use std::path::PathBuf;

use clap::Parser;
use quantara::fees::{self, config_from_env};
use quantara::params::{TICKER, WRAPPED_TICKER};
use quantara::payouts::{self, DEFAULT_BATCH, DEFAULT_DISTRIBUTE_BPS};
use tiny_http::{Header, Response, Server};

#[derive(Parser)]
#[command(
    name = "qnta-fees",
    about = "Claim Quantara pump.fun creator fees, buy wQNTA, and split that wQNTA between holders and burn"
)]
struct Args {
    /// Run one claim cycle and exit. Ignored when --snapshot, --record, or --serve is set.
    #[arg(long, default_value_t = true)]
    once: bool,
    /// Override QNTA_CLAIMED_LAMPORTS for this process.
    #[arg(long)]
    claimed_lamports: Option<u64>,
    /// Holder snapshot JSON. Switches this process from a claim to a payout plan.
    #[arg(long)]
    snapshot: Option<PathBuf>,
    /// Raw wQNTA units bought with the burn-budget SOL. Required with --snapshot.
    #[arg(long)]
    acquired: Option<u64>,
    /// Record a Solana signature that an external tool printed for one payout.
    #[arg(long)]
    record: bool,
    #[arg(long)]
    snapshot_id: Option<String>,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long)]
    signature: Option<String>,
    /// Serve the transparency log on $PORT. Does not claim or pay anyone.
    #[arg(long)]
    serve: bool,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-fees: {e}");
        std::process::exit(1);
    }
}

fn run() -> quantara::error::Result<()> {
    let args = Args::parse();
    if args.serve {
        return serve();
    }
    let mut config = config_from_env()?;
    if let Some(claimed) = args.claimed_lamports {
        config.claimed_lamports = claimed;
    }
    if args.record {
        return record(&config, &args);
    }
    if let Some(path) = &args.snapshot {
        let acquired = args.acquired.ok_or_else(|| {
            quantara::error::err("--acquired is required with --snapshot (raw wQNTA units)")
        })?;
        return payout(&config, path, acquired);
    }
    let _ = args.once;
    let split = fees::run_once(&config)?;
    println!(
        "recorded {mode} claim of {} lamports: {} SOL lamports budgeted to buy {WRAPPED_TICKER} ({bps} bps), {} SOL lamports to {}",
        split.claimed_lamports,
        split.burn_lamports,
        split.owner_lamports,
        config.owner_address,
        mode = if config.dry_run { "dry-run" } else { "live" },
        bps = split.burn_bps,
    );
    println!(
        "of the {WRAPPED_TICKER} that buy produces, {dist} bps is paid to Quantara pump.fun token holders and the rest is burned. route: {route}",
        dist = config.distribute_bps,
        route = config.buyback_route,
    );
    println!(
        "pump.fun token is Quantara ({TICKER}), not {WRAPPED_TICKER}. log: {}",
        config.log_path.display()
    );
    Ok(())
}

fn payout(config: &quantara::fees::FeeConfig, path: &std::path::Path, acquired: u64) -> quantara::error::Result<()> {
    let bytes = std::fs::read(path)?;
    let (mint, slot, holders) = payouts::parse_snapshot(&bytes)?;
    let min_balance = std::env::var("QNTA_PAYOUT_MIN")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let batch = std::env::var("QNTA_PAYOUT_BATCH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_BATCH);
    let plan = payouts::plan_payout(
        &mint,
        slot,
        &holders,
        acquired,
        config.distribute_bps,
        min_balance,
        batch,
        &payouts::exclude_from_env(),
    )?;
    let plan_path = std::env::var("QNTA_PAYOUT_PLAN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("qnta-payout-plan.json"));
    payouts::write_plan(&plan_path, &plan)?;
    let state_path = state_path();
    let done = payouts::load_done(&state_path)?;
    let pending = payouts::pending(&plan, &done);
    fees::append_log(
        config,
        serde_json::json!({
            "kind": "snapshot",
            "snapshot_id": plan.snapshot_id,
            "mint": plan.mint,
            "slot": plan.slot,
            "holders": holders.len(),
            "eligible_supply": plan.eligible_supply,
            "excluded": plan.excluded.len(),
            "below_min": plan.below_min,
            "tx": serde_json::Value::Null,
            "note": "Holders are the rows in the snapshot file. None were added by this process.",
        }),
    )?;
    for transfer in &plan.transfers {
        let key = format!("{}:{}", plan.snapshot_id, transfer.owner);
        let already = done.get(&key);
        fees::append_log(
            config,
            serde_json::json!({
                "kind": "payout",
                "snapshot_id": plan.snapshot_id,
                "owner": transfer.owner,
                "amount": transfer.amount,
                "asset": WRAPPED_TICKER,
                "batch": transfer.batch,
                "tx": already.map(|s| s.as_str()),
                "note": if already.is_some() { "already submitted; resume skips this owner" } else { "planned; not sent by this process" },
            }),
        )?;
    }
    fees::append_log(
        config,
        serde_json::json!({
            "kind": "burn_wqnta",
            "snapshot_id": plan.snapshot_id,
            "amount": plan.burn_amount,
            "rounding_dust": plan.rounding_dust,
            "asset": WRAPPED_TICKER,
            "tx": serde_json::Value::Null,
            "note": "Burn share plus rounding dust and any amount with no eligible holder.",
        }),
    )?;
    println!(
        "snapshot {} eligible_supply {} transfers {} pending {} burn {} dust {} plan {}",
        plan.snapshot_id,
        plan.eligible_supply,
        plan.transfers.len(),
        pending.len(),
        plan.burn_amount,
        plan.rounding_dust,
        plan_path.display()
    );
    if plan.transfers.is_empty() {
        println!("no eligible holder. the distribute share was added to the burn. no payout was invented.");
    }
    Ok(())
}

fn record(config: &quantara::fees::FeeConfig, args: &Args) -> quantara::error::Result<()> {
    let snapshot_id = args
        .snapshot_id
        .clone()
        .ok_or_else(|| quantara::error::err("--snapshot-id is required with --record"))?;
    let owner = args
        .owner
        .clone()
        .ok_or_else(|| quantara::error::err("--owner is required with --record"))?;
    let signature = args
        .signature
        .clone()
        .ok_or_else(|| quantara::error::err("--signature is required with --record"))?;
    let path = state_path();
    payouts::mark_submitted(&path, &snapshot_id, &owner, &signature)?;
    fees::append_log(
        config,
        serde_json::json!({
            "kind": "payout_submitted",
            "snapshot_id": snapshot_id,
            "owner": owner,
            "tx": signature,
            "asset": WRAPPED_TICKER,
        }),
    )?;
    println!("recorded {signature} for {owner}");
    Ok(())
}

fn state_path() -> PathBuf {
    std::env::var("QNTA_PAYOUT_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("qnta-payout-state.json"))
}

fn serve() -> quantara::error::Result<()> {
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(10000u16);
    let log_path = std::env::var("QNTA_FEE_LOG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("qnta-fee-log.jsonl"));
    let rpc = std::env::var("SOLANA_RPC_URL").unwrap_or_default();
    let server = Server::http(format!("0.0.0.0:{port}"))
        .map_err(|e| quantara::error::err(e.to_string()))?;
    eprintln!("[qnta-fees] transparency http://0.0.0.0:{port} log {}", log_path.display());
    for request in server.incoming_requests() {
        let path = request.url().split('?').next().unwrap_or("/");
        let response = if path == "/health" {
            Response::from_string("ok")
        } else if path == "/log" {
            let body = std::fs::read_to_string(&log_path).unwrap_or_default();
            Response::from_string(body).with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"text/plain; charset=utf-8"[..]).unwrap(),
            )
        } else if path == "/" {
            let body = std::fs::read_to_string(&log_path).unwrap_or_default();
            let table = if body.trim().is_empty() {
                "<p>No fee log yet. A claim or a payout plan appends rows. This page does not invent them.</p>".to_string()
            } else {
                fees::transparency_html(&body, &rpc)
            };
            let html = format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>Quantara fee log</title></head>
                 <body style=\"font-family:Georgia,serif;max-width:52rem;margin:2rem auto\">
                 <h1>Quantara fee log</h1>
                 <p>Pump.fun creator fees for the Quantara pump.fun token. Default SOL split is {bps} bps buyback and the rest to the owner. Of the {WRAPPED_TICKER} bought, {dist} bps is the holder payout and the rest is burned. Distribute default is {default_dist}.</p>
                 {table}</body></html>",
                bps = quantara::fees::DEFAULT_BURN_BPS,
                dist = DEFAULT_DISTRIBUTE_BPS,
                default_dist = DEFAULT_DISTRIBUTE_BPS,
            );
            Response::from_string(html).with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap(),
            )
        } else {
            Response::from_string("not found").with_status_code(404)
        };
        let _ = request.respond(response);
    }
    Ok(())
}
