//! QNTA <-> wQNTA relayer. Dry-run unless both key paths exist and BRIDGE_DRY_RUN=0.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use quantara::error::{Result, err};
use quantara::params::COIN;
use quantara::wallet::{create_payment, load_wallet, resolve_paycode, scan_rpc, submit_tx};
use tiny_http::{Header, Method, Response, Server};

use qnta_relayer::{
    status_json, Policy, Solana, Store, DEFAULT_CONFIRMATIONS, DEFAULT_DAILY_CAP, DEFAULT_TX_CAP,
};

mod solana;

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-relayer: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let node = std::env::var("QNTA_NODE_RPC").unwrap_or_else(|_| "http://127.0.0.1:18445".into());
    let state_path = std::env::var("BRIDGE_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("bridge-state.json"));
    let pause_path = std::env::var("BRIDGE_PAUSE_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("bridge.pause"));
    let poll: u64 = std::env::var("BRIDGE_POLL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10000);
    let qnta_key = std::env::var("BRIDGE_QNTA_KEY").unwrap_or_default();
    let live = match solana::LiveSolana::from_env() {
        Ok(client) => client,
        Err(e) => {
            eprintln!("qnta-relayer: mint key not usable ({e}); staying in dry-run");
            None
        }
    };
    let keys_ready = !qnta_key.trim().is_empty() && PathBuf::from(qnta_key.trim()).is_file() && live.is_some();
    let requested_live = std::env::var("BRIDGE_DRY_RUN").unwrap_or_else(|_| "1".into()) == "0";
    let mut policy = Policy {
        confirmations: std::env::var("BRIDGE_CONFIRMATIONS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_CONFIRMATIONS),
        tx_cap: std::env::var("BRIDGE_TX_CAP")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_TX_CAP),
        daily_cap: std::env::var("BRIDGE_DAILY_CAP")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_DAILY_CAP),
        dry_run: !requested_live || !keys_ready,
        paused: false,
    };
    if requested_live && !keys_ready {
        eprintln!("qnta-relayer: BRIDGE_DRY_RUN=0 but BRIDGE_QNTA_KEY or SOLANA_MINT_KEYPAIR is missing; dry-run");
    }
    let state_for_http = state_path.clone();
    let pause_for_http = pause_path.clone();
    let node_for_http = node.clone();
    let qnta_for_http = qnta_key.clone();
    let http_policy = policy.clone();
    thread::spawn(move || {
        serve(
            port,
            state_for_http,
            pause_for_http,
            node_for_http,
            qnta_for_http,
            http_policy,
        )
    });
    eprintln!(
        "[qnta-relayer] dry_run={} confirmations={} tx_cap={} daily_cap={} poll={poll}s",
        policy.dry_run, policy.confirmations, policy.tx_cap, policy.daily_cap
    );
    loop {
        policy.paused = pause_path.exists();
        if let Err(e) = tick(&node, &qnta_key, &state_path, &policy, live.as_ref()) {
            eprintln!("qnta-relayer: {e}");
        }
        thread::sleep(Duration::from_secs(poll));
    }
}

fn tick(
    node: &str,
    qnta_key: &str,
    state_path: &std::path::Path,
    policy: &qnta_relayer::Policy,
    live: Option<&solana::LiveSolana>,
) -> Result<()> {
    let mut store = Store::load(state_path)?;
    if qnta_key.trim().is_empty() || !PathBuf::from(qnta_key.trim()).is_file() {
        store.save(state_path)?;
        return Ok(());
    }
    let vault = load_wallet(PathBuf::from(qnta_key.trim()).as_path())?;
    let scan = scan_rpc(&vault, node)?;
    let report = if policy.dry_run || live.is_none() {
        let mut dry = qnta_relayer::MockSolana::default();
        qnta_relayer::process(&scan, &mut dry, &mut store, policy, |_, _| {
            Err(err("dry-run does not send QNTA"))
        })?
    } else {
        let client = live.unwrap();
        let mut client = LiveHandle(client);
        let node = node.to_string();
        let key_path = qnta_key.to_string();
        qnta_relayer::process(&scan, &mut client, &mut store, policy, |dest, amount| {
            let vault = load_wallet(std::path::Path::new(&key_path))?;
            send_qnta(&vault, &node, dest, amount)
        })?
    };
    store.save(state_path)?;
    if !report.minted.is_empty() || !report.released.is_empty() || report.solana_error.is_some() {
        eprintln!(
            "tick minted={} released={} skipped={} solana={:?}",
            report.minted.len(),
            report.released.len(),
            report.skipped.len(),
            report.solana_error
        );
    }
    Ok(())
}

struct LiveHandle<'a>(&'a solana::LiveSolana);

impl Solana for LiveHandle<'_> {
    fn token_supply(&self) -> Result<u64> {
        self.0.token_supply()
    }
    fn mint_to(&mut self, owner: &str, amount: u64, qnta_txid: &str) -> Result<String> {
        // The key lives in the process. This re-reads it so the signed mint uses the file.
        let mut owned = solana::LiveSolana::from_env()?.ok_or_else(|| err("mint key disappeared"))?;
        owned.mint_to(owner, amount, qnta_txid)
    }
    fn burns(&self) -> Result<Vec<qnta_relayer::Burn>> {
        self.0.burns()
    }
}

fn send_qnta(vault: &quantara::crypto::WalletKeys, node: &str, dest: &str, amount: u64) -> Result<String> {
    let paycode = resolve_paycode(node, dest)?;
    let scan = scan_rpc(vault, node)?;
    let tx = create_payment(vault, &scan, &paycode, amount, "bridge release")?;
    Ok(submit_tx(node, &tx)?.to_hex())
}

fn serve(
    port: u16,
    state_path: PathBuf,
    pause_path: PathBuf,
    node: String,
    qnta_key: String,
    mut policy: qnta_relayer::Policy,
) {
    let server = Server::http(format!("0.0.0.0:{port}")).expect("bridge http");
    eprintln!("[qnta-relayer] http://0.0.0.0:{port}");
    for request in server.incoming_requests() {
        let path = request.url().split('?').next().unwrap_or("/");
        let response = if path == "/health" {
            Response::from_string("ok")
        } else if path == "/status" && *request.method() == Method::Get {
            policy.paused = pause_path.exists();
            let body = status_body(&state_path, &node, &qnta_key, &policy);
            Response::from_string(body).with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
            )
        } else {
            Response::from_string("not found").with_status_code(404)
        };
        let cors = Header::from_bytes(&b"Access-Control-Allow-Origin"[..], &b"*"[..]).unwrap();
        let _ = request.respond(response.with_header(cors));
    }
}

fn status_body(state_path: &std::path::Path, node: &str, qnta_key: &str, policy: &qnta_relayer::Policy) -> String {
    let store = Store::load(state_path).unwrap_or_default();
    let (scan, address) = if !qnta_key.is_empty() && PathBuf::from(qnta_key).is_file() {
        match load_wallet(PathBuf::from(qnta_key).as_path()) {
            Ok(keys) => {
                let address = keys.address();
                let scan = scan_rpc(&keys, node).unwrap_or(quantara::wallet::Scan {
                    tip_height: 0,
                    outputs: Vec::new(),
                });
                (scan, address)
            }
            Err(_) => (
                quantara::wallet::Scan {
                    tip_height: 0,
                    outputs: Vec::new(),
                },
                String::new(),
            ),
        }
    } else {
        (
            quantara::wallet::Scan {
                tip_height: 0,
                outputs: Vec::new(),
            },
            String::new(),
        )
    };
    let supply = solana::LiveSolana::from_env()
        .ok()
        .and_then(|c| c.and_then(|c| c.token_supply().ok()));
    let mut value = status_json(&scan, &store, policy, supply, &address);
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "unit".into(),
            serde_json::json!(format!("base units, {COIN} = 1 QNTA = 1 wQNTA")),
        );
    }
    value.to_string()
}
