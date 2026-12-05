//! Canonical transaction and block encoding.
//!
//! Every hash that consensus cares about is taken over these bytes. Field order
//! is fixed; unknown versions are rejected.

use crate::crypto::signing_message;
use crate::error::{Result, err};
use crate::hashutil::{Hash, blake3_tagged, merkle_root};
use crate::params::{
    BLOCK_VERSION, COMMIT_LEN, KEM_CT_LEN, MAX_COINBASE_SCRIPT, MAX_INPUTS, MAX_OUTPUTS,
    MAX_TXS_PER_BLOCK, MIN_COINBASE_SCRIPT, SIG_LEN, SPEND_PK_LEN, SPEND_WITNESS_LEN,
    TOKEN_FEE_BURN_BPS, TX_VERSION, TX_VERSION_TOKEN,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OutPoint {
    pub txid: Hash,
    pub vout: u32,
}

impl OutPoint {
    pub fn coinbase() -> Self {
        Self {
            txid: Hash::ZERO,
            vout: u32::MAX,
        }
    }

    pub fn is_coinbase(self) -> bool {
        self.txid == Hash::ZERO && self.vout == u32::MAX
    }
}

/// `Pay` is a stealth output. `Burn` is permanently unspendable: consensus never
/// inserts it into the UTXO set, so the coins cannot come back.
/// `Vault` moves already-minted coins into the miner-reward vault. It is not a
/// UTXO. Only the per-block drip can leave the vault, and that drip is not a mint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxOut {
    Pay {
        value: u64,
        kem_ct: Vec<u8>,
        view_tag: u8,
        payload: Vec<u8>,
        spend_commit: [u8; COMMIT_LEN],
    },
    Burn {
        value: u64,
    },
    Vault {
        value: u64,
    },
}

impl TxOut {
    pub fn value(&self) -> u64 {
        match self {
            TxOut::Pay { value, .. } | TxOut::Burn { value } | TxOut::Vault { value } => *value,
        }
    }

    pub fn is_burn(&self) -> bool {
        matches!(self, TxOut::Burn { .. })
    }

    pub fn is_vault(&self) -> bool {
        matches!(self, TxOut::Vault { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Witness {
    Coinbase(Vec<u8>),
    Spend {
        auth_pk: Vec<u8>,
        rho: [u8; 32],
        sig: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxIn {
    pub prev: OutPoint,
    pub sequence: u32,
    pub witness: Witness,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenAmount {
    pub id: [u8; 32],
    pub amount: u64,
}

/// Runes-style fungible op carried by a version-2 transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenOp {
    Issue {
        name: String,
        symbol: String,
        decimals: u8,
        cap: u64,
        amount: u64,
        vout: u32,
    },
    Transfer {
        id: [u8; 32],
        outputs: Vec<(u32, u64)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    pub version: u32,
    pub inputs: Vec<TxIn>,
    pub outputs: Vec<TxOut>,
    pub lock_time: u32,
    pub token: Option<TokenOp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    pub version: u32,
    pub prev: Hash,
    pub merkle_root: Hash,
    pub time: u64,
    pub bits: u32,
    pub nonce: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub header: BlockHeader,
    pub txs: Vec<Transaction>,
}

impl Transaction {
    pub fn is_coinbase(&self) -> bool {
        self.inputs.len() == 1 && self.inputs[0].prev.is_coinbase()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::new();
        w.u32(self.version);
        w.u32(self.inputs.len() as u32);
        for input in &self.inputs {
            encode_input(&mut w, input);
        }
        w.u32(self.outputs.len() as u32);
        for output in &self.outputs {
            encode_output(&mut w, output);
        }
        w.u32(self.lock_time);
        w.bytes(&encode_token(&self.token));
        w.0
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = R::new(bytes);
        let tx = decode_tx(&mut r)?;
        if !r.is_empty() {
            return Err(err("trailing bytes after transaction"));
        }
        Ok(tx)
    }

    pub fn txid(&self) -> Hash {
        blake3_tagged("QNTA/txid/v1", &[&self.encode()])
    }

    /// Message digest covered by each input's ML-DSA signature.
    /// Signatures themselves are not included, so the digest is stable while signing.
    pub fn sighash(&self, input_index: u32) -> Hash {
        let mut buf = Vec::new();
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.extend_from_slice(&self.lock_time.to_le_bytes());
        buf.extend_from_slice(&input_index.to_le_bytes());
        buf.extend_from_slice(&(self.inputs.len() as u32).to_le_bytes());
        for input in &self.inputs {
            buf.extend_from_slice(input.prev.txid.as_bytes());
            buf.extend_from_slice(&input.prev.vout.to_le_bytes());
            buf.extend_from_slice(&input.sequence.to_le_bytes());
            match &input.witness {
                Witness::Coinbase(script) => {
                    buf.extend_from_slice(&(script.len() as u32).to_le_bytes());
                    buf.extend_from_slice(script);
                }
                Witness::Spend { auth_pk, rho, sig: _ } => {
                    buf.extend_from_slice(auth_pk);
                    buf.extend_from_slice(rho);
                }
            }
        }
        buf.extend_from_slice(&(self.outputs.len() as u32).to_le_bytes());
        for output in &self.outputs {
            buf.extend_from_slice(&encode_output_bytes(output));
        }
        buf.extend_from_slice(&encode_token(&self.token));
        blake3_tagged("QNTA/sighash/v1", &[&buf])
    }

    pub fn signing_message(&self, input_index: u32) -> Vec<u8> {
        signing_message(self.sighash(input_index).as_bytes())
    }
}

impl BlockHeader {
    pub fn encode(&self) -> [u8; 88] {
        let mut out = [0u8; 88];
        out[0..4].copy_from_slice(&self.version.to_le_bytes());
        out[4..36].copy_from_slice(self.prev.as_bytes());
        out[36..68].copy_from_slice(self.merkle_root.as_bytes());
        out[68..76].copy_from_slice(&self.time.to_le_bytes());
        out[76..80].copy_from_slice(&self.bits.to_le_bytes());
        out[80..88].copy_from_slice(&self.nonce.to_le_bytes());
        out
    }

    pub fn hash(&self) -> Hash {
        blake3_tagged("QNTA/pow/v1", &[&self.encode()])
    }
}

impl Block {
    pub fn hash(&self) -> Hash {
        self.header.hash()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::new();
        w.bytes(&self.header.encode());
        w.u32(self.txs.len() as u32);
        for tx in &self.txs {
            let raw = tx.encode();
            w.u32(raw.len() as u32);
            w.bytes(&raw);
        }
        w.0
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 88 + 4 {
            return Err(err("block is too short"));
        }
        let header = BlockHeader {
            version: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            prev: Hash(bytes[4..36].try_into().unwrap()),
            merkle_root: Hash(bytes[36..68].try_into().unwrap()),
            time: u64::from_le_bytes(bytes[68..76].try_into().unwrap()),
            bits: u32::from_le_bytes(bytes[76..80].try_into().unwrap()),
            nonce: u64::from_le_bytes(bytes[80..88].try_into().unwrap()),
        };
        let mut r = R::new(&bytes[88..]);
        let n = r.u32()? as usize;
        if n == 0 || n > MAX_TXS_PER_BLOCK {
            return Err(err("block transaction count is invalid"));
        }
        let mut txs = Vec::with_capacity(n);
        for _ in 0..n {
            let len = r.u32()? as usize;
            if len > bytes.len() {
                return Err(err("transaction length overflows the block"));
            }
            let raw = r.take(len)?;
            txs.push(Transaction::decode(raw)?);
        }
        if !r.is_empty() {
            return Err(err("trailing bytes after block"));
        }
        Ok(Block { header, txs })
    }

    pub fn merkle_root(&self) -> Hash {
        merkle_root(&self.txs.iter().map(|tx| tx.txid()).collect::<Vec<_>>())
    }
}

pub fn inputs_hash(inputs: &[TxIn]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(inputs.len() * 36);
    for input in inputs {
        buf.extend_from_slice(input.prev.txid.as_bytes());
        buf.extend_from_slice(&input.prev.vout.to_le_bytes());
    }
    blake3_tagged("QNTA/inputs-hash/v1", &[&buf]).0
}

pub fn coinbase_script(height: u64, extra: &[u8]) -> Vec<u8> {
    let mut script = height.to_le_bytes().to_vec();
    script.extend_from_slice(extra);
    script
}

pub fn coinbase_height(script: &[u8]) -> Result<u64> {
    if script.len() < MIN_COINBASE_SCRIPT || script.len() > MAX_COINBASE_SCRIPT {
        return Err(err("coinbase script length is out of range"));
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&script[..8]);
    Ok(u64::from_le_bytes(buf))
}

/// Structural checks that do not need the UTXO set.
pub fn check_tx_structure(tx: &Transaction, expect_coinbase: bool) -> Result<()> {
    if tx.version != TX_VERSION && tx.version != TX_VERSION_TOKEN {
        return Err(err("unsupported transaction version"));
    }
    let plain = tx.version == TX_VERSION && tx.token.is_none();
    let with_token = tx.version == TX_VERSION_TOKEN && tx.token.is_some();
    if !plain && !with_token {
        return Err(err("token operations require transaction version 2"));
    }
    if tx.lock_time != 0 {
        return Err(err("lock time must be zero"));
    }
    if tx.inputs.is_empty() || tx.inputs.len() > MAX_INPUTS {
        return Err(err("transaction input count is invalid"));
    }
    if tx.outputs.len() > MAX_OUTPUTS {
        return Err(err("transaction output count is invalid"));
    }
    let coinbase = tx.is_coinbase();
    if coinbase != expect_coinbase {
        return Err(err(if expect_coinbase {
            "first transaction must be a coinbase"
        } else {
            "only the first transaction may be a coinbase"
        }));
    }
    if coinbase {
        if tx.inputs.len() != 1 {
            return Err(err("coinbase must have exactly one input"));
        }
        match &tx.inputs[0].witness {
            Witness::Coinbase(script) => {
                coinbase_height(script)?;
            }
            Witness::Spend { .. } => return Err(err("coinbase witness is not a script")),
        }
    }
    let mut seen = std::collections::HashSet::new();
    for input in &tx.inputs {
        if !coinbase && input.prev.is_coinbase() {
            return Err(err("non-coinbase input uses the coinbase outpoint"));
        }
        if !seen.insert(input.prev) {
            return Err(err("duplicate input in transaction"));
        }
        match &input.witness {
            Witness::Coinbase(script) => {
                if !coinbase {
                    return Err(err("spend input carries a coinbase script"));
                }
                coinbase_height(script)?;
            }
            Witness::Spend { auth_pk, rho: _, sig } => {
                if coinbase {
                    return Err(err("coinbase input carries a spend witness"));
                }
                if auth_pk.len() != SPEND_PK_LEN || sig.len() != SIG_LEN {
                    return Err(err("spend witness has the wrong size"));
                }
            }
        }
    }
    for output in &tx.outputs {
        if output.value() == 0 {
            return Err(err("output value must be positive"));
        }
        if let TxOut::Pay {
            kem_ct, payload, ..
        } = output
        {
            if kem_ct.len() != KEM_CT_LEN || payload.len() > 1024 || payload.len() < 16 {
                return Err(err("output ciphertext or payload has the wrong size"));
            }
        }
        if output.is_burn() && coinbase {
            return Err(err("a coinbase cannot burn newly issued coins"));
        }
        if output.is_vault() && coinbase {
            return Err(err("a coinbase cannot deposit into the reward vault"));
        }
    }
    Ok(())
}

pub fn check_block_structure(block: &Block) -> Result<()> {
    if block.header.version != BLOCK_VERSION {
        return Err(err("unsupported block version"));
    }
    if block.txs.is_empty() || block.txs.len() > MAX_TXS_PER_BLOCK {
        return Err(err("block must contain at least one transaction"));
    }
    if block.encode().len() > crate::params::MAX_BLOCK_BYTES {
        return Err(err("block exceeds the size limit"));
    }
    check_tx_structure(&block.txs[0], true)?;
    for tx in block.txs.iter().skip(1) {
        check_tx_structure(tx, false)?;
    }
    if block.merkle_root() != block.header.merkle_root {
        return Err(err("merkle root does not match the transactions"));
    }
    Ok(())
}

fn encode_input(w: &mut W, input: &TxIn) {
    w.bytes(input.prev.txid.as_bytes());
    w.u32(input.prev.vout);
    w.u32(input.sequence);
    let witness = encode_witness(input);
    w.u32(witness.len() as u32);
    w.bytes(&witness);
}

fn encode_witness(input: &TxIn) -> Vec<u8> {
    match &input.witness {
        Witness::Coinbase(script) => script.clone(),
        Witness::Spend { auth_pk, rho, sig } => {
            let mut v = Vec::with_capacity(SPEND_WITNESS_LEN);
            v.extend_from_slice(auth_pk);
            v.extend_from_slice(rho);
            v.extend_from_slice(sig);
            v
        }
    }
}

fn encode_output(w: &mut W, output: &TxOut) {
    w.bytes(&encode_output_bytes(output));
}

fn encode_output_bytes(output: &TxOut) -> Vec<u8> {
    let mut w = W::new();
    match output {
        TxOut::Pay {
            value,
            kem_ct,
            view_tag,
            payload,
            spend_commit,
        } => {
            w.u8(1);
            w.u64(*value);
            w.bytes(kem_ct);
            w.u8(*view_tag);
            w.u32(payload.len() as u32);
            w.bytes(payload);
            w.bytes(spend_commit);
        }
        TxOut::Burn { value } => {
            w.u8(2);
            w.u64(*value);
        }
        TxOut::Vault { value } => {
            w.u8(3);
            w.u64(*value);
        }
    }
    w.0
}

fn decode_tx(r: &mut R<'_>) -> Result<Transaction> {
    let version = r.u32()?;
    let n_in = r.u32()? as usize;
    if n_in == 0 || n_in > MAX_INPUTS {
        return Err(err("transaction input count is invalid"));
    }
    let mut inputs = Vec::with_capacity(n_in);
    for _ in 0..n_in {
        let txid = Hash(r.array()?);
        let vout = r.u32()?;
        let sequence = r.u32()?;
        let prev = OutPoint { txid, vout };
        let wlen = r.u32()? as usize;
        if wlen > 1_000_000 {
            return Err(err("witness is too large"));
        }
        let witness_bytes = r.take(wlen)?.to_vec();
        let witness = if prev.is_coinbase() {
            Witness::Coinbase(witness_bytes)
        } else if witness_bytes.len() != SPEND_WITNESS_LEN {
            return Err(err("spend witness has the wrong size"));
        } else {
            let auth_pk = witness_bytes[..SPEND_PK_LEN].to_vec();
            let mut rho = [0u8; 32];
            rho.copy_from_slice(&witness_bytes[SPEND_PK_LEN..SPEND_PK_LEN + 32]);
            let sig = witness_bytes[SPEND_PK_LEN + 32..].to_vec();
            Witness::Spend { auth_pk, rho, sig }
        };
        inputs.push(TxIn {
            prev,
            sequence,
            witness,
        });
    }
    let n_out = r.u32()? as usize;
    if n_out > MAX_OUTPUTS {
        return Err(err("transaction output count is invalid"));
    }
    let mut outputs = Vec::with_capacity(n_out);
    for _ in 0..n_out {
        let tag = r.u8()?;
        let output = match tag {
            1 => {
                let value = r.u64()?;
                let kem_ct = r.take(KEM_CT_LEN)?.to_vec();
                let view_tag = r.u8()?;
                let plen = r.u32()? as usize;
                if plen > 1024 {
                    return Err(err("encrypted payload is too large"));
                }
                let payload = r.take(plen)?.to_vec();
                let spend_commit: [u8; COMMIT_LEN] = r.array()?;
                TxOut::Pay {
                    value,
                    kem_ct,
                    view_tag,
                    payload,
                    spend_commit,
                }
            }
            2 => TxOut::Burn { value: r.u64()? },
            3 => TxOut::Vault { value: r.u64()? },
            _ => return Err(err("unknown output type")),
        };
        outputs.push(output);
    }
    let lock_time = r.u32()?;
    let token = if version == TX_VERSION_TOKEN {
        Some(decode_token(r)?)
    } else {
        None
    };
    Ok(Transaction {
        version,
        inputs,
        outputs,
        lock_time,
        token,
    })
}

pub fn token_id(issuer: &[u8], name: &str, symbol: &str, decimals: u8, cap: u64) -> [u8; 32] {
    crate::hashutil::sha3_256_tagged(
        "QNTA/token-id/v1",
        &[
            issuer,
            name.as_bytes(),
            symbol.as_bytes(),
            &[decimals],
            &cap.to_le_bytes(),
        ],
    )
}

pub fn token_fee_burn(tx: &Transaction, gross_fee: u64) -> u64 {
    if tx.token.is_none() {
        return 0;
    }
    ((gross_fee as u128) * TOKEN_FEE_BURN_BPS as u128 / 10_000) as u64
}

fn encode_token(token: &Option<TokenOp>) -> Vec<u8> {
    let Some(token) = token else {
        return Vec::new();
    };
    let mut w = W::new();
    match token {
        TokenOp::Issue {
            name,
            symbol,
            decimals,
            cap,
            amount,
            vout,
        } => {
            w.u8(1);
            w.u8(name.len() as u8);
            w.bytes(name.as_bytes());
            w.u8(symbol.len() as u8);
            w.bytes(symbol.as_bytes());
            w.u8(*decimals);
            w.u64(*cap);
            w.u64(*amount);
            w.u32(*vout);
        }
        TokenOp::Transfer { id, outputs } => {
            w.u8(2);
            w.bytes(id);
            w.u32(outputs.len() as u32);
            for (vout, amount) in outputs {
                w.u32(*vout);
                w.u64(*amount);
            }
        }
    }
    w.0
}

fn decode_token(r: &mut R<'_>) -> Result<TokenOp> {
    match r.u8()? {
        1 => {
            let name_len = r.u8()? as usize;
            let name = std::str::from_utf8(r.take(name_len)?)
                .map_err(|_| err("token name is not utf-8"))?
                .to_string();
            let symbol_len = r.u8()? as usize;
            let symbol = std::str::from_utf8(r.take(symbol_len)?)
                .map_err(|_| err("token symbol is not utf-8"))?
                .to_string();
            if !(1..=32).contains(&name.len()) || !(1..=8).contains(&symbol.len()) {
                return Err(err("token name or symbol has the wrong length"));
            }
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ')
                || !symbol.chars().all(|c| c.is_ascii_alphanumeric())
            {
                return Err(err("token name or symbol has an invalid character"));
            }
            let decimals = r.u8()?;
            if decimals > 8 {
                return Err(err("token decimals must be 0 through 8"));
            }
            Ok(TokenOp::Issue {
                name,
                symbol,
                decimals,
                cap: r.u64()?,
                amount: r.u64()?,
                vout: r.u32()?,
            })
        }
        2 => {
            let id: [u8; 32] = r.array()?;
            let n = r.u32()? as usize;
            if n > MAX_OUTPUTS {
                return Err(err("too many token outputs"));
            }
            let mut outputs = Vec::with_capacity(n);
            for _ in 0..n {
                outputs.push((r.u32()?, r.u64()?));
            }
            Ok(TokenOp::Transfer { id, outputs })
        }
        _ => Err(err("unknown token operation")),
    }
}

struct W(Vec<u8>);

impl W {
    fn new() -> Self {
        Self(Vec::new())
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }
}

struct R<'a> {
    buf: &'a [u8],
    i: usize,
}

impl<'a> R<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, i: 0 }
    }
    fn is_empty(&self) -> bool {
        self.i >= self.buf.len()
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.i + n > self.buf.len() {
            return Err(err("unexpected end of bytes"));
        }
        let out = &self.buf[self.i..self.i + n];
        self.i += n;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let b = self.take(N)?;
        b.try_into().map_err(|_| err("short array"))
    }
}
