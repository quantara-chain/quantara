# Quantara ($QNTA)

<p align="left">
  <img src="assets/brand/quantara-logo-navy.png" alt="Quantara" width="96" height="96">
</p>

The logo is the blue shield and white Q on a navy square: `assets/brand/quantara-logo-navy.png`. Wallet, explorer, favicon, and share cards all use that file.

wQNTA metadata is `metadata/wqnta.json`. The pump.fun listing notes are `metadata/pump-qnta.json`. Both point at that same shield. The pump.fun token is the Solana memecoin; wQNTA is the bridged native coin.

Quantara is a from-scratch proof-of-work chain. Issuance follows Bitcoin: at most 21,000,000 QNTA, 8 decimal places, coinbase-only, halving every 210,000 blocks. Ownership uses NIST post-quantum signatures (ML-DSA-65) and stealth payments use ML-KEM-768. There is no ECDSA and no secp256k1.

The unit is **QNTA**. **wQNTA** is the name reserved for the bridged Solana token (native QNTA locked, then wrapped). The **Quantara pump.fun token** is a separate Solana memecoin that shares the brand and the $QNTA ticker. It is not wQNTA and it is not this chain. Creator-fee handling is `qnta-fees` (dry-run by default).

## What is private, and what is not

Unspent outputs do not contain the recipient's public keys. The sender encapsulates a fresh 32-byte blinding value `rho` to the recipient's ML-KEM-768 view key and publishes only

`spend_commit = SHA3-256(spend_public_key || rho)`.

The recipient scans every output, decapsulates, and checks the commitment. A wallet that does not hold the view key cannot tell those outputs apart from random ciphertexts. ML-KEM's implicit rejection plus the AEAD tag is what makes a scan miss, not an error code.

The sender cannot take the payment back. ML-DSA has no elliptic-curve key offset, so a one-time key derived only from the KEM secret would be known to the sender too. The long-term spend key stays in the recipient's wallet. The sender can build the commitment because the spend public key is in the address, and cannot sign it.

Limits, stated directly:

- Amounts are public. Conservation is checked in cleartext. Lattice range proofs are not in this code.
- When a coin is spent, the spend public key and `rho` are revealed. Later spends from the same wallet are linkable to each other. Other unspent outputs stay unlinkable, because linking them needs their secret `rho`.
- The transaction graph is public. There is no ring signature and no hidden sender set.
- Memos are encrypted to the recipient. The chain amount is also bound into the AEAD so a modified amount does not decrypt as a different payment.
- Hashes are SHA3-256 and BLAKE3-256. A quantum attacker gets Grover's quadratic speedup, about 128-bit preimage security, not 256-bit. Proof of work has no exponential quantum break the way ECDSA does; difficulty adjusts to hashrate, including a faster quantum miner.
- ML-DSA-65 and ML-KEM-768 are NIST Category 3 (RustCrypto `ml-dsa` 0.1.2 and `ml-kem` 0.3.4). Those crates are unaudited upstream. This node is a working implementation, not a production monetary network.

## Supply

| Heights | Subsidy |
| --- | ---: |
| 0 (genesis) | 0 (no spendable output, no premine) |
| 1 – 210,000 | 50 QNTA |
| 210,001 – 420,000 | 25 QNTA |
| 420,001 – 630,000 | 12.5 QNTA |
| later eras | halves every 210,000 blocks |

Base unit: 1 QNTA = 100,000,000 units. Integer halving pays **20,999,999.9769 QNTA** in total, which is under the 21,000,000 cap. A burn output is never inserted into the UTXO set. A reward-vault output is not a mint either: it parks coins that were already issued, and each block may pay the miner 0.10% of that balance (`VAULT_DRIP_BPS`). `GET /supply` checks `circulating + burned + vault == minted` and `minted <= cap`.

Blocks are targeted at 60 seconds. Difficulty retargets every 20 blocks, clamped to a factor of four. The devnet ceiling is Bitcoin regtest `0x207fffff` (about one bit of work) so a CPU finds a block immediately. Coinbase outputs mature after 10 blocks.

## Build and run

Rust 1.87 or newer (the toolchain file selects stable).

```bash
cargo test
cargo build --bins
./scripts/devnet.sh
```

The devnet script starts two nodes, mines 12 blocks, sends 2 QNTA to a second wallet with an encrypted memo, and scans that payment from the second node.

Manual session:

```bash
cargo build --bins
./target/debug/qnta-wallet create --out miner.wallet --label miner
./target/debug/qnta-wallet create --out bob.wallet --label bob
./target/debug/qnta-wallet address --wallet bob.wallet

./target/debug/qntad --datadir data1 --listen 127.0.0.1:18444 --rpc 127.0.0.1:18445
./target/debug/qntad --datadir data2 --listen 127.0.0.1:18446 --rpc 127.0.0.1:18447 --peer 127.0.0.1:18444

./target/debug/qnta-miner --rpc http://127.0.0.1:18445 --wallet miner.wallet --blocks 12
./target/debug/qnta-wallet send --wallet miner.wallet --rpc http://127.0.0.1:18445 \
  --to "$(./target/debug/qnta-wallet paycode --wallet bob.wallet)" --amount 2 --memo "hello"
./target/debug/qnta-miner --rpc http://127.0.0.1:18445 --wallet miner.wallet --blocks 1
./target/debug/qnta-wallet scan --wallet bob.wallet --rpc http://127.0.0.1:18447
```

Wallet files hold the 32-byte seed in the clear, mode `0600` on Unix. Anyone with the file can spend.

Burn 1 QNTA permanently:

```bash
./target/debug/qnta-wallet burn --wallet miner.wallet --rpc http://127.0.0.1:18445 --amount 1
```

Then mine one more block so the burn is confirmed. `GET /supply` shows `burned` increased and `circulating` decreased.

## Fees, the bridge, and native tokens

The Quantara pump.fun token and wQNTA are different assets that share the shield logo. Trading fees on the pump.fun token are claimed in SOL. They do not increase the 21,000,000 QNTA cap. Burning wQNTA in the fee path destroys the matching native QNTA.

```text
pump.fun creator fees (SOL)
        |
        +-- 80% (QNTA_BURN_BPS, default 8000) buyback budget
        |     default route: SOL -> wQNTA on the wQNTA/SOL pool
        |     optional route: QNTA_BUYBACK_ROUTE=via-pump-pool
        |        SOL -> pump.fun token -> wQNTA on the second pool
        |        (that hop buys the pump.fun token, then sells it)
        |     of the wQNTA bought:
        |        50% (QNTA_DISTRIBUTE_BPS, default 5000) to pump.fun-token holders
        |        50% burned, plus rounding dust and any unpaid remainder
        |        bridge burns the same amount of native QNTA
        |
        +-- 20%
              SOL to QNTA_OWNER_ADDRESS (required env, no default)
```

The 50/50 applies to the wQNTA bought with the 80% leg, not to the whole SOL claim. With both defaults, a 1 SOL claim keeps 0.2 SOL for the owner, and the wQNTA bought with 0.8 SOL is split half to holders and half to burn.

`scripts/solana/pools.sh` writes a plan for two pools: wQNTA/wrapped SOL, and the Quantara pump.fun token/wQNTA. Wrapped SOL is the mint `So11111111111111111111111111111111111111112`. The other two mints come from `QNTA_WQNTA_MINT` and `QNTA_PUMP_MINT`. The script does not create the pool. Raydium and Meteora expose that in their own UI or SDK. After they do, put the pool ids in `QNTA_POOL_WQNTA_SOL` and `QNTA_POOL_PUMP_WQNTA`. Seed wQNTA only when the same amount of native QNTA is locked. Seed the second pool only after the pump.fun coin has graduated. Before that, it trades against SOL inside pump.fun.

Holder payouts read a snapshot file you supply. The file is JSON: `mint`, optional `slot`, and `holders` of `{owner, amount}` in raw units of the pump.fun token, aggregated by wallet. This program does not call Solana for that list and will not fill in holders. Exclude the LP vault, pool vault, bridge, burn, fee, and dev wallets with `QNTA_PAYOUT_EXCLUDE` or the specific `QNTA_POOL_VAULTS`, `QNTA_BRIDGE_WALLET`, `QNTA_BURN_WALLET`, `QNTA_DEV_WALLET`, `QNTA_LP_WALLETS`, and `QNTA_FEE_WALLET` variables. `QNTA_PAYOUT_MIN` defaults to 1 raw unit. Set it for the mint's decimals; it is not a dollar amount. Balances under the minimum are left out of the denominator. Excluded balances are left out too, so a missed vault takes a large share and a correctly excluded vault increases everyone else's share.

```bash
QNTA_OWNER_ADDRESS='YourSolanaWallet' \
  ./target/debug/qnta-fees --snapshot holders.json --acquired 100000000
./scripts/solana/pay-holders.sh
```

`pay-holders.sh` is dry-run unless `QNTA_FEE_DRY_RUN=0` and `SOLANA_KEYPAIR` is a path. It sends one `spl-token transfer` per pending owner and then `qnta-fees --record` with the printed signature. A second run skips owners already in `qnta-payout-state.json`. It does not pack several recipients into one transaction. A new wQNTA account costs about 0.00203928 SOL of rent for a classic 165-byte account (Token-2022 costs more) plus 5000 lamports for the signature before any priority fee. The payer funds that rent when `--fund-recipient` creates the account.

Risks, stated directly.

- Anyone who holds the pump.fun token at the snapshot slot is paid, including someone who bought in the previous slot and sells in the next one. A finalized slot stops reorg games. It does not stop that timing. There is no time-weighted balance and no vesting in this tool.
- Splitting a balance across wallets does not increase a pro-rata payout. The attack that works is borrowing or buying before the slot, not Sybil wallets.
- The snapshot is only as good as the file. Token accounts are not wallets. Paying a token-account address does not pay the person. Duplicate owners are rejected.
- A recorded signature is checked for Solana signature shape and then linked. This program does not ask the cluster whether that signature landed.
- Live claim, swap, and burn submission is still not performed inside `qnta-fees`. The log says not submitted until a signature is recorded. The explorer `/fees` page and `qnta-fees --serve` show that log and do not add rows.

A user's own redemption is not that path. They burn wQNTA and the bridge releases native QNTA to them.

```text
lock native QNTA to the bridge wallet  ->  operators mint the same wQNTA
user burns wQNTA                       ->  operators release native QNTA
fee engine burns wQNTA                 ->  operators burn native QNTA forever
```

Trust, stated directly. This is a custodial MVP, not a trustless bridge.

- The operators can mint wQNTA with no native lock, or keep locked QNTA after a burn. The ledger in `qnta-bridge` records what they claim to have done. Quantara consensus does not see Solana, and Solana does not see Quantara.
- An M-of-N multisig (Squads on Solana for the mint authority, and a threshold of native bridge keys) means one stolen laptop is not enough. A quorum can still collude.
- Devnet leaves the mint authority on the payer key. Move it to a multisig before any value that matters.
- `scripts/solana/wqnta-devnet.sh` prints the mint and pool steps. It talks to Solana only when `QNTA_BRIDGE_DRY_RUN=0` and `SOLANA_KEYPAIR` is a path. The key is never written into the repo.
- Seed the wQNTA/SOL pool only with wQNTA that has a matching native lock. The pump.fun token/wQNTA pool is the second market in `scripts/solana/pools.sh`. The default buyback does not buy the pump.fun token.
- The live lock/mint relayer is `qnta-relayer`. It is centralized. See [docs/bridge.md](docs/bridge.md). The mainnet mint is `6BWWdhKPgCwgD9NRvFHXjkuoSxpCxJ4oPWpiWAVSZRDd`.

```bash
./scripts/solana/wqnta-devnet.sh
./target/debug/qnta-bridge lock --amount 10 --txid <native-txid> --solana-owner <solana-address>
./target/debug/qnta-bridge mint --id 1
QNTA_OWNER_ADDRESS='YourSolanaWallet' ./target/debug/qnta-fees --claimed-lamports 1000000000
```

Native tokens sit on QNTA outputs (a small Runes-style model). Issuing or transferring them pays the miner in QNTA, and 20% of that fee (`TOKEN_FEE_BURN_BPS`) is destroyed. The burn is not a new coin and cannot be spent. The subsidy cap is unchanged: `circulating + burned + vault == minted` and `minted <= 21_000_000 QNTA`. Plain QNTA payments do not burn a slice of the fee.

## Addresses

A Quantara address is bech32m with the prefix `qnta1`. The short address is a SHA3-256 of the ML-KEM and ML-DSA public keys, so it is a normal-length string. It does not by itself contain those keys. The wallet also has a longer payment code, still `qnta1…`, which does. A node stores a payment code when a wallet registers it (`POST /paycode`), and `GET /paycode?id=` resolves the short address. Registering publishes the public keys to that node. It does not put them on chain, and it does not let the node spend.

## Public testnet

`render.yaml` describes the Docker services: two seed nodes, the explorer, the browser wallet, the faucet, the Solana anchor, and the fee log. Build with the repo `Dockerfile`. Seed nodes listen for peers on private port 18444 and serve RPC on Render's `PORT` (the blueprint uses 10000, and `qntad` binds RPC to `0.0.0.0:$PORT` when that variable is set). Health checks are `/status` on the seed nodes and `/health` on the explorer, wallet, faucet, anchor, and fee log. Those `/health` routes do not call the seed.

What you have to provide before the anchor submits real transactions:

- Fund the Solana address `F4HpJ9q4RUvVNp53LKDtPB52KFTVGN2ui9q7ZmnjUe5D` with a little SOL (memo fees are small, but an empty account cannot send).
- `ANCHOR_KEYPAIR` on the `qnta-anchor` service: a path to that keypair file (Solana JSON array, hex, or base58). It is `sync: false`. The file is not in this repo. A key for a different address is rejected.
- Optional: set `SOLANA_RPC_URL` if you do not want the default `https://api.devnet.solana.com`.

Until that secret is set, the anchor still records the height, block hash, and genesis hash and the explorer lists them as dry-run. After a real submission the row links to Solscan. Compare that memo with the explorer's block hash.

The browser wallet generates ML-DSA and ML-KEM keys in WebAssembly. The seed is encrypted with your password (AES-GCM, key from PBKDF2) and stored in the browser. Backup downloads the seed. The page registers the payment code and sends transactions to `/rpc`, which the wallet service proxies to a seed node.

The faucet mines on the easy testnet difficulty and sends 1 QNTA when you `POST /drip` with `{"paycode":"qnta1…"}` or a registered short address. One drip per address each 10 minutes.

```bash
# local equivalents of the Render processes
./target/debug/qntad --datadir data1 --listen 0.0.0.0:18444 --rpc 0.0.0.0:18445
QNTA_NODE_RPC=http://127.0.0.1:18445 ./target/debug/qnta-explorer
QNTA_NODE_RPC=http://127.0.0.1:18445 ./target/debug/qnta-faucet
QNTA_NODE_RPC=http://127.0.0.1:18445 ./target/debug/qnta-anchor
```

The image also builds the wallet wasm package. `serve-wallet` serves `web/wallet` and proxies `/rpc`.

## Binaries

| Binary | Role |
| --- | --- |
| `qntad` | Full node: chain, mempool, peers, HTTP RPC |
| `qnta-miner` | CPU miner paying a wallet file |
| `qnta-wallet` | Create, address, scan, send, burn |
| `qnta-fees` | Pump.fun fee plan and transparency log |

RPC is meant for localhost. It has no authentication.
