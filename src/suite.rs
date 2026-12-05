use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use crate::chain::{genesis_block, Chain, ConnectResult};
use crate::crypto::{open_output, verify_spend, WalletKeys};
use crate::fees::split_lamports;
use crate::payouts::{self, plan_payout, split_acquired, Holder};
use crate::hashutil::Hash;
use crate::mempool::Mempool;
use crate::miner::{assemble_on, mine_one, mine_via_rpc};
use crate::node::{spawn, NodeConfig};
use crate::params::{
    format_amount, parse_amount, subsidy, total_subsidy, COIN, COINBASE_MATURITY, INITIAL_SUBSIDY,
    MAX_SUPPLY, TARGET_SPACING, TICKER, WRAPPED_TICKER,
};
use crate::wallet::{create_burn, create_payment, create_vault_deposit, scan_chain, scan_rpc};
use crate::wire::{check_tx_structure, Transaction};

fn tmpdir(label: &str) -> PathBuf {
    let mut rand = [0u8; 8];
    getrandom::fill(&mut rand).unwrap();
    let path = std::env::temp_dir().join(format!(
        "qnta-{label}-{}-{}",
        std::process::id(),
        hex::encode(rand)
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn open_chain(label: &str) -> (PathBuf, Chain) {
    let dir = tmpdir(label);
    let chain = Chain::open(&dir).unwrap();
    (dir, chain)
}

fn mine_n(chain: &mut Chain, wallet: &WalletKeys, n: u64) {
    for _ in 0..n {
        let time = chain.tip_block().header.time + TARGET_SPACING;
        let block = mine_one(chain, wallet, &[], time).unwrap().block;
        chain.connect(block, time).unwrap();
    }
}

#[test]
fn subsidy_matches_bitcoin_schedule_and_stays_under_the_cap() {
    assert_eq!(subsidy(0), 0);
    assert_eq!(subsidy(1), INITIAL_SUBSIDY);
    assert_eq!(subsidy(210_000), INITIAL_SUBSIDY);
    assert_eq!(subsidy(210_001), INITIAL_SUBSIDY / 2);
    assert_eq!(subsidy(420_001), INITIAL_SUBSIDY / 4);
    let total = total_subsidy();
    assert_eq!(total, 2_099_999_997_690_000);
    assert!(total <= MAX_SUPPLY);
    assert!(MAX_SUPPLY - total < COIN);
    assert_eq!(TICKER, "QNTA");
    assert_eq!(WRAPPED_TICKER, "wQNTA");
}

#[test]
fn amount_parser_uses_eight_decimals() {
    assert_eq!(parse_amount("1").unwrap(), COIN);
    assert_eq!(parse_amount("0.00000001").unwrap(), 1);
    assert_eq!(parse_amount("50").unwrap(), 50 * COIN);
    assert!(parse_amount("0.000000001").is_err());
    assert_eq!(format_amount(COIN + 500_000), "1.005");
}

#[test]
fn ml_dsa_signatures_verify_and_reject_tampering() {
    crate::crypto::assert_library_sizes().unwrap();
    let keys = WalletKeys::generate();
    let message = b"quantara-sighash";
    let sig = keys.sign(message).unwrap();
    verify_spend(keys.spend_pk(), message, &sig).unwrap();
    let mut bad = sig.clone();
    bad[20] ^= 0x01;
    assert!(verify_spend(keys.spend_pk(), message, &bad).is_err());
    assert!(verify_spend(keys.spend_pk(), b"other", &sig).is_err());
    let other = WalletKeys::generate();
    assert!(verify_spend(other.spend_pk(), message, &sig).is_err());
}

#[test]
fn stealth_output_opens_for_the_recipient_only() {
    let alice = WalletKeys::generate();
    let bob = WalletKeys::generate();
    let inputs = [3u8; 32];
    let sealed = crate::crypto::seal_output(&inputs, 0, 5 * COIN, &bob.address_keys(), "hello bob").unwrap();
    let opened = open_output(&bob, &inputs, 0, 5 * COIN, &sealed)
        .unwrap()
        .expect("bob detects the payment");
    assert_eq!(opened.memo, "hello bob");
    assert!(open_output(&alice, &inputs, 0, 5 * COIN, &sealed)
        .unwrap()
        .is_none());
    let encoded = hex::encode(&sealed.kem_ct);
    assert!(!encoded.contains(&hex::encode(bob.spend_pk())));
    assert!(!encoded.contains(&hex::encode(&bob.address_keys().view_ek)));
}

#[test]
fn genesis_has_no_premine_and_mining_pays_the_subsidy() {
    let genesis = genesis_block();
    assert!(genesis.txs[0].outputs.is_empty());
    let (_dir, mut chain) = open_chain("mine");
    assert_eq!(chain.height(), 0);
    assert_eq!(chain.supply().minted, 0);
    let miner = WalletKeys::generate();
    mine_n(&mut chain, &miner, 1);
    let supply = chain.supply();
    assert_eq!(supply.minted, INITIAL_SUBSIDY);
    assert_eq!(supply.burned, 0);
    assert_eq!(supply.circulating, INITIAL_SUBSIDY);
    let scan = scan_chain(&miner, &chain).unwrap();
    assert_eq!(scan.outputs.len(), 1);
    assert_eq!(scan.outputs[0].value, INITIAL_SUBSIDY);
}

#[test]
fn chain_rejects_double_spends_and_oversize_coinbase() {
    let (_dir, mut chain) = open_chain("double");
    let alice = WalletKeys::generate();
    let bob = WalletKeys::generate();
    mine_n(&mut chain, &alice, COINBASE_MATURITY);
    let scan = scan_chain(&alice, &chain).unwrap();
    let first = create_payment(&alice, &scan, &bob.paycode(), COIN, "one").unwrap();
    let second = create_payment(&alice, &scan, &bob.paycode(), COIN, "two").unwrap();
    let mut pool = Mempool::new();
    pool.insert(&chain, first.clone()).unwrap();
    assert!(pool.insert(&chain, second.clone()).is_err());

    let time = chain.tip_block().header.time + TARGET_SPACING;
    let both = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[first.clone(), second.clone()],
        chain.next_subsidy(),
        time,
    )
    .unwrap()
    .block;
    assert!(chain.connect(both, time).is_err());

    let ok = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[first.clone()],
        chain.next_subsidy() + chain.tx_fee(&first).unwrap(),
        time,
    )
    .unwrap()
    .block;
    chain.connect(ok, time).unwrap();
    assert!(chain.check_tx_contextual(&second, chain.height() + 1).is_err());

    let too_much = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[],
        chain.next_subsidy() + 1,
        time + TARGET_SPACING,
    )
    .unwrap()
    .block;
    assert!(chain.connect(too_much, time + TARGET_SPACING).is_err());
}

#[test]
fn longer_chain_reorgs_and_restores_the_spent_coin() {
    let (_dir, mut chain) = open_chain("reorg");
    let alice = WalletKeys::generate();
    let bob = WalletKeys::generate();
    mine_n(&mut chain, &alice, COINBASE_MATURITY);
    let parent = chain.tip_hash();
    let parent_time = chain.tip_block().header.time;
    let scan = scan_chain(&alice, &chain).unwrap();
    let spend = create_payment(&alice, &scan, &bob.paycode(), COIN, "reorg").unwrap();
    let spent_outpoint = spend.inputs[0].prev;
    let time_a = parent_time + TARGET_SPACING;
    let block_a = assemble_on(
        &chain,
        parent,
        &alice,
        &[spend],
        chain.next_subsidy() + COIN, // wrong if fee isn't COIN... fee is 0, coinbase should be subsidy only
        time_a,
    );
    // fee is 0, so coinbase must be exactly the subsidy for the value we pass to be valid.
    // The call above uses subsidy+COIN which overpays. Build the valid block instead.
    let _ = block_a;
    let subsidy = chain.next_subsidy();
    let block_a = assemble_on(&chain, parent, &alice, &[create_payment(&alice, &scan, &bob.paycode(), COIN, "reorg").unwrap()], subsidy, time_a)
        .unwrap()
        .block;
    // recreate spend from same scan so the outpoint matches; create_payment is deterministic in coin selection but rho in change is random.
    // The first create_payment and the second spend different randomness in outputs, but the same input.
    chain.connect(block_a, time_a).unwrap();
    assert!(chain.utxo(&spent_outpoint).is_none());

    let time_b = parent_time + TARGET_SPACING;
    let block_b = assemble_on(&chain, parent, &alice, &[], subsidy, time_b)
        .unwrap()
        .block;
    assert!(matches!(
        chain.connect(block_b.clone(), time_b).unwrap(),
        ConnectResult::Side { .. }
    ));
    let time_c = time_b + TARGET_SPACING;
    let parent_b = block_b.hash();
    let subsidy_c = crate::params::subsidy(chain.height_of(parent_b).unwrap() + 1);
    let block_c = assemble_on(&chain, parent_b, &alice, &[], subsidy_c, time_c)
        .unwrap()
        .block;
    assert!(matches!(
        chain.connect(block_c, time_c).unwrap(),
        ConnectResult::Reorg { .. }
    ));
    assert!(chain.utxo(&spent_outpoint).is_some());
    let scan = scan_chain(&alice, &chain).unwrap();
    assert!(scan.outputs.iter().any(|o| o.outpoint == spent_outpoint && !o.spent));
}

#[test]
fn burn_output_is_unspendable_and_lowers_circulating_supply() {
    let (_dir, mut chain) = open_chain("burn");
    let alice = WalletKeys::generate();
    mine_n(&mut chain, &alice, COINBASE_MATURITY);
    let before = chain.supply();
    let scan = scan_chain(&alice, &chain).unwrap();
    let burn = create_burn(&alice, &scan, COIN).unwrap();
    check_tx_structure(&burn, false).unwrap();
    assert!(burn.outputs.iter().any(|o| o.is_burn() && o.value() == COIN));
    let time = chain.tip_block().header.time + TARGET_SPACING;
    let block = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[burn],
        chain.next_subsidy(),
        time,
    )
    .unwrap()
    .block;
    chain.connect(block, time).unwrap();
    let after = chain.supply();
    assert_eq!(after.burned, COIN);
    assert_eq!(after.minted, before.minted + chain_subsidy_of_last(&chain));
    assert_eq!(after.circulating + after.burned, after.minted);
    assert!(after.circulating < after.minted);
    assert!(after.minted <= MAX_SUPPLY);
}

#[test]
fn reward_vault_drip_pays_the_miner_without_minting() {
    let (_dir, mut chain) = open_chain("vault");
    let alice = WalletKeys::generate();
    mine_n(&mut chain, &alice, COINBASE_MATURITY + 1);
    let before = chain.supply();
    assert_eq!(before.vault, 0);
    let scan = scan_chain(&alice, &chain).unwrap();
    let deposit = 10 * COIN;
    let tx = create_vault_deposit(&alice, &scan, deposit).unwrap();
    let time = chain.tip_block().header.time + TARGET_SPACING;
    let block = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[tx],
        chain.next_subsidy(),
        time,
    )
    .unwrap()
    .block;
    chain.connect(block, time).unwrap();
    let mid = chain.supply();
    assert_eq!(mid.vault, deposit);
    assert_eq!(mid.minted, before.minted + subsidy(chain.height()));
    assert_eq!(mid.circulating + mid.burned + mid.vault, mid.minted);
    let drip = crate::params::vault_drip(deposit);
    assert!(drip > 0);
    let minted_before_drip = mid.minted;
    mine_n(&mut chain, &alice, 1);
    let after = chain.supply();
    assert_eq!(after.minted, minted_before_drip + subsidy(chain.height()));
    assert_eq!(after.vault, deposit - drip);
    assert_eq!(after.circulating + after.burned + after.vault, after.minted);
    assert!(after.minted <= MAX_SUPPLY);
    let time2 = chain.tip_block().header.time + TARGET_SPACING;
    let too_much = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[],
        chain.next_subsidy() + chain.vault_drip() + 1,
        time2,
    )
    .unwrap()
    .block;
    assert!(chain.connect(too_much, time2).is_err());
    assert_eq!(chain.supply().vault, after.vault);
    assert_eq!(chain.supply().minted, after.minted);
}

fn chain_subsidy_of_last(chain: &Chain) -> u64 {
    subsidy(chain.height())
}

#[test]
fn two_nodes_sync_and_deliver_a_stealth_payment() {
    let miner = WalletKeys::generate();
    let bob = WalletKeys::generate();
    let n1 = spawn(NodeConfig {
        datadir: tmpdir("n1"),
        listen: "127.0.0.1:0".parse().unwrap(),
        rpc: "127.0.0.1:0".parse().unwrap(),
        peers: vec![],
    })
    .unwrap();
    thread::sleep(Duration::from_millis(200));
    let n2 = spawn(NodeConfig {
        datadir: tmpdir("n2"),
        listen: "127.0.0.1:0".parse().unwrap(),
        rpc: "127.0.0.1:0".parse().unwrap(),
        peers: vec![n1.p2p],
    })
    .unwrap();
    let rpc1 = format!("http://{}", n1.rpc);
    let rpc2 = format!("http://{}", n2.rpc);
    wait_peers(&rpc2, 1);
    mine_via_rpc(&rpc1, &miner, 12).unwrap();
    wait_height(&rpc2, 12);
    let scan = scan_rpc(&miner, &rpc1).unwrap();
    let tx = create_payment(&miner, &scan, &bob.paycode(), 2 * COIN, "for bob").unwrap();
    let txid = crate::wallet::submit_tx(&rpc1, &tx).unwrap();
    mine_via_rpc(&rpc1, &miner, 1).unwrap();
    wait_height(&rpc2, 13);
    let bob_scan = scan_rpc(&bob, &rpc2).unwrap();
    let payment = bob_scan
        .outputs
        .iter()
        .find(|o| o.memo == "for bob")
        .expect("recipient detects the stealth payment");
    assert_eq!(payment.value, 2 * COIN);
    assert!(!payment.spent);
    assert_eq!(payment.outpoint.txid, txid);
    let stranger = WalletKeys::generate();
    let stranger_scan = scan_rpc(&stranger, &rpc2).unwrap();
    assert!(stranger_scan.outputs.iter().all(|o| o.memo != "for bob"));
}

#[test]
fn native_token_issue_transfer_and_fee_burn() {
    use crate::params::{TOKEN_FEE_BURN_BPS, TX_VERSION_TOKEN};
    use crate::wallet::create_token_tx;
    use crate::wire::{token_id, TokenOp};

    let (_dir, mut chain) = open_chain("token");
    let alice = WalletKeys::generate();
    let bob = WalletKeys::generate();
    mine_n(&mut chain, &alice, COINBASE_MATURITY);
    let before = chain.supply();
    let scan = scan_chain(&alice, &chain).unwrap();
    let fee = 10_000u64;
    let kept = COIN;
    let cap = 1_000_000u64;
    let issue = TokenOp::Issue {
        name: "Example".into(),
        symbol: "EX".into(),
        decimals: 0,
        cap,
        amount: 100,
        vout: 0,
    };
    let tx = create_token_tx(&alice, &scan, kept, fee, None, issue, |ih, total| {
        let mut outputs = vec![crate::wallet::pay_to(&alice.address_keys(), ih, 0, kept, "")?];
        let change = total - kept - fee;
        if change > 0 {
            outputs.push(crate::wallet::pay_to(&alice.address_keys(), ih, 1, change, "")?);
        }
        Ok(outputs)
    })
    .unwrap();
    assert_eq!(tx.version, TX_VERSION_TOKEN);
    let burn = fee * TOKEN_FEE_BURN_BPS as u64 / 10_000;
    let miner = fee - burn;
    assert_eq!(chain.tx_fee(&tx).unwrap(), miner);
    let time = chain.tip_block().header.time + TARGET_SPACING;
    let block = assemble_on(
        &chain,
        chain.tip_hash(),
        &alice,
        &[tx.clone()],
        chain.next_subsidy() + miner,
        time,
    )
    .unwrap()
    .block;
    chain.connect(block, time).unwrap();
    let id = token_id(alice.spend_pk(), "Example", "EX", 0, cap);
    let meta = chain.token(&id).unwrap();
    assert_eq!(meta.issued, 100);
    assert_eq!(meta.cap, cap);
    let holder = chain
        .utxo(&crate::wire::OutPoint { txid: tx.txid(), vout: 0 })
        .expect("token output");
    assert_eq!(holder.tokens[0].amount, 100);
    let after = chain.supply();
    assert_eq!(after.minted, before.minted + subsidy(chain.height()));
    assert_eq!(after.burned, before.burned + burn);
    assert_eq!(after.circulating + after.burned, after.minted);
    assert!(after.minted <= crate::params::MAX_SUPPLY);

    let scan = scan_chain(&alice, &chain).unwrap();
    let transfer = create_token_tx(
        &alice,
        &scan,
        COIN,
        0,
        Some(crate::wire::OutPoint { txid: tx.txid(), vout: 0 }),
        TokenOp::Transfer {
            id,
            outputs: vec![(0, 40), (1, 60)],
        },
        |ih, total| {
            Ok(vec![
                crate::wallet::pay_to(&bob.address_keys(), ih, 0, COIN / 2, "")?,
                crate::wallet::pay_to(&alice.address_keys(), ih, 1, total - COIN / 2, "")?,
            ])
        },
    )
    .unwrap();
    let time = chain.tip_block().header.time + TARGET_SPACING;
    let block = assemble_on(&chain, chain.tip_hash(), &alice, &[transfer.clone()], chain.next_subsidy(), time)
        .unwrap()
        .block;
    chain.connect(block, time).unwrap();
    assert_eq!(
        chain.utxo(&crate::wire::OutPoint { txid: transfer.txid(), vout: 0 }).unwrap().tokens[0].amount,
        40
    );
    assert_eq!(
        chain.utxo(&crate::wire::OutPoint { txid: transfer.txid(), vout: 1 }).unwrap().tokens[0].amount,
        60
    );
    assert_eq!(chain.token(&id).unwrap().issued, 100);

    let scan = scan_chain(&alice, &chain).unwrap();
    let too_much = create_token_tx(
        &alice,
        &scan,
        COIN / 2,
        0,
        Some(crate::wire::OutPoint { txid: transfer.txid(), vout: 1 }),
        TokenOp::Transfer {
            id,
            outputs: vec![(0, 1000)],
        },
        |ih, _| Ok(vec![crate::wallet::pay_to(&bob.address_keys(), ih, 0, COIN / 2, "")?]),
    )
    .unwrap();
    assert!(chain.check_tx_contextual(&too_much, chain.height() + 1).is_err());
}

#[test]
fn fee_split_keeps_the_owner_sol_cut_and_splits_bought_wqnta() {
    let split = split_lamports(1_000_000_000, 8_000).unwrap();
    assert_eq!(split.burn_lamports, 800_000_000);
    assert_eq!(split.owner_lamports, 200_000_000);
    let (distribute, burn) = split_acquired(split.burn_lamports, 5_000).unwrap();
    assert_eq!(distribute, 400_000_000);
    assert_eq!(burn, 400_000_000);
    let odd = split_lamports(10_001, 8_000).unwrap();
    assert_eq!(odd.burn_lamports + odd.owner_lamports, 10_001);
    assert!(!include_str!("fees.rs").contains("SAFECOIN"));
    assert!(!include_str!("payouts.rs").contains("SAFECOIN"));
    let cargo = include_str!("../Cargo.toml");
    // Quantara consensus does not use ECDSA. ed25519-dalek is only the Solana
    // memo signer in the anchor service, which is not a Quantara address.
    for banned in ["secp256k1", "k256", "p256", "ecdsa"] {
        assert!(!cargo.contains(banned), "{banned} must not be a dependency");
    }
}

#[test]
fn holder_payout_is_pro_rata_excludes_wallets_and_resumes() {
    let holders = vec![
        Holder { owner: "alice".into(), amount: 50 },
        Holder { owner: "bob".into(), amount: 50 },
        Holder { owner: "pool".into(), amount: 900 },
        Holder { owner: "dust".into(), amount: 1 },
    ];
    let mut exclude = std::collections::BTreeSet::new();
    exclude.insert("pool".into());
    let plan = plan_payout("Mint", 10, &holders, 1_000, 5_000, 2, 8, &exclude).unwrap();
    assert_eq!(plan.eligible_supply, 100);
    assert_eq!(plan.distribute_amount, 500);
    assert_eq!(plan.burn_amount, 500);
    assert_eq!(plan.transfers.len(), 2);
    assert_eq!(plan.transfers[0].amount, 250);
    assert_eq!(plan.transfers[1].amount, 250);
    assert!(plan.excluded.iter().any(|o| o == "pool"));
    assert_eq!(plan.below_min, 1);

    let odd = vec![
        Holder { owner: "a".into(), amount: 1 },
        Holder { owner: "b".into(), amount: 1 },
        Holder { owner: "c".into(), amount: 1 },
    ];
    let odd_plan = plan_payout("Mint", 10, &odd, 10, 10_000, 1, 2, &std::collections::BTreeSet::new()).unwrap();
    let paid: u64 = odd_plan.transfers.iter().map(|t| t.amount).sum();
    assert_eq!(paid, 9);
    assert_eq!(odd_plan.rounding_dust, 1);
    assert_eq!(odd_plan.burn_amount, 1);
    assert_eq!(odd_plan.transfers[0].batch, 0);
    assert_eq!(odd_plan.transfers[2].batch, 1);

    let empty = plan_payout("Mint", 1, &[], 80, 5_000, 1, 8, &std::collections::BTreeSet::new()).unwrap();
    assert!(empty.transfers.is_empty());
    assert_eq!(empty.burn_amount, 80);

    let dir = tmpdir("payout");
    let state = dir.join("state.json");
    let sig = "5".repeat(87).replace('5', "2");
    // 87 chars of a base58 digit is a shape check, not a real transaction.
    assert!(payouts::solana_tx_link(&sig, "https://api.devnet.solana.com").unwrap().contains("cluster=devnet"));
    payouts::mark_submitted(&state, &odd_plan.snapshot_id, "a", &sig).unwrap();
    let done = payouts::load_done(&state).unwrap();
    let pending = payouts::pending(&odd_plan, &done);
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|t| t.owner != "a"));
    assert!(payouts::mark_submitted(&state, &odd_plan.snapshot_id, "b", "not-a-signature").is_err());

    let raw = br#"{"mint":"Mint","slot":10,"holders":[{"owner":"alice","amount":"50"},{"owner":"bob","amount":50}]}"#;
    let (mint, slot, parsed) = payouts::parse_snapshot(raw).unwrap();
    assert_eq!(mint, "Mint");
    assert_eq!(slot, 10);
    assert_eq!(parsed.len(), 2);
    assert!(payouts::parse_snapshot(br#"{"mint":"Mint","holders":[{"owner":"alice","amount":1},{"owner":"alice","amount":2}]}"#).is_err());
}

fn wait_height(rpc: &str, height: u64) {
    for _ in 0..50 {
        if status_height(rpc) >= height {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for height {height} on {rpc}");
}

fn wait_peers(rpc: &str, peers: u64) {
    for _ in 0..50 {
        if status_peers(rpc) >= peers {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {peers} peers on {rpc}");
}

fn status_height(rpc: &str) -> u64 {
    let (_code, body) = crate::http::request("GET", &format!("{rpc}/status"), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    v["height"].as_u64().unwrap()
}

fn status_peers(rpc: &str) -> u64 {
    let (_code, body) = crate::http::request("GET", &format!("{rpc}/status"), None).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    v["peers"].as_u64().unwrap()
}

fn _tx_unused(tx: Transaction) -> Hash {
    tx.txid()
}

#[test]
fn reopening_a_datadir_keeps_every_block() {
    let wallet = WalletKeys::generate();
    let (dir, mut chain) = open_chain("reopen");
    mine_n(&mut chain, &wallet, 5);
    let tip = chain.tip_hash();
    drop(chain);
    let again = Chain::open(&dir).unwrap();
    assert_eq!(again.height(), 5);
    assert_eq!(again.tip_hash(), tip);
    drop(again);
    let third = Chain::open(&dir).unwrap();
    assert_eq!(third.height(), 5);
}
