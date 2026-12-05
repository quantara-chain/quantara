//! Full node: persistent chain, mempool, peer sync, and a local HTTP RPC.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::chain::{now_unix, Chain, ConnectResult};
use crate::error::{Result, err};
use crate::hashutil::Hash;
use crate::mempool::Mempool;
use crate::miner::build_template;
use crate::params::{PROTOCOL_VERSION, TICKER};
use crate::wire::{Block, Transaction};

pub struct NodeConfig {
    pub datadir: std::path::PathBuf,
    pub listen: SocketAddr,
    pub rpc: SocketAddr,
    pub peers: Vec<SocketAddr>,
}

pub struct NodeHandle {
    pub p2p: SocketAddr,
    pub rpc: SocketAddr,
}

struct Shared {
    chain: Mutex<Chain>,
    mempool: Mutex<Mempool>,
    peers: Mutex<Vec<Sender<Vec<u8>>>>,
    peer_count: AtomicUsize,
}

const TAG_VERSION: u8 = 1;
const TAG_VERACK: u8 = 2;
const TAG_GETBLOCKS: u8 = 3;
const TAG_BLOCK: u8 = 4;
const TAG_TX: u8 = 5;

pub fn spawn(config: NodeConfig) -> Result<NodeHandle> {
    let chain = Chain::open(&config.datadir)?;
    let listener = TcpListener::bind(config.listen)?;
    listener.set_nonblocking(false)?;
    let p2p = listener.local_addr()?;
    let shared = Arc::new(Shared {
        chain: Mutex::new(chain),
        mempool: Mutex::new(Mempool::new()),
        peers: Mutex::new(Vec::new()),
        peer_count: AtomicUsize::new(0),
    });

    let rpc_shared = Arc::clone(&shared);
    let rpc_addr = config.rpc;
    let (rpc_bound_tx, rpc_bound_rx) = mpsc::channel();
    thread::spawn(move || {
        if let Err(e) = serve_rpc(rpc_shared, rpc_addr, rpc_bound_tx) {
            eprintln!("[qntad] rpc stopped: {e}");
        }
    });
    let rpc = rpc_bound_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| err("RPC server did not bind"))??;

    let accept_shared = Arc::clone(&shared);
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(stream) = incoming else { continue };
            let shared = Arc::clone(&accept_shared);
            thread::spawn(move || {
                if let Err(e) = handle_connection(shared, stream, false) {
                    eprintln!("[qntad] peer ended: {e}");
                }
            });
        }
    });

    for peer in config.peers {
        let shared = Arc::clone(&shared);
        thread::spawn(move || dial_forever(shared, peer));
    }

    eprintln!("[qntad] p2p {p2p}  rpc http://{rpc}");
    Ok(NodeHandle { p2p, rpc })
}

fn dial_forever(shared: Arc<Shared>, peer: SocketAddr) {
    loop {
        match TcpStream::connect_timeout(&peer, Duration::from_secs(3)) {
            Ok(stream) => {
                if let Err(e) = handle_connection(Arc::clone(&shared), stream, true) {
                    eprintln!("[qntad] dial {peer}: {e}");
                }
            }
            Err(_) => {}
        }
        thread::sleep(Duration::from_secs(2));
    }
}

fn handle_connection(shared: Arc<Shared>, mut stream: TcpStream, outbound: bool) -> Result<()> {
    let _ = outbound;
    stream.set_nodelay(true)?;
    let (genesis, height, tip, port) = {
        let chain = shared.chain.lock().expect("chain");
        (
            chain.genesis_hash(),
            chain.height(),
            chain.tip_hash(),
            stream.local_addr().map(|a| a.port()).unwrap_or(0),
        )
    };
    write_frame(&mut stream, TAG_VERSION, &encode_version(genesis, height, tip, port)?)?;
    let (tag, payload) = read_frame(&mut stream)?;
    if tag != TAG_VERSION {
        return Err(err("peer did not send a version"));
    }
    let remote = decode_version(&payload)?;
    if remote.genesis != genesis {
        return Err(err("peer is on a different genesis"));
    }
    if remote.protocol != PROTOCOL_VERSION {
        return Err(err("peer protocol version mismatch"));
    }
    write_frame(&mut stream, TAG_VERACK, &[])?;
    let (tag, _) = read_frame(&mut stream)?;
    if tag != TAG_VERACK {
        return Err(err("peer did not acknowledge"));
    }

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    {
        shared.peers.lock().expect("peers").push(tx);
        shared.peer_count.fetch_add(1, Ordering::SeqCst);
    }
    let mut writer = stream.try_clone()?;
    thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            if writer.write_all(&frame).is_err() {
                break;
            }
        }
    });

    let locator = {
        let chain = shared.chain.lock().expect("chain");
        encode_locator(&locator_hashes(&chain))
    };
    write_frame(&mut stream, TAG_GETBLOCKS, &locator)?;

    loop {
        let (tag, payload) = read_frame(&mut stream)?;
        match tag {
            TAG_GETBLOCKS => {
                let want = decode_locator(&payload)?;
                let blocks = {
                    let chain = shared.chain.lock().expect("chain");
                    blocks_after(&chain, &want, 16)
                };
                for block in blocks {
                    write_frame(&mut stream, TAG_BLOCK, &block.encode())?;
                }
            }
            TAG_BLOCK => {
                let block = Block::decode(&payload)?;
                accept_block(&shared, block)?;
            }
            TAG_TX => {
                let tx = Transaction::decode(&payload)?;
                accept_tx(&shared, tx)?;
            }
            TAG_VERSION | TAG_VERACK => {}
            _ => {}
        }
    }
}

fn accept_block(shared: &Shared, block: Block) -> Result<()> {
    let encoded = block.encode();
    let result = {
        let mut chain = shared.chain.lock().expect("chain");
        let mut mempool = shared.mempool.lock().expect("mempool");
        let result = chain.connect(block, now_unix())?;
        if matches!(result, ConnectResult::Extended { .. } | ConnectResult::Reorg { .. }) {
            mempool.refresh(&chain);
        }
        result
    };
    if matches!(result, ConnectResult::Extended { .. } | ConnectResult::Reorg { .. }) {
        broadcast(shared, TAG_BLOCK, &encoded);
    }
    Ok(())
}

fn accept_tx(shared: &Shared, tx: Transaction) -> Result<Hash> {
    let txid = {
        let chain = shared.chain.lock().expect("chain");
        let mut mempool = shared.mempool.lock().expect("mempool");
        mempool.insert(&chain, tx.clone())?
    };
    broadcast(shared, TAG_TX, &tx.encode());
    Ok(txid)
}

fn broadcast(shared: &Shared, tag: u8, payload: &[u8]) {
    let frame = frame(tag, payload);
    let peers = shared.peers.lock().expect("peers");
    for peer in peers.iter() {
        let _ = peer.send(frame.clone());
    }
}

fn serve_rpc(shared: Arc<Shared>, addr: SocketAddr, bound: Sender<Result<SocketAddr>>) -> Result<()> {
    let server = match tiny_http::Server::http(addr) {
        Ok(server) => server,
        Err(e) => {
            let _ = bound.send(Err(err(format!("rpc bind: {e}"))));
            return Err(err(format!("rpc bind: {e}")));
        }
    };
    let rpc_addr = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| err("RPC listener is not a TCP address"))?;
    let _ = bound.send(Ok(rpc_addr));
    for mut request in server.incoming_requests() {
        let mut body = Vec::new();
        let _ = request.as_reader().read_to_end(&mut body);
        let url = request.url().to_string();
        let method = request.method().as_str().to_string();
        if method == "OPTIONS" {
            let response = cors(tiny_http::Response::from_string(String::new()).with_status_code(204));
            let _ = request.respond(response);
            continue;
        }
        let (status, response_body) = match dispatch(&shared, &method, &url, &body) {
            Ok(body) => (200, body),
            Err(e) => (
                400,
                serde_json::json!({"error": e.message}).to_string(),
            ),
        };
        let response = cors(tiny_http::Response::from_string(response_body).with_status_code(status));
        let _ = request.respond(response);
    }
    Ok(())
}

fn dispatch(shared: &Shared, method: &str, url: &str, body: &[u8]) -> Result<String> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    match (method, path) {
        ("GET", "/status") => {
            let chain = shared.chain.lock().expect("chain");
            let mempool = shared.mempool.lock().expect("mempool");
            let supply = chain.supply();
            Ok(serde_json::json!({
                "chain": crate::params::CHAIN_NAME,
                "ticker": TICKER,
                "height": chain.height(),
                "tip": chain.tip_hash().to_hex(),
                "genesis": chain.genesis_hash().to_hex(),
                "bits": format!("{:08x}", chain.tip_block().header.bits),
                "mempool": mempool.len(),
                "peers": shared.peer_count.load(Ordering::SeqCst),
                "subsidy": chain.next_subsidy(),
                "minted": supply.minted,
                "burned": supply.burned,
                "vault": supply.vault,
                "circulating": supply.circulating,
                "cap": supply.cap,
            })
            .to_string())
        }
        ("GET", "/supply") => {
            let chain = shared.chain.lock().expect("chain");
            let supply = chain.supply();
            let ok = supply.circulating + supply.burned + supply.vault == supply.minted
                && supply.minted <= supply.cap;
            Ok(serde_json::json!({
                "ticker": TICKER,
                "height": supply.height,
                "minted": supply.minted,
                "burned": supply.burned,
                "vault": supply.vault,
                "vault_drip": chain.vault_drip(),
                "circulating": supply.circulating,
                "cap": supply.cap,
                "identity_holds": ok,
            })
            .to_string())
        }
        ("GET", "/template") => {
            let chain = shared.chain.lock().expect("chain");
            let mempool = shared.mempool.lock().expect("mempool");
            let template = build_template(&chain, &mempool, now_unix())?;
            let txs_hex: Vec<String> = template
                .txs
                .iter()
                .map(|tx| hex::encode(tx.encode()))
                .collect();
            Ok(serde_json::json!({
                "height": template.height,
                "prev": template.prev.to_hex(),
                "bits": format!("{:08x}", template.bits),
                "time": template.time,
                "subsidy": template.subsidy,
                "fees": template.fees,
                "coinbase_value": template.coinbase_value,
                "vault_drip": chain.vault_drip(),
                "txs_hex": txs_hex,
            })
            .to_string())
        }
        ("GET", "/blocks") => {
            let from = query_u64(query, "from").unwrap_or(0);
            let limit = query_u64(query, "limit").unwrap_or(20).min(50) as usize;
            let chain = shared.chain.lock().expect("chain");
            let blocks: Vec<_> = chain
                .blocks_from(from, limit)
                .into_iter()
                .map(|(height, block)| {
                    serde_json::json!({
                        "height": height,
                        "hash": block.hash().to_hex(),
                        "hex": hex::encode(block.encode()),
                    })
                })
                .collect();
            Ok(serde_json::json!({"blocks": blocks}).to_string())
        }
        ("POST", "/tx") => {
            let tx = Transaction::decode(&hex::decode(trim_hex(body))?)?;
            let txid = accept_tx(shared, tx)?;
            Ok(serde_json::json!({"txid": txid.to_hex()}).to_string())
        }
        ("POST", "/paycode") => {
            let text = String::from_utf8_lossy(body).trim().to_string();
            let keys = crate::crypto::decode_address(&text)?;
            let id = crate::crypto::address_id(&keys.view_ek, &keys.spend_pk);
            let dir = {
                let chain = shared.chain.lock().expect("chain");
                chain.datadir().join("paycodes")
            };
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(hex::encode(id)), text.as_bytes())?;
            Ok(serde_json::json!({
                "address": crate::crypto::encode_address_id(&keys.view_ek, &keys.spend_pk),
            })
            .to_string())
        }
        ("GET", "/paycode") => {
            let id_text = query_raw(query, "id").ok_or_else(|| err("missing id"))?;
            let id = crate::crypto::decode_address_id(&id_text)?;
            let path = {
                let chain = shared.chain.lock().expect("chain");
                chain.datadir().join("paycodes").join(hex::encode(id))
            };
            let paycode = std::fs::read_to_string(&path)
                .map_err(|_| err("this address is not registered on this node"))?;
            Ok(serde_json::json!({"paycode": paycode.trim()}).to_string())
        }
        ("POST", "/block") => {
            let block = Block::decode(&hex::decode(trim_hex(body))?)?;
            let hash = block.hash();
            accept_block(shared, block)?;
            let height = shared.chain.lock().expect("chain").height();
            Ok(serde_json::json!({"hash": hash.to_hex(), "height": height}).to_string())
        }
        _ => Err(err(format!("unknown route {method} {path}"))),
    }
}

fn cors<R: std::io::Read>(response: tiny_http::Response<R>) -> tiny_http::Response<R> {
    let header = tiny_http::Header::from_bytes(
        &b"Access-Control-Allow-Origin"[..],
        &b"*"[..],
    )
    .expect("cors header");
    response.with_header(header)
}

fn query_raw(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(v.to_string());
        }
    }
    None
}

fn query_u64(query: &str, key: &str) -> Option<u64> {
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return v.parse().ok();
        }
    }
    None
}

fn trim_hex(body: &[u8]) -> &[u8] {
    let text = body.strip_prefix(b"\"").unwrap_or(body);
    text.strip_suffix(b"\"").unwrap_or(text)
}

struct Version {
    protocol: u32,
    genesis: Hash,
    height: u64,
    tip: Hash,
    port: u16,
}

fn encode_version(genesis: Hash, height: u64, tip: Hash, port: u16) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    v.extend_from_slice(genesis.as_bytes());
    v.extend_from_slice(&height.to_le_bytes());
    v.extend_from_slice(tip.as_bytes());
    v.extend_from_slice(&port.to_le_bytes());
    Ok(v)
}

fn decode_version(bytes: &[u8]) -> Result<Version> {
    if bytes.len() != 4 + 32 + 8 + 32 + 2 {
        return Err(err("bad version payload"));
    }
    Ok(Version {
        protocol: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        genesis: Hash(bytes[4..36].try_into().unwrap()),
        height: u64::from_le_bytes(bytes[36..44].try_into().unwrap()),
        tip: Hash(bytes[44..76].try_into().unwrap()),
        port: u16::from_le_bytes(bytes[76..78].try_into().unwrap()),
    })
}

fn locator_hashes(chain: &Chain) -> Vec<Hash> {
    let mut height = chain.height();
    let mut step = 1u64;
    let mut out = Vec::new();
    loop {
        if let Some(block) = chain.block_at(height) {
            out.push(block.hash());
        }
        if height == 0 || out.len() == 32 {
            break;
        }
        if out.len() > 8 {
            step = step.saturating_mul(2);
        }
        height = height.saturating_sub(step);
    }
    out
}

fn encode_locator(hashes: &[Hash]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&(hashes.len() as u16).to_le_bytes());
    for hash in hashes {
        v.extend_from_slice(hash.as_bytes());
    }
    v
}

fn decode_locator(bytes: &[u8]) -> Result<Vec<Hash>> {
    if bytes.len() < 2 {
        return Err(err("bad locator"));
    }
    let n = u16::from_le_bytes(bytes[0..2].try_into().unwrap()) as usize;
    if bytes.len() != 2 + n * 32 || n > 64 {
        return Err(err("bad locator"));
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let start = 2 + i * 32;
        out.push(Hash(bytes[start..start + 32].try_into().unwrap()));
    }
    Ok(out)
}

fn blocks_after(chain: &Chain, locator: &[Hash], limit: usize) -> Vec<Block> {
    let mut start = 0u64;
    for hash in locator {
        if let Some(height) = chain.height_of(*hash) {
            if chain.block_at(height).map(|b| b.hash()) == Some(*hash) {
                start = height;
                break;
            }
        }
    }
    chain
        .blocks_from(start + 1, limit)
        .into_iter()
        .map(|(_, block)| block.clone())
        .collect()
}

fn frame(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.extend_from_slice(&((1 + payload.len()) as u32).to_le_bytes());
    v.push(tag);
    v.extend_from_slice(payload);
    v
}

fn write_frame(stream: &mut TcpStream, tag: u8, payload: &[u8]) -> Result<()> {
    stream.write_all(&frame(tag, payload))?;
    Ok(())
}

fn read_frame(stream: &mut TcpStream) -> Result<(u8, Vec<u8>)> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > 5_000_000 {
        return Err(err("peer frame is an invalid size"));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok((buf[0], buf[1..].to_vec()))
}
