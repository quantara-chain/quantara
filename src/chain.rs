//! Chain state: most-work consensus, UTXO set, persistence, and reorg.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use num_bigint::BigUint;

use crate::crypto::verify_spend;
use crate::error::{Result, err};
use crate::params::{
    vault_drip, COINBASE_MATURITY, DIFFICULTY_INTERVAL, GENESIS_MESSAGE, GENESIS_TIME,
    MAX_FUTURE_SECS, MAX_SUPPLY, MEDIAN_TIMESPAN, POW_LIMIT_BITS, subsidy,
};
use crate::pow::{block_work, hash_meets_target};
use crate::wire::{
    check_block_structure, coinbase_height, Block, BlockHeader, OutPoint, Transaction, TxIn,
    TxOut, Witness, coinbase_script,
};
use crate::hashutil::Hash;

#[derive(Clone, Debug)]
pub struct Utxo {
    pub value: u64,
    pub height: u64,
    pub coinbase: bool,
    pub spend_commit: [u8; 32],
    pub tokens: Vec<crate::wire::TokenAmount>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenMeta {
    pub name: String,
    pub symbol: String,
    pub decimals: u8,
    pub cap: u64,
    pub issued: u64,
    pub issuer: Vec<u8>,
}

#[derive(Clone, Debug)]
struct Undo {
    spent: Vec<(OutPoint, Utxo)>,
    minted: u64,
    burned: u64,
    vault_before: u64,
    registry: HashMap<[u8; 32], TokenMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectResult {
    Extended { height: u64, hash: Hash },
    Reorg { height: u64, hash: Hash },
    Side { hash: Hash },
    Duplicate,
}

pub struct Chain {
    dir: PathBuf,
    blocks: HashMap<Hash, Block>,
    height_of: HashMap<Hash, u64>,
    work_of: HashMap<Hash, BigUint>,
    main: Vec<Hash>,
    utxo: HashMap<OutPoint, Utxo>,
    undo: HashMap<Hash, Undo>,
    /// New coins actually claimed in coinbases (subsidy taken, not merely scheduled).
    minted: u64,
    /// Coins sent to burn outputs. They are not in the UTXO set and cannot be spent.
    burned: u64,
    /// Already-minted coins held for the per-block miner drip. Not a UTXO.
    vault: u64,
    registry: HashMap<[u8; 32], TokenMeta>,
    /// True while open() replays stored blocks. Replay must never rewrite the block files.
    replaying: bool,
}

impl Chain {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let mut chain = Chain {
            dir,
            blocks: HashMap::new(),
            height_of: HashMap::new(),
            work_of: HashMap::new(),
            main: Vec::new(),
            utxo: HashMap::new(),
            undo: HashMap::new(),
            minted: 0,
            burned: 0,
            vault: 0,
            registry: HashMap::new(),
            replaying: false,
        };
        let files = chain.block_files()?;
        if files.is_empty() {
            chain.bootstrap_genesis();
            chain.persist()?;
            return Ok(chain);
        }
        let now = now_unix();
        chain.replaying = true;
        for (i, path) in files.iter().enumerate() {
            let bytes = fs::read(path)?;
            let block = Block::decode(&bytes)?;
            if i == 0 {
                if block.hash() != genesis_block().hash() {
                    return Err(err(
                        "this datadir was created by a different Quantara genesis",
                    ));
                }
                chain.bootstrap_genesis();
                continue;
            }
            chain.connect(block, now)?;
        }
        chain.replaying = false;
        Ok(chain)
    }

    pub fn datadir(&self) -> &Path {
        &self.dir
    }

    pub fn height(&self) -> u64 {
        self.main.len() as u64 - 1
    }

    pub fn tip_hash(&self) -> Hash {
        *self.main.last().expect("chain has a genesis block")
    }

    pub fn tip_block(&self) -> &Block {
        &self.blocks[&self.tip_hash()]
    }

    pub fn genesis_hash(&self) -> Hash {
        self.main[0]
    }

    pub fn block(&self, hash: &Hash) -> Option<&Block> {
        self.blocks.get(hash)
    }

    pub fn block_at(&self, height: u64) -> Option<&Block> {
        self.main.get(height as usize).map(|h| &self.blocks[h])
    }

    pub fn blocks_from(&self, height: u64, limit: usize) -> Vec<(u64, &Block)> {
        self.main
            .iter()
            .enumerate()
            .skip(height as usize)
            .take(limit)
            .map(|(i, h)| (i as u64, &self.blocks[h]))
            .collect()
    }

    pub fn utxo(&self, outpoint: &OutPoint) -> Option<&Utxo> {
        self.utxo.get(outpoint)
    }

    pub fn work_hex(&self) -> String {
        self.work_of[&self.tip_hash()].to_str_radix(16)
    }

    pub fn next_subsidy(&self) -> u64 {
        subsidy(self.height() + 1)
    }

    /// Circulating coins are the UTXO set. Burned coins are gone for good.
    /// Vault coins are already minted and can leave only as the block drip.
    /// `minted = circulating + burned + vault`, and `minted` never exceeds the cap.
    pub fn supply(&self) -> Supply {
        let circulating = self.utxo.values().fold(0u64, |acc, u| acc + u.value);
        Supply {
            height: self.height(),
            minted: self.minted,
            burned: self.burned,
            vault: self.vault,
            circulating,
            cap: MAX_SUPPLY,
        }
    }

    pub fn vault_balance(&self) -> u64 {
        self.vault
    }

    pub fn vault_drip(&self) -> u64 {
        vault_drip(self.vault)
    }

    pub fn next_bits(&self) -> Result<u32> {
        self.expected_bits(self.tip_hash())
    }

    pub fn connect(&mut self, block: Block, now: u64) -> Result<ConnectResult> {
        let hash = block.hash();
        if self.blocks.contains_key(&hash) {
            return Ok(ConnectResult::Duplicate);
        }
        check_block_structure(&block)?;
        if !hash_meets_target(&hash, block.header.bits)? {
            return Err(err("proof of work is not sufficient"));
        }
        let parent = block.header.prev;
        let parent_height = *self
            .height_of
            .get(&parent)
            .ok_or_else(|| err("block parent is not known"))?;
        let height = parent_height + 1;
        if coinbase_height(match &block.txs[0].inputs[0].witness {
            Witness::Coinbase(script) => script,
            _ => unreachable!("structure check requires a coinbase script"),
        })? != height
        {
            return Err(err("coinbase script height does not match the block"));
        }
        let expected = self.expected_bits(parent)?;
        if block.header.bits != expected {
            return Err(err("block difficulty does not match the schedule"));
        }
        let mtp = self.median_time(parent);
        if block.header.time <= mtp {
            return Err(err("block timestamp is not after the median of its parents"));
        }
        if block.header.time > now.saturating_add(MAX_FUTURE_SECS) {
            return Err(err("block timestamp is too far in the future"));
        }
        let parent_work = self.work_of[&parent].clone();
        let new_work = parent_work + block_work(block.header.bits)?;
        self.blocks.insert(hash, block);
        self.height_of.insert(hash, height);
        self.work_of.insert(hash, new_work.clone());

        let old_tip = self.tip_hash();
        let tip_work = self.work_of[&old_tip].clone();
        if new_work <= tip_work {
            return Ok(ConnectResult::Side { hash });
        }
        match self.reorg_to(hash) {
            Ok(()) => {
                if !self.replaying {
                    if parent == old_tip {
                        self.persist_tip(height, &hash)?;
                    } else {
                        self.persist()?;
                    }
                }
                if parent == old_tip {
                    Ok(ConnectResult::Extended { height, hash })
                } else {
                    Ok(ConnectResult::Reorg { height, hash })
                }
            }
            Err(e) => {
                self.blocks.remove(&hash);
                self.height_of.remove(&hash);
                self.work_of.remove(&hash);
                Err(e)
            }
        }
    }

    /// Fee of a non-coinbase transaction against the current UTXO set.
    pub fn tx_fee(&self, tx: &Transaction) -> Result<u64> {
        if tx.is_coinbase() {
            return Err(err("coinbase has no fee"));
        }
        let mut input_sum = 0u64;
        for input in &tx.inputs {
            let utxo = self
                .utxo
                .get(&input.prev)
                .ok_or_else(|| err("input spends an unknown output"))?;
            input_sum = input_sum
                .checked_add(utxo.value)
                .ok_or_else(|| err("input value overflows"))?;
        }
        let output_sum = output_sum(tx)?;
        let gross = input_sum
            .checked_sub(output_sum)
            .ok_or_else(|| err("outputs exceed inputs"))?;
        Ok(gross - crate::wire::token_fee_burn(tx, gross))
    }

    pub fn token(&self, id: &[u8; 32]) -> Option<&TokenMeta> {
        self.registry.get(id)
    }

    /// Full contextual check used by the mempool. `spend_height` is the height
    /// of the block that would include the transaction.
    pub fn check_tx_contextual(&self, tx: &Transaction, spend_height: u64) -> Result<u64> {
        crate::wire::check_tx_structure(tx, false)?;
        self.eval_spend(tx, spend_height)?;
        let mut registry = self.registry.clone();
        self.assign_tokens(&mut registry, tx)?;
        self.tx_fee(tx)
    }

    fn bootstrap_genesis(&mut self) {
        let block = genesis_block();
        let hash = block.hash();
        let work = block_work(block.header.bits).expect("genesis bits");
        self.blocks.insert(hash, block);
        self.height_of.insert(hash, 0);
        self.work_of.insert(hash, work);
        self.main.push(hash);
    }

    fn reorg_to(&mut self, new_tip: Hash) -> Result<()> {
        let (ancestor, path) = self.fork_suffix(new_tip)?;
        let fork_index = self.height_of[&ancestor] as usize;
        let old: Vec<Hash> = self.main[fork_index + 1..].to_vec();
        for hash in old.iter().rev() {
            self.unapply(*hash)?;
        }
        self.main.truncate(fork_index + 1);
        let mut applied = 0usize;
        for hash in &path {
            if let Err(e) = self.apply(*hash) {
                for done in path[..applied].iter().rev() {
                    self.unapply(*done).expect("partial reorg rolls back");
                    self.main.pop();
                }
                for hash in &old {
                    self.apply(*hash).expect("previous chain is restored");
                }
                self.main.extend_from_slice(&old);
                return Err(e);
            }
            self.main.push(*hash);
            applied += 1;
        }
        Ok(())
    }

    fn fork_suffix(&self, mut hash: Hash) -> Result<(Hash, Vec<Hash>)> {
        let mut path = Vec::new();
        loop {
            let height = *self
                .height_of
                .get(&hash)
                .ok_or_else(|| err("fork walks off the known chain"))?;
            if self.main.get(height as usize) == Some(&hash) {
                path.reverse();
                return Ok((hash, path));
            }
            path.push(hash);
            hash = self.blocks[&hash].header.prev;
            if path.len() > self.blocks.len() + 1 {
                return Err(err("fork did not reach the main chain"));
            }
        }
    }

    fn apply(&mut self, hash: Hash) -> Result<()> {
        let block = self.blocks[&hash].clone();
        let height = self.height_of[&hash];
        if block.header.prev != self.tip_hash() {
            return Err(err("cannot apply a block that does not extend the tip"));
        }
        let delta = self.eval_block(&block, height)?;
        for (outpoint, _) in &delta.spent {
            self.utxo.remove(outpoint);
        }
        for (outpoint, utxo) in &delta.created {
            self.utxo.insert(*outpoint, utxo.clone());
        }
        self.minted = self
            .minted
            .checked_add(delta.minted)
            .ok_or_else(|| err("minted supply overflow"))?;
        self.burned = self
            .burned
            .checked_add(delta.burned)
            .ok_or_else(|| err("burned supply overflow"))?;
        let vault_before = self.vault;
        self.vault = delta.vault;
        let previous_registry = self.registry.clone();
        self.registry = delta.registry;
        self.undo.insert(
            hash,
            Undo {
                spent: delta.spent,
                minted: delta.minted,
                burned: delta.burned,
                vault_before,
                registry: previous_registry,
            },
        );
        let supply = self.supply();
        let identity = supply
            .circulating
            .checked_add(supply.burned)
            .and_then(|s| s.checked_add(supply.vault));
        if identity != Some(supply.minted) || supply.minted > MAX_SUPPLY {
            self.unapply(hash)?;
            return Err(err(
                "block would break circulating + burned + vault == minted, or the 21M cap",
            ));
        }
        Ok(())
    }

    fn unapply(&mut self, hash: Hash) -> Result<()> {
        let block = self.blocks[&hash].clone();
        let undo = self
            .undo
            .remove(&hash)
            .ok_or_else(|| err("missing undo data"))?;
        for tx in &block.txs {
            let txid = tx.txid();
            for vout in 0..tx.outputs.len() {
                self.utxo.remove(&OutPoint {
                    txid,
                    vout: vout as u32,
                });
            }
        }
        for (outpoint, utxo) in undo.spent {
            self.utxo.insert(outpoint, utxo);
        }
        self.minted -= undo.minted;
        self.burned -= undo.burned;
        self.vault = undo.vault_before;
        self.registry = undo.registry;
        Ok(())
    }

    fn eval_block(&self, block: &Block, height: u64) -> Result<Delta> {
        let mut spent_set = HashSet::new();
        let mut spent = Vec::new();
        let vault_before = self.vault;
        let drip_available = vault_drip(vault_before);
        let mut vault_added = 0u64;
        let mut miner_fees = 0u64;
        let mut fee_burned = 0u64;
        let mut registry = self.registry.clone();
        let mut token_outputs: HashMap<(Hash, u32), Vec<crate::wire::TokenAmount>> = HashMap::new();
        for tx in block.txs.iter().skip(1) {
            let fee_inputs = self.eval_spend_with(&spent_set, tx, height)?;
            let output_sum = output_sum(tx)?;
            for output in &tx.outputs {
                if let TxOut::Vault { value } = output {
                    vault_added = vault_added
                        .checked_add(*value)
                        .ok_or_else(|| err("vault deposit overflows"))?;
                }
            }
            let gross = fee_inputs
                .checked_sub(output_sum)
                .ok_or_else(|| err("outputs exceed inputs"))?;
            let burned_fee = crate::wire::token_fee_burn(tx, gross);
            let miner_fee = gross - burned_fee;
            miner_fees = miner_fees
                .checked_add(miner_fee)
                .ok_or_else(|| err("fee overflow"))?;
            fee_burned = fee_burned
                .checked_add(burned_fee)
                .ok_or_else(|| err("burned fee overflow"))?;
            let txid = tx.txid();
            for (vout, amounts) in self.assign_tokens(&mut registry, tx)? {
                token_outputs.insert((txid, vout), amounts);
            }
            for input in &tx.inputs {
                if !spent_set.insert(input.prev) {
                    return Err(err("block double-spends an output"));
                }
                let utxo = self.utxo.get(&input.prev).expect("just checked");
                spent.push((input.prev, utxo.clone()));
            }
        }
        let coinbase_value = output_sum(&block.txs[0])?;
        let allowed = subsidy(height)
            .checked_add(miner_fees)
            .and_then(|v| v.checked_add(drip_available))
            .ok_or_else(|| err("subsidy plus fees overflows"))?;
        if coinbase_value > allowed {
            return Err(err("coinbase pays more than the subsidy, fees, and vault drip"));
        }
        if coinbase_value < miner_fees {
            return Err(err("coinbase does not cover transaction fees"));
        }
        let remainder = coinbase_value - miner_fees;
        let subsidy_taken = remainder.min(subsidy(height));
        let drip_taken = remainder - subsidy_taken;
        if drip_taken > drip_available {
            return Err(err("coinbase takes more from the reward vault than the drip allows"));
        }
        let minted = subsidy_taken;
        let vault = vault_before - drip_taken + vault_added;
        let mut burned = fee_burned;
        let mut created = Vec::new();
        for tx in &block.txs {
            let txid = tx.txid();
            let coinbase = tx.is_coinbase();
            for (vout, output) in tx.outputs.iter().enumerate() {
                match output {
                    TxOut::Burn { value } => {
                        burned = burned
                            .checked_add(*value)
                            .ok_or_else(|| err("burn amount overflows"))?;
                    }
                    TxOut::Vault { .. } => {}
                    TxOut::Pay {
                        value,
                        spend_commit,
                        ..
                    } => {
                        created.push((
                            OutPoint {
                                txid,
                                vout: vout as u32,
                            },
                            Utxo {
                                value: *value,
                                height,
                                coinbase,
                                spend_commit: *spend_commit,
                                tokens: token_outputs
                                    .remove(&(txid, vout as u32))
                                    .unwrap_or_default(),
                            },
                        ));
                    }
                }
            }
        }
        Ok(Delta {
            spent,
            created,
            minted,
            burned,
            vault,
            registry,
        })
    }

    fn assign_tokens(
        &self,
        registry: &mut HashMap<[u8; 32], TokenMeta>,
        tx: &Transaction,
    ) -> Result<Vec<(u32, Vec<crate::wire::TokenAmount>)>> {
        use crate::wire::{token_id, TokenAmount, TokenOp};
        let input_tokens: Vec<crate::wire::TokenAmount> = tx
            .inputs
            .iter()
            .flat_map(|input| {
                self.utxo
                    .get(&input.prev)
                    .map(|u| u.tokens.clone())
                    .unwrap_or_default()
            })
            .collect();
        match &tx.token {
            None => {
                if input_tokens.iter().any(|t| t.amount > 0) {
                    return Err(err("spending a token output requires a token transfer"));
                }
                Ok(Vec::new())
            }
            Some(TokenOp::Issue {
                name,
                symbol,
                decimals,
                cap,
                amount,
                vout,
            }) => {
                if input_tokens.iter().any(|t| t.amount > 0) {
                    return Err(err("an issue transaction cannot spend existing tokens"));
                }
                if *amount == 0 || *amount > *cap {
                    return Err(err("issue amount is outside the token cap"));
                }
                let issuer = issuer_key(tx)?;
                if !matches!(tx.outputs.get(*vout as usize), Some(crate::wire::TxOut::Pay { .. })) {
                    return Err(err("issued tokens must land on a pay output"));
                }
                let id = token_id(&issuer, name, symbol, *decimals, *cap);
                match registry.get_mut(&id) {
                    Some(meta) => {
                        if meta.issuer != issuer || meta.cap != *cap || meta.decimals != *decimals {
                            return Err(err("token id does not match the existing record"));
                        }
                        meta.issued = meta
                            .issued
                            .checked_add(*amount)
                            .ok_or_else(|| err("token supply overflow"))?;
                        if meta.issued > meta.cap {
                            return Err(err("token issue exceeds the cap"));
                        }
                    }
                    None => {
                        registry.insert(
                            id,
                            TokenMeta {
                                name: name.clone(),
                                symbol: symbol.clone(),
                                decimals: *decimals,
                                cap: *cap,
                                issued: *amount,
                                issuer,
                            },
                        );
                    }
                }
                Ok(vec![(
                    *vout,
                    vec![TokenAmount { id, amount: *amount }],
                )])
            }
            Some(TokenOp::Transfer { id, outputs }) => {
                let incoming: u64 = input_tokens
                    .iter()
                    .filter(|t| t.id == *id)
                    .try_fold(0u64, |acc, t| acc.checked_add(t.amount))
                    .ok_or_else(|| err("token input overflow"))?;
                if input_tokens.iter().any(|t| t.id != *id && t.amount > 0) {
                    return Err(err("a transfer must spend only one token id"));
                }
                let mut outgoing = 0u64;
                let mut seen = HashSet::new();
                let mut assigned = Vec::new();
                for (vout, amount) in outputs {
                    if *amount == 0 || !seen.insert(*vout) {
                        return Err(err("token transfer outputs are invalid"));
                    }
                    if !matches!(tx.outputs.get(*vout as usize), Some(crate::wire::TxOut::Pay { .. }))
                    {
                        return Err(err("tokens cannot be assigned to a burn output"));
                    }
                    outgoing = outgoing
                        .checked_add(*amount)
                        .ok_or_else(|| err("token output overflow"))?;
                    assigned.push((
                        *vout,
                        vec![TokenAmount {
                            id: *id,
                            amount: *amount,
                        }],
                    ));
                }
                if incoming != outgoing {
                    return Err(err("token amounts are not conserved"));
                }
                if registry.get(id).is_none() {
                    return Err(err("unknown token"));
                }
                Ok(assigned)
            }
        }
    }

    fn eval_spend(&self, tx: &Transaction, spend_height: u64) -> Result<u64> {
        self.eval_spend_with(&HashSet::new(), tx, spend_height)
    }

    fn eval_spend_with(
        &self,
        already: &HashSet<OutPoint>,
        tx: &Transaction,
        spend_height: u64,
    ) -> Result<u64> {
        let mut sum = 0u64;
        let mut seen = HashSet::new();
        for (index, input) in tx.inputs.iter().enumerate() {
            if !seen.insert(input.prev) || already.contains(&input.prev) {
                return Err(err("transaction double-spends an output"));
            }
            let utxo = self
                .utxo
                .get(&input.prev)
                .ok_or_else(|| err("input spends an unknown or already spent output"))?;
            if utxo.coinbase && spend_height < utxo.height + COINBASE_MATURITY {
                return Err(err("coinbase output is still maturing"));
            }
            let Witness::Spend { auth_pk, rho, sig } = &input.witness else {
                return Err(err("spend input is missing a signature"));
            };
            if crate::crypto::spend_commit(auth_pk, rho) != utxo.spend_commit {
                return Err(err("spend commitment does not match this output"));
            }
            verify_spend(auth_pk, &tx.signing_message(index as u32), sig)?;
            sum = sum
                .checked_add(utxo.value)
                .ok_or_else(|| err("input value overflows"))?;
        }
        Ok(sum)
    }

    fn expected_bits(&self, parent: Hash) -> Result<u32> {
        let parent_height = self.height_of[&parent];
        let next = parent_height + 1;
        let parent_bits = self.blocks[&parent].header.bits;
        if next % DIFFICULTY_INTERVAL != 0 {
            return Ok(parent_bits);
        }
        let origin_height = next - DIFFICULTY_INTERVAL;
        let origin = self.ancestor_at(parent, origin_height)?;
        let span = self.blocks[&parent]
            .header
            .time
            .saturating_sub(self.blocks[&origin].header.time);
        crate::pow::retarget(parent_bits, span)
    }

    fn ancestor_at(&self, mut hash: Hash, height: u64) -> Result<Hash> {
        loop {
            let here = self.height_of[&hash];
            if here == height {
                return Ok(hash);
            }
            if here < height || hash == self.blocks[&hash].header.prev && here == 0 {
                return Err(err("missing ancestor for difficulty adjustment"));
            }
            hash = self.blocks[&hash].header.prev;
        }
    }

    fn median_time(&self, mut hash: Hash) -> u64 {
        let mut times = Vec::new();
        for _ in 0..MEDIAN_TIMESPAN {
            times.push(self.blocks[&hash].header.time);
            let prev = self.blocks[&hash].header.prev;
            if prev == Hash::ZERO {
                break;
            }
            hash = prev;
        }
        times.sort_unstable();
        times[times.len() / 2]
    }

    pub fn median_time_at(&self, hash: Hash) -> Option<u64> {
        self.blocks.contains_key(&hash).then(|| self.median_time(hash))
    }

    pub fn height_of(&self, hash: Hash) -> Option<u64> {
        self.height_of.get(&hash).copied()
    }

    pub fn expected_bits_after(&self, parent: Hash) -> Result<u32> {
        self.expected_bits(parent)
    }

    fn block_files(&self) -> Result<Vec<PathBuf>> {
        let dir = self.dir.join("blocks");
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.path().extension().and_then(|e| e.to_str()) == Some("bin") {
                files.push(entry.path());
            }
        }
        files.sort();
        Ok(files)
    }

    /// Append one block file for the new tip instead of rewriting the whole chain.
    fn persist_tip(&self, height: u64, hash: &Hash) -> Result<()> {
        let live = self.dir.join("blocks");
        fs::create_dir_all(&live)?;
        let tmp = live.join(format!("{height:08}.tmp"));
        fs::write(&tmp, self.blocks[hash].encode())?;
        fs::rename(&tmp, live.join(format!("{height:08}.bin")))?;
        Ok(())
    }

    fn persist(&self) -> Result<()> {
        let tmp = self.dir.join("blocks.tmp");
        if tmp.exists() {
            fs::remove_dir_all(&tmp)?;
        }
        fs::create_dir_all(&tmp)?;
        for (i, hash) in self.main.iter().enumerate() {
            fs::write(tmp.join(format!("{i:08}.bin")), self.blocks[hash].encode())?;
        }
        let live = self.dir.join("blocks");
        if live.exists() {
            fs::remove_dir_all(&live)?;
        }
        fs::rename(&tmp, &live)?;
        Ok(())
    }
}

struct Delta {
    spent: Vec<(OutPoint, Utxo)>,
    created: Vec<(OutPoint, Utxo)>,
    minted: u64,
    burned: u64,
    vault: u64,
    registry: HashMap<[u8; 32], TokenMeta>,
}

fn issuer_key(tx: &Transaction) -> Result<Vec<u8>> {
    let crate::wire::Witness::Spend { auth_pk, .. } = &tx.inputs[0].witness else {
        return Err(err("token operation needs a signed input"));
    };
    Ok(auth_pk.clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Supply {
    pub height: u64,
    pub minted: u64,
    pub burned: u64,
    pub vault: u64,
    pub circulating: u64,
    pub cap: u64,
}

fn output_sum(tx: &Transaction) -> Result<u64> {
    let mut sum = 0u64;
    for output in &tx.outputs {
        sum = sum
            .checked_add(output.value())
            .ok_or_else(|| err("output value overflows"))?;
    }
    Ok(sum)
}

pub fn genesis_block() -> Block {
    static GENESIS: OnceLock<Block> = OnceLock::new();
    GENESIS.get_or_init(mine_genesis).clone()
}

fn mine_genesis() -> Block {
    let script = coinbase_script(0, GENESIS_MESSAGE);
    let tx = Transaction {
        version: crate::params::TX_VERSION,
        inputs: vec![TxIn {
            prev: OutPoint::coinbase(),
            sequence: u32::MAX,
            witness: Witness::Coinbase(script),
        }],
        outputs: Vec::new(),
        lock_time: 0,
        token: None,
    };
    let merkle = crate::hashutil::merkle_root(&[tx.txid()]);
    let mut nonce = 0u64;
    loop {
        let header = BlockHeader {
            version: crate::params::BLOCK_VERSION,
            prev: Hash::ZERO,
            merkle_root: merkle,
            time: GENESIS_TIME,
            bits: POW_LIMIT_BITS,
            nonce,
        };
        let block = Block {
            header,
            txs: vec![tx.clone()],
        };
        if hash_meets_target(&block.hash(), POW_LIMIT_BITS).unwrap_or(false) {
            return block;
        }
        nonce = nonce.checked_add(1).expect("genesis nonce space exhausted");
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(GENESIS_TIME)
}

/// Outputs created by `tx`, in order. Used by tests and the wallet.
pub fn tx_outpoints(tx: &Transaction) -> Vec<OutPoint> {
    let txid = tx.txid();
    (0..tx.outputs.len())
        .map(|vout| OutPoint {
            txid,
            vout: vout as u32,
        })
        .collect()
}

pub fn output_ref(output: &TxOut) -> &TxOut {
    output
}
