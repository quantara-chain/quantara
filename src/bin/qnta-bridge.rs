//! Operator tool for the custodial wQNTA bridge. Dry-run unless QNTA_BRIDGE_DRY_RUN=0.

use std::fs;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use quantara::bridge::{burn_command, mint_command, Ledger};
use quantara::params::{format_amount, parse_amount, TICKER, WRAPPED_TICKER};

#[derive(Parser)]
#[command(name = "qnta-bridge", about = "Custodial wQNTA bridge ledger")]
struct Args {
    #[arg(long, default_value = "bridge-ledger.json")]
    ledger: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Record native QNTA locked to the bridge wallet.
    Lock {
        #[arg(long)]
        amount: String,
        #[arg(long)]
        txid: String,
        #[arg(long)]
        solana_owner: String,
    },
    /// Print the spl-token mint command. Writes the ledger only when dry-run is off and --signature is set.
    Mint {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        signature: Option<String>,
    },
    /// After a user burns wQNTA, record the native release.
    Redeem {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        burn_signature: String,
        #[arg(long)]
        release_txid: String,
    },
    /// Fee-engine path: burned wQNTA, native QNTA destroyed rather than released.
    FeeBurn {
        #[arg(long)]
        amount: String,
        #[arg(long)]
        burn_signature: String,
        #[arg(long)]
        native_burn_txid: String,
    },
    Status,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("qnta-bridge: {e}");
        std::process::exit(1);
    }
}

fn run() -> quantara::error::Result<()> {
    let args = Args::parse();
    let mut ledger = load(&args.ledger)?;
    let dry = std::env::var("QNTA_BRIDGE_DRY_RUN").unwrap_or_else(|_| "1".into()) != "0";
    let mint = std::env::var("QNTA_WQNTA_MINT").unwrap_or_else(|_| "<set QNTA_WQNTA_MINT>".into());
    match args.cmd {
        Cmd::Lock {
            amount,
            txid,
            solana_owner,
        } => {
            let id = ledger.lock(parse_amount(&amount)?, &txid, &solana_owner)?;
            save(&args.ledger, &ledger)?;
            println!("recorded lock {id} for {amount} {TICKER}. Mint {WRAPPED_TICKER} only after this tx has confirmations.");
        }
        Cmd::Mint { id, signature } => {
            let deposit = ledger
                .deposits
                .iter()
                .find(|d| d.id == id)
                .ok_or_else(|| quantara::error::err("unknown deposit"))?;
            println!(
                "{}",
                mint_command(&mint, deposit.amount, &deposit.solana_owner)
            );
            if dry {
                println!("dry-run: ledger not marked minted. Set QNTA_BRIDGE_DRY_RUN=0 and pass --signature after the Solana transaction confirms.");
            } else {
                let signature = signature.ok_or_else(|| quantara::error::err("missing --signature"))?;
                ledger.mark_minted(id, &signature)?;
                save(&args.ledger, &ledger)?;
                println!("marked minted");
            }
        }
        Cmd::Redeem {
            id,
            burn_signature,
            release_txid,
        } => {
            if dry {
                println!("dry-run redeem {id}: would require burn {burn_signature} and native release {release_txid}");
            } else {
                let amount = ledger.mark_released(id, &burn_signature, &release_txid)?;
                save(&args.ledger, &ledger)?;
                println!("released {} {TICKER}", format_amount(amount));
            }
        }
        Cmd::FeeBurn {
            amount,
            burn_signature,
            native_burn_txid,
        } => {
            println!("{}", burn_command(&mint, parse_amount(&amount)?));
            if dry {
                println!("dry-run fee burn. Native tx {native_burn_txid} must be a Quantara burn output, not a payment.");
            } else {
                ledger.mark_fee_burned(parse_amount(&amount)?, &burn_signature, &native_burn_txid)?;
                save(&args.ledger, &ledger)?;
                println!("recorded fee burn; native {TICKER} is not redeemable");
            }
        }
        Cmd::Status => {
            let reserves = ledger.reserves();
            println!("pending mint {} {TICKER}", format_amount(reserves.locked_pending_mint));
            println!(
                "outstanding {WRAPPED_TICKER} {} (must match native still locked for redemption)",
                format_amount(reserves.outstanding_wrapped)
            );
            println!("released {}", format_amount(reserves.released));
            println!("fee-burned native {}", format_amount(reserves.fee_burned));
        }
    }
    Ok(())
}

fn load(path: &PathBuf) -> quantara::error::Result<Ledger> {
    if !path.exists() {
        return Ok(Ledger::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save(path: &PathBuf, ledger: &Ledger) -> quantara::error::Result<()> {
    fs::write(path, serde_json::to_vec_pretty(ledger)?)?;
    Ok(())
}
