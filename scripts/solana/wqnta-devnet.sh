#!/usr/bin/env bash
# Create a devnet wQNTA SPL mint and print how to seed a wQNTA/SOL pool.
# Dry-run unless QNTA_BRIDGE_DRY_RUN=0 and the Solana CLI is configured.
# Keys come from the environment (SOLANA_KEYPAIR, a path). Nothing secret is written here.
set -euo pipefail

MINT="${QNTA_WQNTA_MINT:-}"
KEYPAIR="${SOLANA_KEYPAIR:-}"
RPC="${SOLANA_RPC_URL:-https://api.devnet.solana.com}"
DRY="${QNTA_BRIDGE_DRY_RUN:-1}"

echo "wQNTA is the bridged native coin. The Quantara pump.fun token is a different mint with the same brand."
echo "RPC ${RPC}"
echo "Decimals: 8, matching native QNTA."
echo "Freeze authority: revoke it after creation so the operator cannot freeze holders."
echo "Mint authority: the bridge key. Move it to an M-of-N Squads multisig before mainnet. This script leaves it on the payer for devnet."

if [[ "${DRY}" != "0" ]]; then
  echo
  echo "dry-run commands:"
  echo "  solana config set --url ${RPC}"
  echo "  spl-token create-token --decimals 8   # set QNTA_WQNTA_MINT to the printed mint"
  echo "  spl-token create-account \$QNTA_WQNTA_MINT"
  echo "  spl-token authorize \$QNTA_WQNTA_MINT freeze --disable"
  echo
  echo "Seed a wQNTA/SOL pool only after some native QNTA is locked and the same amount of wQNTA is minted:"
  echo "  - Raydium or Meteora: create a concentrated or standard pool of wQNTA and wrapped SOL."
  echo "  - Jupiter will route buys through that pool once it is indexed."
  echo "  - Do not seed the pool with wQNTA that was minted without a matching native lock."
  echo "The second pool is scripts/solana/pools.sh: Quantara pump.fun token / wQNTA, after graduation."
  echo "Default buyback is wQNTA/SOL. QNTA_BUYBACK_ROUTE=via-pump-pool hops through the second pool and briefly buys the pump.fun token."
  exit 0
fi

if [[ -z "${KEYPAIR}" || ! -f "${KEYPAIR}" ]]; then
  echo "SOLANA_KEYPAIR must be a path to a keypair file" >&2
  exit 1
fi
solana config set --url "${RPC}" --keypair "${KEYPAIR}"
if [[ -z "${MINT}" ]]; then
  spl-token create-token --decimals 8
  echo "Copy the mint address into QNTA_WQNTA_MINT and rerun to revoke freeze."
  exit 0
fi
spl-token authorize "${MINT}" freeze --disable
echo "freeze authority revoked on ${MINT}"
