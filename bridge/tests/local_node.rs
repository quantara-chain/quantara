//! Relayer against a local Quantara node. Solana is mocked. No keys are read
//! from the environment and nothing is sent to a Solana cluster.

use std::time::Duration;

use quantara::crypto::WalletKeys;
use quantara::miner::mine_via_rpc;
use quantara::node::{spawn, NodeConfig};
use quantara::params::{COIN, COINBASE_MATURITY};
use quantara::wallet::{create_payment, publish_paycode, resolve_paycode, save_wallet, scan_rpc, submit_tx};
use qnta_relayer::{process, MockSolana, Policy, Store, MINT_AUTHORITY};

#[test]
fn lock_mints_once_and_burn_releases_once() {
    let dir = std::env::temp_dir().join(format!("qnta-bridge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let handle = spawn(NodeConfig {
        datadir: dir.join("node"),
        listen: "127.0.0.1:0".parse().unwrap(),
        rpc: "127.0.0.1:0".parse().unwrap(),
        peers: Vec::new(),
    })
    .unwrap();
    let rpc = format!("http://{}", handle.rpc);
    let user = WalletKeys::generate();
    let bridge = WalletKeys::generate();
    save_wallet(&dir.join("bridge.wallet"), "bridge", &bridge).unwrap();
    publish_paycode(&rpc, &bridge.paycode()).unwrap();
    publish_paycode(&rpc, &user.paycode()).unwrap();
    mine_via_rpc(&rpc, &user, (COINBASE_MATURITY + 1) as u32).unwrap();

    let scan = scan_rpc(&user, &rpc).unwrap();
    let tx = create_payment(&user, &scan, &bridge.paycode(), COIN, MINT_AUTHORITY).unwrap();
    let lock_txid = submit_tx(&rpc, &tx).unwrap();
    mine_via_rpc(&rpc, &user, 7).unwrap();

    let vault_scan = scan_rpc(&bridge, &rpc).unwrap();
    assert!(vault_scan.outputs.iter().any(|o| !o.spent && o.memo == MINT_AUTHORITY));
    let mut mock = MockSolana::default();
    let mut store = Store::default();
    let policy = Policy {
        confirmations: 6,
        dry_run: false,
        ..Policy::default()
    };
    let report = process(&vault_scan, &mut mock, &mut store, &policy, |_, _| unreachable!()).unwrap();
    assert_eq!(report.minted.len(), 1);
    assert_eq!(mock.supply, COIN);
    assert_eq!(mock.mints[0].2, lock_txid.to_hex());
    let again = process(&vault_scan, &mut mock, &mut store, &policy, |_, _| unreachable!()).unwrap();
    assert!(again.minted.is_empty());
    assert_eq!(mock.mints.len(), 1);

    mock.burns.push(qnta_relayer::Burn {
        signature: "burn-sig".into(),
        amount: COIN,
        memo: user.address(),
    });
    let mut paid = 0u32;
    let report = process(&vault_scan, &mut mock, &mut store, &policy, |dest, amount| {
        paid += 1;
        assert_eq!(dest, user.address());
        assert_eq!(amount, COIN);
        let paycode = resolve_paycode(&rpc, dest).unwrap();
        let scan = scan_rpc(&bridge, &rpc).unwrap();
        let tx = create_payment(&bridge, &scan, &paycode, amount, "bridge release").unwrap();
        Ok(submit_tx(&rpc, &tx).unwrap().to_hex())
    })
    .unwrap();
    assert_eq!(paid, 1);
    assert_eq!(report.released, vec!["burn-sig".to_string()]);
    mine_via_rpc(&rpc, &user, 1).unwrap();
    let user_scan = scan_rpc(&user, &rpc).unwrap();
    assert!(user_scan.outputs.iter().any(|o| o.memo == "bridge release" && o.value == COIN));
    paid = 0;
    process(&vault_scan, &mut mock, &mut store, &policy, |_, _| {
        paid += 1;
        Ok("nope".into())
    })
    .unwrap();
    assert_eq!(paid, 0);
    thread_yield();
}

fn thread_yield() {
    std::thread::sleep(Duration::from_millis(10));
}
