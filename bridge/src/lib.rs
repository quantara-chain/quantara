//! Custodial relayer between native QNTA and wQNTA.
//!
//! A lock is a QNTA payment to the bridge wallet whose memo is a Solana pubkey.
//! The memo is encrypted to the bridge view key; the chain does not grow a second
//! address format for it. After enough confirmations the relayer mints the same
//! number of base units of wQNTA (8 decimals, Token-2022).
//!
//! A release is a finalized burn of that mint whose SPL Memo is a `qnta1` address.
//! The relayer then pays that address from the vault.
//!
//! This process is the operator. It is not a smart contract and not Quantara
//! consensus. A multisig on the mint authority is planned and is not implemented.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use quantara::crypto::{decode_address, decode_address_id};
use quantara::error::{Result, err};
use quantara::wallet::Scan;

/// Mainnet wQNTA mint. Token-2022, 8 decimals, no freeze authority.
pub const WQNTA_MINT: &str = "6BWWdhKPgCwgD9NRvFHXjkuoSxpCxJ4oPWpiWAVSZRDd";
/// Mint authority. The keypair for this address is never stored in the repo.
pub const MINT_AUTHORITY: &str = "F4HpJ9q4RUvVNp53LKDtPB52KFTVGN2ui9q7ZmnjUe5D";
pub const TOKEN_2022_PROGRAM: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
pub const MEMO_PROGRAM: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";

pub const DEFAULT_CONFIRMATIONS: u64 = 6;
pub const DEFAULT_TX_CAP: u64 = 100 * quantara::params::COIN;
pub const DEFAULT_DAILY_CAP: u64 = 1_000 * quantara::params::COIN;

#[derive(Clone, Debug)]
pub struct Policy {
    pub confirmations: u64,
    pub tx_cap: u64,
    pub daily_cap: u64,
    pub dry_run: bool,
    pub paused: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            confirmations: DEFAULT_CONFIRMATIONS,
            tx_cap: DEFAULT_TX_CAP,
            daily_cap: DEFAULT_DAILY_CAP,
            dry_run: true,
            paused: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Burn {
    pub signature: String,
    pub amount: u64,
    pub memo: String,
}

pub trait Solana {
    fn token_supply(&self) -> Result<u64>;
    fn mint_to(&mut self, owner: &str, amount: u64, qnta_txid: &str) -> Result<String>;
    fn burns(&self) -> Result<Vec<Burn>>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LockRow {
    pub amount: u64,
    pub solana: String,
    pub height: u64,
    pub status: String,
    pub mint_signature: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseRow {
    pub amount: u64,
    pub qnta: String,
    pub status: String,
    pub release_txid: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Store {
    pub locks: BTreeMap<String, LockRow>,
    pub releases: BTreeMap<String, ReleaseRow>,
    pub day: String,
    pub day_amount: u64,
}

impl Store {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let store: Store = serde_json::from_slice(&fs::read(path)?)?;
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, path)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub minted: Vec<String>,
    pub released: Vec<String>,
    pub skipped: Vec<String>,
    pub solana_error: Option<String>,
}

pub fn parse_solana_pubkey(text: &str) -> Option<String> {
    let text = text.trim();
    let bytes = bs58::decode(text).into_vec().ok()?;
    if bytes.len() != 32 {
        return None;
    }
    Some(text.to_string())
}

pub fn parse_qnta_dest(text: &str) -> bool {
    let text = text.trim();
    decode_address(text).is_ok() || decode_address_id(text).is_ok()
}

pub fn vault_balance(scan: &Scan) -> u64 {
    scan.outputs.iter().filter(|o| !o.spent).map(|o| o.value).sum()
}

fn utc_day() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}", secs / 86_400)
}

fn roll_day(store: &mut Store) {
    let today = utc_day();
    if store.day != today {
        store.day = today;
        store.day_amount = 0;
    }
}

/// One pass. `release(dest, amount)` sends native QNTA and returns the txid.
/// A failed mint or release is not recorded, so the next pass retries it.
/// A recorded txid or Solana signature is never submitted again.
pub fn process<F>(
    scan: &Scan,
    solana: &mut dyn Solana,
    store: &mut Store,
    policy: &Policy,
    mut release: F,
) -> Result<Report>
where
    F: FnMut(&str, u64) -> Result<String>,
{
    let mut report = Report::default();
    if policy.paused {
        report.skipped.push("paused".into());
        return Ok(report);
    }
    roll_day(store);
    for output in &scan.outputs {
        if output.spent {
            continue;
        }
        let Some(solana_owner) = parse_solana_pubkey(&output.memo) else {
            continue;
        };
        let txid = output.outpoint.txid.to_hex();
        if store.locks.contains_key(&txid) {
            continue;
        }
        if scan.tip_height < output.height.saturating_add(policy.confirmations) {
            report.skipped.push(format!("confirming {txid}"));
            continue;
        }
        if output.value > policy.tx_cap {
            store.locks.insert(
                txid,
                LockRow {
                    amount: output.value,
                    solana: solana_owner,
                    height: output.height,
                    status: "rejected-tx-cap".into(),
                    mint_signature: None,
                },
            );
            continue;
        }
        if store.day_amount.saturating_add(output.value) > policy.daily_cap {
            report.skipped.push(format!("daily cap {txid}"));
            continue;
        }
        if policy.dry_run {
            store.day_amount = store.day_amount.saturating_add(output.value);
            store.locks.insert(
                txid.clone(),
                LockRow {
                    amount: output.value,
                    solana: solana_owner,
                    height: output.height,
                    status: "dry-run".into(),
                    mint_signature: None,
                },
            );
            report.minted.push(txid);
            continue;
        }
        match solana.mint_to(&solana_owner, output.value, &txid) {
            Ok(signature) => {
                store.day_amount = store.day_amount.saturating_add(output.value);
                store.locks.insert(
                    txid.clone(),
                    LockRow {
                        amount: output.value,
                        solana: solana_owner,
                        height: output.height,
                        status: "minted".into(),
                        mint_signature: Some(signature),
                    },
                );
                report.minted.push(txid);
            }
            Err(e) => report.skipped.push(format!("mint {txid}: {e}")),
        }
    }

    let burns = match solana.burns() {
        Ok(burns) => burns,
        Err(e) => {
            report.solana_error = Some(e.to_string());
            return Ok(report);
        }
    };
    for burn in burns {
        if store.releases.contains_key(&burn.signature) {
            continue;
        }
        if !parse_qnta_dest(&burn.memo) {
            store.releases.insert(
                burn.signature,
                ReleaseRow {
                    amount: burn.amount,
                    qnta: burn.memo,
                    status: "rejected-address".into(),
                    release_txid: None,
                },
            );
            continue;
        }
        if burn.amount > policy.tx_cap {
            store.releases.insert(
                burn.signature,
                ReleaseRow {
                    amount: burn.amount,
                    qnta: burn.memo,
                    status: "rejected-tx-cap".into(),
                    release_txid: None,
                },
            );
            continue;
        }
        if store.day_amount.saturating_add(burn.amount) > policy.daily_cap {
            report.skipped.push(format!("daily cap {}", burn.signature));
            continue;
        }
        if policy.dry_run {
            store.day_amount = store.day_amount.saturating_add(burn.amount);
            store.releases.insert(
                burn.signature.clone(),
                ReleaseRow {
                    amount: burn.amount,
                    qnta: burn.memo,
                    status: "dry-run".into(),
                    release_txid: None,
                },
            );
            report.released.push(burn.signature);
            continue;
        }
        match release(burn.memo.trim(), burn.amount) {
            Ok(txid) => {
                store.day_amount = store.day_amount.saturating_add(burn.amount);
                store.releases.insert(
                    burn.signature.clone(),
                    ReleaseRow {
                        amount: burn.amount,
                        qnta: burn.memo,
                        status: "released".into(),
                        release_txid: Some(txid),
                    },
                );
                report.released.push(burn.signature);
            }
            Err(e) => report.skipped.push(format!("release {}: {e}", burn.signature)),
        }
    }
    Ok(report)
}

pub fn status_json(
    scan: &Scan,
    store: &Store,
    policy: &Policy,
    wqnta_supply: Option<u64>,
    vault_address: &str,
) -> serde_json::Value {
    let locked = vault_balance(scan);
    serde_json::json!({
        "mint": WQNTA_MINT,
        "mint_authority": MINT_AUTHORITY,
        "token_program": TOKEN_2022_PROGRAM,
        "decimals": 8,
        "vault_address": vault_address,
        "locked_qnta": locked,
        "wqnta_supply": wqnta_supply,
        "reserves_match": wqnta_supply.map(|s| s == locked),
        "locks": store.locks.len(),
        "releases": store.releases.len(),
        "day_amount": store.day_amount,
        "tx_cap": policy.tx_cap,
        "daily_cap": policy.daily_cap,
        "confirmations": policy.confirmations,
        "dry_run": policy.dry_run,
        "paused": policy.paused,
        "note": "Centralized relayer. locked_qnta is the vault's unspent balance. wqnta_supply comes from Solana when the RPC answers. A multisig mint authority is planned and is not in this binary.",
    })
}

/// Pull burns of `mint` out of a `getTransaction` `jsonParsed` result.
pub fn burns_from_parsed(signature: &str, value: &serde_json::Value, mint: &str) -> Vec<Burn> {
    let mut instructions = Vec::new();
    if let Some(list) = value["transaction"]["message"]["instructions"].as_array() {
        instructions.extend(list.iter());
    }
    if let Some(inner) = value["meta"]["innerInstructions"].as_array() {
        for group in inner {
            if let Some(list) = group["instructions"].as_array() {
                instructions.extend(list.iter());
            }
        }
    }
    let mut memo = String::new();
    let mut amounts = Vec::new();
    for ix in instructions {
        let program = ix["program"].as_str().unwrap_or(ix["programId"].as_str().unwrap_or(""));
        if program.contains("memo") || program == MEMO_PROGRAM {
            if let Some(text) = ix["parsed"].as_str() {
                memo = text.trim().to_string();
            }
        }
        let parsed = &ix["parsed"];
        let kind = parsed["type"].as_str().unwrap_or("");
        if kind != "burn" && kind != "burnChecked" {
            continue;
        }
        let info = &parsed["info"];
        if info["mint"].as_str() != Some(mint) {
            continue;
        }
        let amount = info["amount"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| info["tokenAmount"]["amount"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(0);
        if amount > 0 {
            amounts.push(amount);
        }
    }
    amounts
        .into_iter()
        .map(|amount| Burn {
            signature: signature.to_string(),
            amount,
            memo: memo.clone(),
        })
        .collect()
}

#[derive(Default)]
pub struct MockSolana {
    pub supply: u64,
    pub mints: Vec<(String, u64, String)>,
    pub burns: Vec<Burn>,
    pub fail_mint: bool,
}

impl Solana for MockSolana {
    fn token_supply(&self) -> Result<u64> {
        Ok(self.supply)
    }

    fn mint_to(&mut self, owner: &str, amount: u64, qnta_txid: &str) -> Result<String> {
        if self.fail_mint {
            return Err(err("mock mint failed"));
        }
        if let Some(existing) = self.mints.iter().find(|m| m.2 == qnta_txid) {
            return Ok(format!("mock-{}", existing.2));
        }
        self.supply = self.supply.saturating_add(amount);
        self.mints.push((owner.to_string(), amount, qnta_txid.to_string()));
        Ok(format!("mock-{qnta_txid}"))
    }

    fn burns(&self) -> Result<Vec<Burn>> {
        Ok(self.burns.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantara::hashutil::Hash;
    use quantara::wallet::OwnedOutput;
    use quantara::wire::OutPoint;

    fn output(txid_byte: u8, height: u64, value: u64, memo: &str, spent: bool) -> OwnedOutput {
        OwnedOutput {
            outpoint: OutPoint {
                txid: Hash([txid_byte; 32]),
                vout: 0,
            },
            height,
            value,
            memo: memo.into(),
            rho: [0; 32],
            spent,
            coinbase: false,
        }
    }

    fn scan(tip: u64, outputs: Vec<OwnedOutput>) -> Scan {
        Scan {
            tip_height: tip,
            outputs,
        }
    }

    #[test]
    fn lock_is_idempotent_and_waits_for_confirmations() {
        let owner = MINT_AUTHORITY;
        let mut mock = MockSolana::default();
        let mut store = Store::default();
        let policy = Policy {
            confirmations: 6,
            dry_run: false,
            ..Policy::default()
        };
        let early = scan(5, vec![output(1, 0, 50, owner, false)]);
        let report = process(&early, &mut mock, &mut store, &policy, |_, _| Ok("x".into())).unwrap();
        assert!(report.minted.is_empty());
        assert!(mock.mints.is_empty());

        let ready = scan(6, vec![output(1, 0, 50, owner, false)]);
        let report = process(&ready, &mut mock, &mut store, &policy, |_, _| Ok("x".into())).unwrap();
        assert_eq!(report.minted.len(), 1);
        assert_eq!(mock.mints.len(), 1);
        assert_eq!(mock.supply, 50);
        let again = process(&ready, &mut mock, &mut store, &policy, |_, _| Ok("x".into())).unwrap();
        assert!(again.minted.is_empty());
        assert_eq!(mock.mints.len(), 1);
    }

    #[test]
    fn caps_pause_and_release_are_idempotent() {
        let mut mock = MockSolana::default();
        let mut store = Store::default();
        let mut policy = Policy {
            confirmations: 0,
            tx_cap: 100,
            daily_cap: 150,
            dry_run: false,
            paused: true,
        };
        let owner = MINT_AUTHORITY;
        let body = scan(10, vec![output(2, 1, 40, owner, false)]);
        let paused = process(&body, &mut mock, &mut store, &policy, |_, _| Ok("x".into())).unwrap();
        assert_eq!(paused.skipped, vec!["paused".to_string()]);
        assert!(mock.mints.is_empty());

        policy.paused = false;
        process(&body, &mut mock, &mut store, &policy, |_, _| Ok("x".into())).unwrap();
        assert_eq!(mock.supply, 40);
        let huge = scan(10, vec![output(3, 1, 1_000, owner, false)]);
        process(&huge, &mut mock, &mut store, &policy, |_, _| Ok("x".into())).unwrap();
        assert_eq!(mock.mints.len(), 1);
        assert_eq!(store.locks.values().next().map(|r| r.status.as_str()), Some("minted"));
        assert!(store.locks.values().any(|r| r.status == "rejected-tx-cap"));

        let dest = quantara::crypto::WalletKeys::generate().address();
        mock.burns.push(Burn {
            signature: "sig-1".into(),
            amount: 40,
            memo: dest.clone(),
        });
        let mut paid = Vec::new();
        process(&body, &mut mock, &mut store, &policy, |to, amount| {
            paid.push((to.to_string(), amount));
            Ok("native-tx".into())
        })
        .unwrap();
        assert_eq!(paid, vec![(dest, 40)]);
        paid.clear();
        process(&body, &mut mock, &mut store, &policy, |to, amount| {
            paid.push((to.to_string(), amount));
            Ok("native-tx-2".into())
        })
        .unwrap();
        assert!(paid.is_empty());
    }

    #[test]
    fn parsed_burn_requires_the_mint_and_keeps_the_memo() {
        let value = serde_json::json!({
            "transaction": {"message": {"instructions": [
                {"program": "spl-memo", "parsed": "qnta1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"},
                {"program": "spl-token", "parsed": {"type": "burn", "info": {
                    "mint": WQNTA_MINT, "amount": "100"
                }}},
                {"program": "spl-token", "parsed": {"type": "burn", "info": {
                    "mint": "other", "amount": "9"
                }}}
            ]}}
        });
        let burns = burns_from_parsed("abc", &value, WQNTA_MINT);
        assert_eq!(burns.len(), 1);
        assert_eq!(burns[0].amount, 100);
        assert!(burns[0].memo.starts_with("qnta1"));
    }
}
