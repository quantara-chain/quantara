use std::path::PathBuf;

use clap::{Parser, Subcommand};
use quantara::crypto::WalletKeys;
use quantara::params::{format_amount, parse_amount, TICKER};
use quantara::wallet::{
    create_burn, create_payment, load_wallet, publish_paycode, resolve_paycode, save_wallet,
    scan_rpc, submit_tx,
};

#[derive(Parser)]
#[command(name = "qnta-wallet", about = "Quantara wallet")]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a new wallet file. The file contains the seed; keep it private.
    Create {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value = "default")]
        label: String,
    },
    /// Print the short address id and the full payment code.
    Address {
        #[arg(long)]
        wallet: PathBuf,
    },
    /// Print only the full payment code, for scripts.
    Paycode {
        #[arg(long)]
        wallet: PathBuf,
    },
    /// Scan the chain and print mature and immature balances.
    Balance {
        #[arg(long)]
        wallet: PathBuf,
        #[arg(long)]
        rpc: String,
    },
    /// Scan and print every output this wallet can open, including memos.
    Scan {
        #[arg(long)]
        wallet: PathBuf,
        #[arg(long)]
        rpc: String,
    },
    /// Send a stealth payment.
    Send {
        #[arg(long)]
        wallet: PathBuf,
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        to: String,
        #[arg(long)]
        amount: String,
        #[arg(long, default_value = "")]
        memo: String,
    },
    /// Destroy QNTA. The coins leave the UTXO set permanently.
    Burn {
        #[arg(long)]
        wallet: PathBuf,
        #[arg(long)]
        rpc: String,
        #[arg(long)]
        amount: String,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-wallet: {e}");
        std::process::exit(1);
    }
}

fn run() -> quantara::error::Result<()> {
    match Args::parse().cmd {
        Cmd::Create { out, label } => {
            let keys = WalletKeys::generate();
            save_wallet(&out, &label, &keys)?;
            println!("wrote {}", out.display());
            println!("address {}", keys.address());
            println!("paycode {}", keys.paycode());
            println!("this file holds the seed and is not encrypted");
        }
        Cmd::Address { wallet } => {
            let keys = load_wallet(&wallet)?;
            println!("address {}", keys.address());
            println!("paycode {}", keys.paycode());
        }
        Cmd::Paycode { wallet } => {
            println!("{}", load_wallet(&wallet)?.paycode());
        }
        Cmd::Balance { wallet, rpc } => {
            let scan = scan_rpc(&load_wallet(&wallet)?, &rpc)?;
            let (mature, immature) = scan.balance();
            println!("mature   {} {TICKER}", format_amount(mature));
            println!("immature {} {TICKER}", format_amount(immature));
        }
        Cmd::Scan { wallet, rpc } => {
            let scan = scan_rpc(&load_wallet(&wallet)?, &rpc)?;
            if scan.outputs.is_empty() {
                println!("no outputs for this wallet");
            }
            for output in &scan.outputs {
                let state = if output.spent {
                    "spent"
                } else if scan.is_mature(output) {
                    "mature"
                } else {
                    "immature"
                };
                println!(
                    "height {}  {} {TICKER}  {state}  {}  memo: {}",
                    output.height,
                    format_amount(output.value),
                    output.outpoint.txid,
                    output.memo
                );
            }
        }
        Cmd::Send {
            wallet,
            rpc,
            to,
            amount,
            memo,
        } => {
            let keys = load_wallet(&wallet)?;
            let scan = scan_rpc(&keys, &rpc)?;
            let paycode = resolve_paycode(&rpc, &to)?;
            let _ = publish_paycode(&rpc, &keys.paycode());
            let tx = create_payment(&keys, &scan, &paycode, parse_amount(&amount)?, &memo)?;
            let txid = submit_tx(&rpc, &tx)?;
            println!("submitted {txid}");
        }
        Cmd::Burn { wallet, rpc, amount } => {
            let keys = load_wallet(&wallet)?;
            let scan = scan_rpc(&keys, &rpc)?;
            let tx = create_burn(&keys, &scan, parse_amount(&amount)?)?;
            let txid = submit_tx(&rpc, &tx)?;
            println!("burn submitted {txid}");
        }
    }
    Ok(())
}
