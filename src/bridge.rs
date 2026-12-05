//! Custodial bridge ledger for wQNTA.
//!
//! Native QNTA is locked by sending it to a bridge wallet the operators control.
//! wQNTA is an SPL token those operators mint. Burning wQNTA is the user's request
//! to release the same amount of native QNTA. The fee engine's wQNTA burn is
//! different: the matching native QNTA is destroyed with a consensus burn output
//! and is not paid to anyone.
//!
//! This ledger is the operator's book. It is not Solana consensus and it is not
//! Quantara consensus. A honest operator keeps `outstanding wQNTA == native QNTA
//! still locked for redemptions`. A dishonest operator can mint extra wQNTA or
//! refuse a redemption. An M-of-N multisig on the Solana mint authority and on
//! the native bridge wallet reduces single-key theft. It does not remove the
//! assumption that a quorum of signers follows this ledger.

use serde::{Deserialize, Serialize};

use crate::error::{Result, err};
use crate::params::WRAPPED_TICKER;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deposit {
    pub id: u64,
    pub amount: u64,
    pub native_lock_txid: String,
    pub solana_owner: String,
    pub status: Status,
    pub mint_signature: Option<String>,
    pub release_txid: Option<String>,
    pub burn_signature: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Locked,
    Minted,
    Released,
    FeeBurned,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub deposits: Vec<Deposit>,
    /// Native QNTA destroyed because the fee engine burned the matching wQNTA.
    pub fee_burned: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reserves {
    pub locked_pending_mint: u64,
    pub outstanding_wrapped: u64,
    pub released: u64,
    pub fee_burned: u64,
}

impl Ledger {
    pub fn lock(&mut self, amount: u64, native_lock_txid: &str, solana_owner: &str) -> Result<u64> {
        if amount == 0 || native_lock_txid.is_empty() || solana_owner.is_empty() {
            return Err(err("bridge lock needs an amount, a native txid, and a Solana owner"));
        }
        if self.deposits.iter().any(|d| d.native_lock_txid == native_lock_txid) {
            return Err(err("this native lock is already recorded"));
        }
        let id = self.deposits.len() as u64 + 1;
        self.deposits.push(Deposit {
            id,
            amount,
            native_lock_txid: native_lock_txid.to_string(),
            solana_owner: solana_owner.to_string(),
            status: Status::Locked,
            mint_signature: None,
            release_txid: None,
            burn_signature: None,
        });
        Ok(id)
    }

    pub fn mark_minted(&mut self, id: u64, solana_signature: &str) -> Result<()> {
        let deposit = self.deposit_mut(id)?;
        if deposit.status != Status::Locked {
            return Err(err("only a locked deposit can be minted"));
        }
        if solana_signature.is_empty() {
            return Err(err("mint signature is empty"));
        }
        deposit.status = Status::Minted;
        deposit.mint_signature = Some(solana_signature.to_string());
        Ok(())
    }

    /// User burned wQNTA. The operator may now send the same amount of native QNTA back.
    pub fn mark_released(&mut self, id: u64, burn_signature: &str, release_txid: &str) -> Result<u64> {
        let deposit = self.deposit_mut(id)?;
        if deposit.status != Status::Minted {
            return Err(err("only minted wQNTA can be redeemed"));
        }
        if burn_signature.is_empty() || release_txid.is_empty() {
            return Err(err("redeem needs the wQNTA burn signature and the native release txid"));
        }
        let amount = deposit.amount;
        deposit.status = Status::Released;
        deposit.burn_signature = Some(burn_signature.to_string());
        deposit.release_txid = Some(release_txid.to_string());
        Ok(amount)
    }

    /// Fee-engine path. Burned wQNTA is not redeemed. The native coins are destroyed.
    pub fn mark_fee_burned(&mut self, amount: u64, burn_signature: &str, native_burn_txid: &str) -> Result<()> {
        if amount == 0 || burn_signature.is_empty() || native_burn_txid.is_empty() {
            return Err(err("fee burn needs an amount and both transaction ids"));
        }
        let mut remaining = amount;
        for deposit in &mut self.deposits {
            if deposit.status != Status::Minted || remaining == 0 {
                continue;
            }
            if deposit.amount > remaining {
                return Err(err(
                    "fee burn must cover whole deposits in this MVP; split the wQNTA burn to match a deposit",
                ));
            }
            remaining -= deposit.amount;
            deposit.status = Status::FeeBurned;
            deposit.burn_signature = Some(burn_signature.to_string());
            deposit.release_txid = Some(native_burn_txid.to_string());
        }
        if remaining != 0 {
            return Err(err("fee burn amount does not match minted deposits"));
        }
        self.fee_burned = self
            .fee_burned
            .checked_add(amount)
            .ok_or_else(|| err("fee burn overflow"))?;
        Ok(())
    }

    pub fn reserves(&self) -> Reserves {
        let mut locked_pending_mint = 0u64;
        let mut outstanding_wrapped = 0u64;
        let mut released = 0u64;
        for deposit in &self.deposits {
            match deposit.status {
                Status::Locked => locked_pending_mint += deposit.amount,
                Status::Minted => outstanding_wrapped += deposit.amount,
                Status::Released => released += deposit.amount,
                Status::FeeBurned => {}
            }
        }
        Reserves {
            locked_pending_mint,
            outstanding_wrapped,
            released,
            fee_burned: self.fee_burned,
        }
    }

    fn deposit_mut(&mut self, id: u64) -> Result<&mut Deposit> {
        self.deposits
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| err("unknown bridge deposit"))
    }
}

pub fn mint_command(mint: &str, amount: u64, owner: &str) -> String {
    format!(
        "spl-token mint {mint} {amount} {owner} --fund-recipient --decimals 8  # mints {WRAPPED_TICKER}; dry-run unless QNTA_BRIDGE_DRY_RUN=0"
    )
}

pub fn burn_command(mint: &str, amount: u64) -> String {
    format!("spl-token burn {mint} {amount}  # burns {WRAPPED_TICKER} from the configured owner")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_track_lock_mint_redeem_and_fee_burn() {
        let mut ledger = Ledger::default();
        let a = ledger.lock(100, "native-a", "sol-a").unwrap();
        let b = ledger.lock(40, "native-b", "sol-b").unwrap();
        ledger.mark_minted(a, "mint-a").unwrap();
        ledger.mark_minted(b, "mint-b").unwrap();
        let reserves = ledger.reserves();
        assert_eq!(reserves.outstanding_wrapped, 140);
        assert_eq!(reserves.locked_pending_mint, 0);
        ledger.mark_released(a, "burn-a", "release-a").unwrap();
        ledger.mark_fee_burned(40, "burn-b", "native-burn-b").unwrap();
        let reserves = ledger.reserves();
        assert_eq!(reserves.outstanding_wrapped, 0);
        assert_eq!(reserves.released, 100);
        assert_eq!(reserves.fee_burned, 40);
        assert!(ledger.mark_released(b, "again", "nope").is_err());
    }
}
