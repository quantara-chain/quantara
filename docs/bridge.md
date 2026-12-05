# QNTA ↔ wQNTA bridge

wQNTA is a Token-2022 mint on Solana mainnet:

- Mint: `6BWWdhKPgCwgD9NRvFHXjkuoSxpCxJ4oPWpiWAVSZRDd`
- Decimals: 8, the same base unit as native QNTA
- Freeze authority: none
- Mint authority: `F4HpJ9q4RUvVNp53LKDtPB52KFTVGN2ui9q7ZmnjUe5D`

One native base unit locked in the vault is one wQNTA base unit. This is a centralized relayer (`qnta-relayer`). It is not a Solana program that holds the QNTA, and Quantara consensus does not know about wQNTA. The operator who holds the mint key can mint unbacked wQNTA, and the operator who holds the vault key can refuse a release. A multisig on the mint authority is planned and is not implemented here.

The mint keypair and the vault key are paths in the environment. They are not in this repository. If either path is missing, or `BRIDGE_DRY_RUN` is not `0`, the process only records what it would do.

## Lock

Send QNTA to the vault `qnta1` address. The payment memo must be the Solana pubkey that should receive wQNTA. That memo is encrypted to the vault's view key; the relayer opens it. A short address has to be registered on the node (`POST /paycode`) or the sender uses the full payment code.

After `BRIDGE_CONFIRMATIONS` blocks (default 6) the relayer mints wQNTA to that pubkey's Token-2022 associated account. The same QNTA txid is never minted twice. A failed mint is not recorded, so the next pass retries it. A recorded txid is not retried, including a dry-run row: delete that row from the state file if you later turn live mode on and still want it minted.

## Release

Burn wQNTA in a transaction that also includes an SPL Memo of the recipient `qnta1` address (the short address, if that wallet has registered its payment code, or the full payment code). The relayer reads finalized `getTransaction` results for the mint. It then pays QNTA from the vault. The Solana signature is the idempotency key. A burn whose memo is not a `qnta1` address is recorded as rejected and is not paid.

The vault can spend a coinbase output only after the chain's 10-block maturity. Ordinary payments to the vault are spendable once confirmed.

## Safety

| Variable | Default | Meaning |
| --- | --- | --- |
| `BRIDGE_TX_CAP` | 100 QNTA | One lock or release above this is rejected and not retried |
| `BRIDGE_DAILY_CAP` | 1000 QNTA | Further work waits until the next UTC day |
| `BRIDGE_PAUSE_FILE` | `bridge.pause` | If this file exists, the relayer does nothing |
| `BRIDGE_CONFIRMATIONS` | 6 | Blocks before a lock is minted |
| `BRIDGE_DRY_RUN` | `1` | `0` sends, and only when both keys are present |
| `BRIDGE_QNTA_KEY` | unset | Path to the vault wallet file |
| `SOLANA_MINT_KEYPAIR` | unset | Path to the mint authority keypair. It must be the authority above |
| `SOLANA_RPC_URL` | unset | Required for a live supply and for minting |
| `QNTA_NODE_RPC` | `http://127.0.0.1:18445` | Quantara node |
| `BRIDGE_STATE` | `bridge-state.json` | Idempotency store |
| `PORT` | `10000` | HTTP port |

`GET /status` reports the vault's unspent QNTA and, when the RPC answers, the wQNTA supply. `reserves_match` is true only when those two numbers are equal. They will not match while a lock is waiting for confirmations, while a burn is waiting to be paid, or if the operator minted outside this process. `GET /health` is only a liveness check.

The relayer asks Solana for the latest 100 finalized signatures on the mint each pass. Older burns are not discovered on a later pass.

## Run

```bash
cargo run -p qnta-relayer --bin qnta-relayer
```

With keys, still dry-run until you set `BRIDGE_DRY_RUN=0`. The wallet's Bridge tab loads `/status`, then locks QNTA with your Solana address as the memo.

## Render

`qnta-bridge` is in `render.yaml` with `autoDeployTrigger: off` and `plan: free`. Free web services have an ephemeral disk, so `bridge-state.json` does not survive a restart unless you move the service to a plan with a disk. A restart can otherwise mint or pay a second time for work that was only in that file. Leave it undeployed until the keys and the disk question are settled.
