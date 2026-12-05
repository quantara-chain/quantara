//! Transactions waiting to be mined. Only confirmed outputs may be spent.

use std::collections::{HashMap, HashSet};

use crate::chain::Chain;
use crate::error::{Result, err};
use crate::hashutil::Hash;
use crate::wire::{OutPoint, Transaction};

#[derive(Default)]
pub struct Mempool {
    txs: HashMap<Hash, Transaction>,
    spent: HashMap<OutPoint, Hash>,
}

impl Mempool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.txs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.txs.is_empty()
    }

    pub fn get(&self, txid: &Hash) -> Option<&Transaction> {
        self.txs.get(txid)
    }

    pub fn transactions(&self) -> Vec<Transaction> {
        let mut txs: Vec<_> = self.txs.values().cloned().collect();
        txs.sort_by_key(|tx| tx.txid());
        txs
    }

    pub fn insert(&mut self, chain: &Chain, tx: Transaction) -> Result<Hash> {
        let txid = tx.txid();
        if self.txs.contains_key(&txid) {
            return Err(err("transaction is already in the mempool"));
        }
        let spend_height = chain.height() + 1;
        chain.check_tx_contextual(&tx, spend_height)?;
        for input in &tx.inputs {
            if self.spent.contains_key(&input.prev) {
                return Err(err("mempool already has a transaction spending this output"));
            }
        }
        for input in &tx.inputs {
            self.spent.insert(input.prev, txid);
        }
        self.txs.insert(txid, tx);
        Ok(txid)
    }

    /// Drop transactions that the new chain tip no longer accepts.
    pub fn refresh(&mut self, chain: &Chain) {
        let old = std::mem::take(&mut self.txs);
        self.spent.clear();
        let mut txs: Vec<_> = old.into_values().collect();
        txs.sort_by_key(|tx| tx.txid());
        for tx in txs {
            let _ = self.insert(chain, tx);
        }
    }

    pub fn conflicts<'a>(&'a self, tx: &'a Transaction) -> bool {
        tx.inputs.iter().any(|input| self.spent.contains_key(&input.prev))
    }

    pub fn outpoints(&self) -> HashSet<OutPoint> {
        self.spent.keys().copied().collect()
    }
}
