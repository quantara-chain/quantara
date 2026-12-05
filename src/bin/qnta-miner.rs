use std::path::PathBuf;

use clap::Parser;
use quantara::miner::mine_via_rpc;
use quantara::wallet::load_wallet;

#[derive(Parser)]
#[command(name = "qnta-miner", about = "Quantara CPU miner")]
struct Args {
    #[arg(long)]
    rpc: String,
    #[arg(long)]
    wallet: PathBuf,
    /// Stop after this many blocks. Omit to mine until the process is killed.
    #[arg(long)]
    blocks: Option<u32>,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-miner: {e}");
        std::process::exit(1);
    }
}

fn run() -> quantara::error::Result<()> {
    let args = Args::parse();
    let wallet = load_wallet(&args.wallet)?;
    let mut mined = 0u32;
    loop {
        let hashes = mine_via_rpc(&args.rpc, &wallet, 1)?;
        mined += 1;
        println!("mined {}", hashes[0]);
        if args.blocks.is_some_and(|n| mined >= n) {
            break;
        }
    }
    Ok(())
}
