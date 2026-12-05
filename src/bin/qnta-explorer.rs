//! Block explorer. It shows public chain data and does not try to name stealth recipients.

use std::env;

use quantara::hashutil::Hash;
use quantara::params::{format_amount, subsidy, CHAIN_NAME, HALVING_INTERVAL, TICKER};
use quantara::wire::{Block, TxOut, Witness};
use tiny_http::{Header, Method, Response, Server};

fn main() {
    let port = env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(18480);
    let node = env::var("QNTA_NODE_RPC").unwrap_or_else(|_| "http://127.0.0.1:18445".into());
    let anchors = env::var("QNTA_ANCHOR_URL").unwrap_or_default();
    let server = Server::http(format!("0.0.0.0:{port}")).expect("explorer bind");
    eprintln!("[qnta-explorer] http://0.0.0.0:{port} node {node}");
    for request in server.incoming_requests() {
        let path = request.url().split('?').next().unwrap_or("/").to_string();
        if path == "/health" {
            let _ = request.respond(Response::from_string("ok"));
            continue;
        }
        if let Some(response) = brand_file(&path) {
            let _ = request.respond(response);
            continue;
        }
        if *request.method() != Method::Get {
            let _ = request.respond(Response::from_string("method").with_status_code(405));
            continue;
        }
        let body = match path.as_str() {
            "/" => home(&node, &anchors),
            "/supply" => supply_page(&node),
            "/anchors" => anchors_page(&anchors),
            "/fees" => fees_page(),
            other if other.starts_with("/block/") => block_page(&node, other.trim_start_matches("/block/")),
            other if other.starts_with("/tx/") => tx_page(&node, other.trim_start_matches("/tx/")),
            _ => Err("not found".into()),
        };
        let (status, html) = match body {
            Ok(html) => (200, html),
            Err(e) => (404, page("Not found", &format!("<p>{e}</p>"))),
        };
        let header = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
        let _ = request.respond(Response::from_string(html).with_status_code(status).with_header(header));
    }
}

fn home(node: &str, anchors: &str) -> Result<String, String> {
    let status = get_json(&format!("{node}/status"))?;
    let height = status["height"].as_u64().unwrap_or(0);
    let blocks = recent_blocks(node, height, 20)?;
    let mut rows = String::new();
    for (h, block) in blocks.iter().rev() {
        rows.push_str(&format!(
            "<tr><td><a href=\"/block/{h}\">{h}</a></td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
            short(&block.hash().to_hex()),
            block.txs.len(),
            format_amount(subsidy(*h))
        ));
    }
    let next = next_halving(height);
    let left = next.saturating_sub(height);
    let anchor_note = if anchors.is_empty() {
        "Anchor URL is not configured.".into()
    } else {
        format!("<a href=\"/anchors\">Solana anchors</a> from {anchors}.")
    };
    Ok(page(
        "Blocks",
        &format!(
            r#"<p>Public testnet explorer for {CHAIN_NAME} ({TICKER}). Stealth outputs are not labeled with a recipient.</p>
            <ul>
              <li>Height <strong>{height}</strong></li>
              <li>Tip <code>{}</code></li>
              <li>Minted {} · burned {} · vault {} · circulating {} · cap {}</li>
              <li>Next halving at height {next} ({left} blocks, about {} minutes at the 60s target)</li>
            </ul>
            <p>{anchor_note}</p>
            <table><tr><th>Height</th><th>Hash</th><th>Txs</th><th>Subsidy</th></tr>{rows}</table>"#,
            status["tip"].as_str().unwrap_or(""),
            format_amount(status["minted"].as_u64().unwrap_or(0)),
            format_amount(status["burned"].as_u64().unwrap_or(0)),
            format_amount(status["vault"].as_u64().unwrap_or(0)),
            format_amount(status["circulating"].as_u64().unwrap_or(0)),
            format_amount(status["cap"].as_u64().unwrap_or(0)),
            left
        ),
    ))
}

fn supply_page(node: &str) -> Result<String, String> {
    let supply = get_json(&format!("{node}/supply"))?;
    let ok = supply["identity_holds"].as_bool().unwrap_or(false);
    Ok(page(
        "Supply",
        &format!(
            "<p>Anyone can recompute this from their own node: <code>GET /supply</code>.</p>
             <ul><li>Minted {}</li><li>Burned {}</li><li>Reward vault {}</li><li>Circulating {}</li><li>Cap {}</li>
             <li>circulating + burned + vault = minted: <strong>{}</strong></li></ul>",
            supply["minted"], supply["burned"], supply["vault"], supply["circulating"], supply["cap"],
            if ok { "yes" } else { "no" }
        ),
    ))
}

fn fees_page() -> Result<String, String> {
    let rpc = env::var("SOLANA_RPC_URL").unwrap_or_default();
    let file = env::var("QNTA_FEE_LOG").unwrap_or_default();
    let url = env::var("QNTA_FEE_LOG_URL").unwrap_or_default();
    let (text, source) = if !file.is_empty() && std::path::Path::new(&file).is_file() {
        (
            std::fs::read_to_string(&file).map_err(|e| e.to_string())?,
            format!("file {}", quantara::payouts::html_escape(&file)),
        )
    } else if !url.is_empty() {
        match quantara::http::request("GET", &url, None) {
            Ok((200, body)) => (
                String::from_utf8_lossy(&body).into_owned(),
                format!("url {}", quantara::payouts::html_escape(&url)),
            ),
            Ok((status, _)) => {
                return Ok(page(
                    "Fees",
                    &format!(
                        "<p>Fee log at {} returned HTTP {status}. No rows were invented.</p>",
                        quantara::payouts::html_escape(&url)
                    ),
                ));
            }
            Err(e) => {
                return Ok(page(
                    "Fees",
                    &format!(
                        "<p>Fee log at {} is not reachable ({}). No rows were invented.</p>",
                        quantara::payouts::html_escape(&url),
                        quantara::payouts::html_escape(&e.to_string())
                    ),
                ));
            }
        }
    } else {
        (
            String::new(),
            "not configured".to_string(),
        )
    };
    let body = if text.trim().is_empty() {
        "<p>No fee log yet. Claims and payout plans append JSONL when they run. This page does not invent claims, holders, or transaction links.</p>".to_string()
    } else {
        quantara::fees::transparency_html(&text, &rpc)
    };
    Ok(page(
        "Fees",
        &format!(
            "<p>Creator fees on the Quantara pump.fun token. wQNTA is the asset bought and then split. Source: {source}.</p>{body}
             <p>Solscan links appear only after a recorded signature. Dry-run rows say not submitted.</p>"
        ),
    ))
}

fn anchors_page(url: &str) -> Result<String, String> {
    if url.is_empty() {
        return Ok(page("Anchors", "<p>Set QNTA_ANCHOR_URL to the anchor service.</p>"));
    }
    let doc = get_json(url)?;
    let mut rows = String::new();
    for item in doc["anchors"].as_array().cloned().unwrap_or_default() {
        let link = item["solscan"].as_str().unwrap_or("");
        let link_html = if link.is_empty() {
            "not submitted".into()
        } else {
            format!("<a href=\"{link}\">Solscan</a>")
        };
        rows.push_str(&format!(
            "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>",
            item["height"],
            item["hash"].as_str().unwrap_or(""),
            if item["dry_run"].as_bool().unwrap_or(true) { "dry-run" } else { "submitted" },
            link_html
        ));
    }
    Ok(page(
        "Anchors",
        &format!(
            "<p>Each row is a Quantara tip the anchor service wrote, or prepared, as a Solana memo. Compare the hash with <a href=\"/\">the explorer</a>.</p>
             <table><tr><th>Height</th><th>Hash</th><th>Mode</th><th>Proof</th></tr>{rows}</table>"
        ),
    ))
}

fn block_page(node: &str, height: &str) -> Result<String, String> {
    let height: u64 = height.parse().map_err(|_| "bad height".to_string())?;
    let block = fetch_block(node, height)?;
    let mut txs = String::new();
    for tx in &block.txs {
        txs.push_str(&format!("<li><a href=\"/tx/{}\"><code>{}</code></a></li>", tx.txid(), tx.txid()));
    }
    Ok(page(
        &format!("Block {height}"),
        &format!(
            "<p>Hash <code>{}</code></p><p>Previous <code>{}</code></p><p>Time {} · bits {:08x}</p><ul>{txs}</ul>",
            block.hash(),
            block.header.prev,
            block.header.time,
            block.header.bits
        ),
    ))
}

fn tx_page(node: &str, txid: &str) -> Result<String, String> {
    let want = Hash::from_hex(txid).map_err(|e| e.to_string())?;
    let status = get_json(&format!("{node}/status"))?;
    let height = status["height"].as_u64().unwrap_or(0);
    let mut found = None;
    let mut at = 0u64;
    while at <= height {
        for (h, block) in recent_from(node, at, 30)? {
            for tx in &block.txs {
                if tx.txid() == want {
                    found = Some((h, tx.clone()));
                }
            }
        }
        at += 30;
    }
    let Some((h, tx)) = found else {
        return Err("transaction is not in the blocks this explorer could read".into());
    };
    let mut inputs = String::new();
    for input in &tx.inputs {
        let revealed = match &input.witness {
            Witness::Spend { auth_pk, .. } => {
                let id = quantara::hashutil::sha3_256_tagged("QNTA/spend-key-id/v1", &[auth_pk]);
                format!("revealed spend-key id <code>{}</code>", &hex::encode(id)[..16])
            }
            Witness::Coinbase(_) => "coinbase".into(),
        };
        inputs.push_str(&format!(
            "<li><code>{}:{}</code> {revealed}</li>",
            input.prev.txid, input.prev.vout
        ));
    }
    let mut outputs = String::new();
    for (i, output) in tx.outputs.iter().enumerate() {
        let kind = match output {
            TxOut::Burn { value } => format!("burn {} {TICKER} (unspendable)", format_amount(*value)),
            TxOut::Vault { value } => format!("reward vault deposit {} {TICKER} (not a new mint)", format_amount(*value)),
            TxOut::Pay { value, .. } => format!("stealth output {} {TICKER}", format_amount(*value)),
        };
        outputs.push_str(&format!("<li>vout {i}: {kind}</li>"));
    }
    Ok(page(
        "Transaction",
        &format!(
            "<p>In block <a href=\"/block/{h}\">{h}</a>. The recipient of a stealth output is not labeled.</p>
             <p><code>{}</code></p><h2>Inputs</h2><ul>{inputs}</ul><h2>Outputs</h2><ul>{outputs}</ul>",
            tx.txid()
        ),
    ))
}

fn next_halving(height: u64) -> u64 {
    if height == 0 {
        return HALVING_INTERVAL + 1;
    }
    ((height - 1) / HALVING_INTERVAL + 1) * HALVING_INTERVAL + 1
}

fn recent_blocks(node: &str, tip: u64, count: u64) -> Result<Vec<(u64, Block)>, String> {
    let from = tip.saturating_sub(count.saturating_sub(1));
    recent_from(node, from, count as usize)
}

fn recent_from(node: &str, from: u64, limit: usize) -> Result<Vec<(u64, Block)>, String> {
    let doc = get_json(&format!("{node}/blocks?from={from}&limit={limit}"))?;
    let mut out = Vec::new();
    for item in doc["blocks"].as_array().cloned().unwrap_or_default() {
        let height = item["height"].as_u64().unwrap_or(0);
        let raw = hex::decode(item["hex"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
        let block = Block::decode(&raw).map_err(|e| e.to_string())?;
        out.push((height, block));
    }
    Ok(out)
}

fn fetch_block(node: &str, height: u64) -> Result<Block, String> {
    recent_from(node, height, 1)?
        .into_iter()
        .find(|(h, _)| *h == height)
        .map(|(_, block)| block)
        .ok_or_else(|| "block not found".into())
}

fn get_json(url: &str) -> Result<serde_json::Value, String> {
    let (code, body) = quantara::http::request("GET", url, None).map_err(|e| e.to_string())?;
    if code != 200 {
        return Err(format!("upstream {code}: {}", String::from_utf8_lossy(&body)));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

fn brand_file(path: &str) -> Option<Response<std::io::Cursor<Vec<u8>>>> {
    let name = path.strip_prefix("/brand/")?;
    if name.contains("..") || name.contains('/') {
        return None;
    }
    let allowed = [
        "quantara-logo-navy.png",
    ];
    if !allowed.contains(&name) {
        return None;
    }
    let candidates = [
        std::path::PathBuf::from(env::var("QNTA_BRAND_DIR").unwrap_or_default()).join(name),
        std::path::PathBuf::from("/opt/quantara/assets/brand").join(name),
        std::path::PathBuf::from("assets/brand").join(name),
    ];
    let bytes = candidates.iter().find_map(|p| std::fs::read(p).ok())?;
    let header = Header::from_bytes(&b"Content-Type"[..], &b"image/png"[..]).ok()?;
    Some(Response::from_data(bytes).with_header(header))
}

fn short(hex_hash: &str) -> String {
    format!("{}…{}", &hex_hash[..8], &hex_hash[hex_hash.len() - 8..])
}

fn page(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
        <title>{title} · Quantara</title>
        <link rel="icon" href="/brand/quantara-logo-navy.png" type="image/png">
        <meta property="og:title" content="{title} · Quantara">
        <meta property="og:description" content="Quantara ($QNTA) testnet explorer.">
        <meta property="og:image" content="/brand/quantara-logo-navy.png">
        <meta name="twitter:card" content="summary">
        <meta name="twitter:image" content="/brand/quantara-logo-navy.png">
        <style>
          body {{ font: 16px/1.45 Georgia, serif; margin: 2rem auto; max-width: 52rem; color: #1c1915; background: #f6f1e7; }}
          a {{ color: #0b3d34; }} code {{ font-family: ui-monospace, monospace; font-size: 0.85em; }}
          table {{ border-collapse: collapse; width: 100%; }} td, th {{ border-bottom: 1px solid #d9d0c1; text-align: left; padding: 0.4rem; }}
          nav a {{ margin-right: 1rem; }}
          nav img {{ width: 28px; height: 28px; vertical-align: middle; margin-right: 0.6rem; }}
        </style></head><body>
        <nav><img src="/brand/quantara-logo-navy.png" alt="Quantara"><a href="/">Blocks</a><a href="/supply">Supply</a><a href="/anchors">Anchors</a><a href="/fees">Fees</a></nav>
        <h1>{title}</h1>{body}
        <p>Quantara testnet. Native coin {TICKER}. wQNTA is the bridged token. The pump.fun token is a separate Solana memecoin with the same brand.</p>
        </body></html>"#
    )
}
