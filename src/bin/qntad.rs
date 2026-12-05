use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use quantara::node::{spawn, NodeConfig};

#[derive(Parser)]
#[command(name = "qntad", about = "Quantara full node")]
struct Args {
    #[arg(long, default_value = "./qnta-data")]
    datadir: PathBuf,
    #[arg(long, default_value = "127.0.0.1:18444")]
    listen: SocketAddr,
    #[arg(long, default_value = "127.0.0.1:18445")]
    rpc: SocketAddr,
    #[arg(long = "peer")]
    peers: Vec<SocketAddr>,
}

fn main() {
    let args = Args::parse();
    let mut rpc = args.rpc;
    if let Some(port) = std::env::var("PORT").ok().and_then(|p| p.parse().ok()) {
        rpc = std::net::SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, port));
    }
    if let Err(e) = spawn(NodeConfig {
        datadir: args.datadir,
        listen: args.listen,
        rpc,
        peers: args.peers,
    }) {
        eprintln!("qntad: {e}");
        std::process::exit(1);
    }
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
