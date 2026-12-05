//! Testnet faucet. It mines on easy difficulty and drips 1 QNTA per request.

use std::collections::HashMap;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use quantara::crypto::WalletKeys;
use quantara::miner::mine_via_rpc;
use quantara::params::{format_amount, parse_amount, COINBASE_MATURITY};
use quantara::wallet::{
    create_payment, load_wallet, publish_paycode, resolve_paycode, save_wallet, scan_rpc, submit_tx,
};
use tiny_http::{Header, Method, Response, Server};

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-faucet: {e}");
        std::process::exit(1);
    }
}

fn run() -> quantara::error::Result<()> {
    let rpc = std::env::var("QNTA_NODE_RPC").unwrap_or_else(|_| "http://127.0.0.1:18445".into());
    let datadir = std::env::var("QNTA_FAUCET_DIR").unwrap_or_else(|_| "./faucet-data".into());
    std::fs::create_dir_all(&datadir)?;
    let wallet_path = std::path::PathBuf::from(&datadir).join("faucet.wallet");
    if !wallet_path.exists() {
        save_wallet(&wallet_path, "faucet", &WalletKeys::generate())?;
    }
    let keys = load_wallet(&wallet_path)?;
    let _ = publish_paycode(&rpc, &keys.paycode());
    println!("faucet address {}", keys.address());
    println!("faucet paycode {}", keys.paycode());
    let rpc_mine = rpc.clone();
    let wallet_mine = wallet_path.clone();
    thread::spawn(move || loop {
        if let Err(e) = mine_via_rpc(&rpc_mine, &load_wallet(&wallet_mine).expect("wallet"), 1) {
            eprintln!("qnta-faucet miner: {e}");
        }
        thread::sleep(Duration::from_secs(20));
    });
    let port = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(18490);
    let server = Server::http(format!("0.0.0.0:{port}")).map_err(|e| quantara::error::err(e.to_string()))?;
    let seen = Mutex::new(HashMap::<String, Instant>::new());
    eprintln!("[qnta-faucet] http://0.0.0.0:{port}");
    for mut request in server.incoming_requests() {
        let mut body = Vec::new();
        let _ = request.as_reader().read_to_end(&mut body);
        let path = request.url().split('?').next().unwrap_or("/");
        let response = if path == "/brand/quantara-logo-navy.png" {
            match std::fs::read("assets/brand/quantara-logo-navy.png")
                .or_else(|_| std::fs::read("/opt/quantara/assets/brand/quantara-logo-navy.png"))
            {
                Ok(bytes) => {
                    let header = Header::from_bytes(&b"Content-Type"[..], &b"image/png"[..]).unwrap();
                    Response::from_data(bytes).with_header(header)
                }
                Err(_) => Response::from_string("logo missing").with_status_code(404),
            }
        } else if *request.method() == Method::Post && path == "/drip" {
            match drip(&rpc, &wallet_path, &body, &seen) {
                Ok(text) => Response::from_string(text).with_status_code(200),
                Err(e) => Response::from_string(format!("{{\"error\":\"{e}\"}}")).with_status_code(400),
            }
        } else if path == "/health" {
            Response::from_string(format!(
                "{{\"ok\":true,\"address\":\"{}\",\"drip\":\"1 QNTA\"}}",
                keys.address()
            ))
        } else if path == "/" {
            Response::from_string(format!(
                r#"<!doctype html><html><head><meta charset="utf-8"><title>Quantara faucet</title>
                <link rel="icon" href="/brand/quantara-logo-navy.png"></head>
                <body style="font-family:Georgia,serif;background:#f6f1e7;color:#1c1915;max-width:40rem;margin:2rem auto">
                <h1><img src="/brand/quantara-logo-navy.png" alt="Quantara" width="64" height="64"> Quantara faucet</h1>
                <p>Testnet drip of 1 QNTA. POST JSON to <code>/drip</code> with <code>paycode</code> or a registered <code>address</code>.</p>
                <p>Faucet address <code>{}</code></p></body></html>"#,
                keys.address()
            ))
            .with_header(Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap())
        } else {
            Response::from_string("not found").with_status_code(404)
        };
        let header = Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap();
        let _ = request.respond(response.with_header(header));
    }
    Ok(())
}

fn drip(
    rpc: &str,
    wallet_path: &std::path::Path,
    body: &[u8],
    seen: &Mutex<HashMap<String, Instant>>,
) -> quantara::error::Result<String> {
    let v: serde_json::Value = serde_json::from_slice(body)?;
    let to = v["paycode"]
        .as_str()
        .or_else(|| v["address"].as_str())
        .ok_or_else(|| quantara::error::err("send paycode or address"))?;
    {
        let mut guard = seen.lock().expect("rate");
        if let Some(previous) = guard.get(to) {
            if previous.elapsed() < Duration::from_secs(600) {
                return Err(quantara::error::err("this address already received a drip recently"));
            }
        }
        guard.insert(to.to_string(), Instant::now());
    }
    let paycode = resolve_paycode(rpc, to)?;
    let keys = load_wallet(wallet_path)?;
    let mut scan = scan_rpc(&keys, rpc)?;
    if scan.unspent_mature().is_empty() {
        mine_via_rpc(rpc, &keys, (COINBASE_MATURITY + 2) as u32)?;
        scan = scan_rpc(&keys, rpc)?;
    }
    let amount = parse_amount("1")?;
    let tx = create_payment(&keys, &scan, &paycode, amount, "faucet")?;
    let txid = submit_tx(rpc, &tx)?;
    mine_via_rpc(rpc, &keys, 1)?;
    Ok(format!(
        "{{\"txid\":\"{txid}\",\"amount\":\"{}\"}}",
        format_amount(amount)
    ))
}
