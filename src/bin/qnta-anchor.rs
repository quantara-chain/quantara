//! Periodically write Quantara's tip into a Solana memo.

use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Parser;
use quantara::anchor::{self, AnchorRecord};
use quantara::hashutil::Hash;
use serde_json::json;
use tiny_http::{Header, Response, Server};

#[derive(Parser)]
#[command(name = "qnta-anchor", about = "Anchor Quantara block hashes on Solana")]
struct Args {
    #[arg(long, env = "QNTA_NODE_RPC")]
    node: String,
    /// How many new Quantara blocks between anchors.
    #[arg(long, env = "QNTA_ANCHOR_EVERY_BLOCKS", default_value_t = 20)]
    every_blocks: u64,
    #[arg(long, env = "PORT")]
    port: Option<u16>,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-anchor: {e}");
        std::process::exit(1);
    }
}

fn run() -> quantara::error::Result<()> {
    let args = Args::parse();
    let records = std::sync::Arc::new(std::sync::Mutex::new(Vec::<AnchorRecord>::new()));
    let port = args
        .port
        .or_else(|| std::env::var("PORT").ok().and_then(|p| p.parse().ok()))
        .unwrap_or(18470);
    let http_records = std::sync::Arc::clone(&records);
    thread::spawn(move || serve(http_records, port));
    let mut last_height = 0u64;
    loop {
        if let Ok(status) = status(&args.node) {
            let height = status.0;
            if last_height == 0 || height.saturating_sub(last_height) >= args.every_blocks {
                match anchor_once(&args.node, &status) {
                    Ok(record) => {
                        println!(
                            "anchor height {} dry_run={} sig={:?}",
                            record.height, record.dry_run, record.signature
                        );
                        records.lock().expect("anchors").push(record);
                        last_height = height;
                    }
                    Err(e) => eprintln!("qnta-anchor: {e}"),
                }
            }
        }
        thread::sleep(Duration::from_secs(30));
    }
}

fn status(node: &str) -> quantara::error::Result<(u64, String, String)> {
    let (code, body) = quantara::http::request("GET", &format!("{node}/status"), None)?;
    if code != 200 {
        return Err(quantara::error::err(format!(
            "node status {}",
            String::from_utf8_lossy(&body)
        )));
    }
    let v: serde_json::Value = serde_json::from_slice(&body)?;
    Ok((
        v["height"].as_u64().unwrap_or(0),
        v["tip"].as_str().unwrap_or("").to_string(),
        v["genesis"].as_str().unwrap_or("").to_string(),
    ))
}

fn anchor_once(
    _node: &str,
    status: &(u64, String, String),
) -> quantara::error::Result<AnchorRecord> {
    let block_hash = Hash::from_hex(&status.1)?;
    let genesis = Hash::from_hex(&status.2)?;
    let memo = anchor::memo_text(status.0, &block_hash, &genesis);
    let rpc = std::env::var("SOLANA_RPC_URL").unwrap_or_default();
    let key = anchor::load_anchor_key()?;
    if key.is_none() || rpc.is_empty() {
        return Ok(AnchorRecord {
            height: status.0,
            block_hash: status.1.clone(),
            genesis: status.2.clone(),
            memo,
            signature: None,
            solscan: None,
            dry_run: true,
        });
    }
    let signature = anchor::submit_memo_key(&rpc, key.as_ref().unwrap(), &memo)?;
    let solscan = anchor::solscan_tx(&signature, &rpc);
    Ok(AnchorRecord {
        height: status.0,
        block_hash: status.1.clone(),
        genesis: status.2.clone(),
        memo,
        signature: Some(signature),
        solscan: Some(solscan),
        dry_run: false,
    })
}

fn serve(records: std::sync::Arc<std::sync::Mutex<Vec<AnchorRecord>>>, port: u16) {
    let server = Server::http(format!("0.0.0.0:{port}")).expect("anchor http");
    let _ = SystemTime::now().duration_since(UNIX_EPOCH);
    for request in server.incoming_requests() {
        let list = records.lock().expect("anchors");
        let body = json!({
            "anchors": list.iter().map(|r| json!({
                "height": r.height,
                "hash": r.block_hash,
                "genesis": r.genesis,
                "memo": r.memo,
                "signature": r.signature,
                "solscan": r.solscan,
                "dry_run": r.dry_run,
            })).collect::<Vec<_>>()
        })
        .to_string();
        drop(list);
        let header = Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap();
        let _ = request.respond(Response::from_string(body).with_header(header));
    }
}
