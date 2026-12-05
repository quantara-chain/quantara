//! Consensus parameters. These are the chain. Changing them is a hard fork.

/// Chain name. The unit ticker is [`TICKER`].
pub const CHAIN_NAME: &str = "Quantara";

/// Unit ticker. One QNTA = 100_000_000 base units.
pub const TICKER: &str = "QNTA";

/// Name of the wrapped Solana token. Issuance of wQNTA is not part of consensus.
pub const WRAPPED_TICKER: &str = "wQNTA";

/// Human-readable address prefix. Payload is version, ML-KEM key, ML-DSA key, checksum.
pub const ADDRESS_PREFIX: &str = "qnta1";

/// Base units in one QNTA. Eight decimal places, same as Bitcoin.
pub const COIN: u64 = 100_000_000;

/// Maximum number of base units that will ever be issued.
pub const MAX_SUPPLY: u64 = 21_000_000 * COIN;

/// Subsidy of the first payable era, in base units.
pub const INITIAL_SUBSIDY: u64 = 50 * COIN;

/// Blocks between subsidy halvings. Bitcoin's interval.
pub const HALVING_INTERVAL: u64 = 210_000;

/// Desired seconds between blocks. Shorter than Bitcoin so a devnet is usable.
pub const TARGET_SPACING: u64 = 60;

/// Blocks between difficulty retargets. Short so the rule is exercisable.
pub const DIFFICULTY_INTERVAL: u64 = 20;

/// Compact difficulty of the easiest allowed target (Bitcoin regtest `0x207fffff`).
/// About one bit of work: a CPU finds a block immediately.
pub const POW_LIMIT_BITS: u32 = 0x207f_ffff;

/// Coinbase outputs are spendable only after this many additional blocks.
pub const COINBASE_MATURITY: u64 = 10;

/// Genesis timestamp (2023-11-14 UTC). Later blocks must be strictly newer than median time.
pub const GENESIS_TIME: u64 = 1_700_000_000;

pub const GENESIS_MESSAGE: &[u8] = b"Quantara genesis: post-quantum private money, no premine";

pub const MAX_BLOCK_BYTES: usize = 4_000_000;
pub const MAX_TXS_PER_BLOCK: usize = 2_000;
pub const MAX_INPUTS: usize = 64;
pub const MAX_OUTPUTS: usize = 64;
pub const MAX_MEMO_BYTES: usize = 256;
pub const MAX_COINBASE_SCRIPT: usize = 128;
pub const MIN_COINBASE_SCRIPT: usize = 8;
pub const MAX_FUTURE_SECS: u64 = 2 * 60 * 60;
pub const MEDIAN_TIMESPAN: usize = 11;

pub const TX_VERSION: u32 = 1;
/// Token-bearing transactions. A fixed share of their QNTA fee is burned.
pub const TX_VERSION_TOKEN: u32 = 2;
/// 20% of the QNTA fee on a token transaction is destroyed. The miner gets the rest.
pub const TOKEN_FEE_BURN_BPS: u32 = 2_000;

/// Fraction of the miner-reward vault paid to the miner of this block.
/// 10 basis points is 0.10% of the vault. The coins are already minted.
pub const VAULT_DRIP_BPS: u32 = 10;

/// Drip from the reward vault. Zero when the vault is smaller than one drip unit.
pub fn vault_drip(balance: u64) -> u64 {
    ((balance as u128) * VAULT_DRIP_BPS as u128 / 10_000) as u64
}
pub const BLOCK_VERSION: u32 = 1;
pub const PROTOCOL_VERSION: u32 = 1;

/// NIST ML-DSA-65 public key (FIPS 204).
pub const SPEND_PK_LEN: usize = 1952;
/// NIST ML-DSA-65 signature.
pub const SIG_LEN: usize = 3309;
/// NIST ML-KEM-768 encapsulation key (FIPS 203).
pub const KEM_EK_LEN: usize = 1184;
/// NIST ML-KEM-768 ciphertext.
pub const KEM_CT_LEN: usize = 1088;
pub const RHO_LEN: usize = 32;
pub const COMMIT_LEN: usize = 32;
pub const VIEW_SEED_LEN: usize = 64;
pub const SPEND_SEED_LEN: usize = 32;
pub const MASTER_SEED_LEN: usize = 32;

pub const SPEND_WITNESS_LEN: usize = SPEND_PK_LEN + RHO_LEN + SIG_LEN;

/// Address payload version byte.
pub const ADDRESS_VERSION: u8 = 1;

/// Subsidy for `height`, in base units.
///
/// Height 0 is the genesis block and pays nothing (no premine). Heights
/// 1..=210_000 pay 50 QNTA, then the subsidy halves every 210_000 blocks.
/// Integer division makes the total strictly less than 21_000_000 QNTA.
pub fn subsidy(height: u64) -> u64 {
    if height == 0 {
        return 0;
    }
    let era = (height - 1) / HALVING_INTERVAL;
    if era >= 64 {
        return 0;
    }
    INITIAL_SUBSIDY >> era
}

/// Exact total of every subsidy the schedule will ever pay.
/// Computed once by summing eras; pinned by tests.
pub fn total_subsidy() -> u64 {
    let mut total: u64 = 0;
    let mut era: u32 = 0;
    loop {
        let sub = INITIAL_SUBSIDY >> era;
        if sub == 0 {
            break;
        }
        total = total.saturating_add(sub.saturating_mul(HALVING_INTERVAL));
        era += 1;
        if era > 64 {
            break;
        }
    }
    total
}

pub fn format_amount(value: u64) -> String {
    let whole = value / COIN;
    let frac = value % COIN;
    if frac == 0 {
        return format!("{whole}");
    }
    let mut s = format!("{whole}.{frac:08}");
    while s.ends_with('0') {
        s.pop();
    }
    s
}

pub fn parse_amount(input: &str) -> crate::error::Result<u64> {
    let input = input.trim();
    if input.is_empty() || input.starts_with('-') || input.starts_with('+') {
        return Err(crate::error::err("amount must be a positive decimal"));
    }
    let (whole, frac) = match input.split_once('.') {
        Some((w, f)) => (w, f),
        None => (input, ""),
    };
    if whole.is_empty() && frac.is_empty() {
        return Err(crate::error::err("amount is empty"));
    }
    if !whole.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) {
        return Err(crate::error::err(format!(
            "amount must be a decimal number of {TICKER}"
        )));
    }
    if frac.len() > 8 {
        return Err(crate::error::err(format!(
            "{TICKER} amounts have at most 8 decimal places"
        )));
    }
    let whole_units: u64 = if whole.is_empty() {
        0
    } else {
        whole
            .parse()
            .map_err(|_| crate::error::err("amount is too large"))?
    };
    let mut frac_units: u64 = if frac.is_empty() {
        0
    } else {
        frac.parse().map_err(|_| crate::error::err("bad fractional amount"))?
    };
    for _ in frac.len()..8 {
        frac_units = frac_units.saturating_mul(10);
    }
    let base = whole_units
        .checked_mul(COIN)
        .and_then(|v| v.checked_add(frac_units))
        .ok_or_else(|| crate::error::err("amount overflows"))?;
    if base == 0 {
        return Err(crate::error::err(format!(
            "amount must be at least 0.00000001 {TICKER}"
        )));
    }
    Ok(base)
}
