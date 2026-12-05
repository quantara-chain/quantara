#!/usr/bin/env bash
# Plan the two Solana pools the fee path cares about.
#
#   1. wQNTA / wrapped SOL. The default buyback uses this pool.
#   2. Quantara pump.fun token / wQNTA. A second market, seeded after the
#      pump.fun coin graduates. The buyback does not hop through it unless
#      QNTA_BUYBACK_ROUTE=via-pump-pool.
#
# Wrapped SOL is the well-known mint So11111111111111111111111111111111111111112
# on mainnet and devnet. wQNTA and the pump.fun mint are not guessed.
#
# Raydium and Meteora do not ship a stable `create-pool` command in the Solana
# CLI. This script does not pretend to open a pool. It checks the mints you
# name and writes a plan the operator executes in the Raydium or Meteora UI
# (or their SDK). Dry-run is the default. Live mode still does not submit a
# pool transaction.
set -euo pipefail

WSOL="So11111111111111111111111111111111111111112"
WQNTA="${QNTA_WQNTA_MINT:-}"
PUMP="${QNTA_PUMP_MINT:-}"
RPC="${SOLANA_RPC_URL:-https://api.devnet.solana.com}"
DRY="${QNTA_POOL_DRY_RUN:-1}"
VENUE="${QNTA_POOL_VENUE:-raydium}"
WQNTA_AMOUNT="${QNTA_POOL_WQNTA_AMOUNT:-}"
SOL_AMOUNT="${QNTA_POOL_SOL_AMOUNT:-}"
PUMP_AMOUNT="${QNTA_POOL_PUMP_AMOUNT:-}"
PLAN="${QNTA_POOL_PLAN:-qnta-pool-plan.txt}"

echo "Quantara pools"
echo "  wQNTA mint: ${WQNTA:-not set}"
echo "  pump.fun mint: ${PUMP:-not set}"
echo "  wrapped SOL: ${WSOL}"
echo "  venue: ${VENUE} (raydium or meteora; both are off-chain UIs/SDKs)"
echo "  rpc: ${RPC}"
echo
echo "Seed wQNTA/SOL only with wQNTA that has a matching native QNTA lock."
echo "Seed the pump.fun token/wQNTA pool only after that coin has graduated."
echo "Before graduation the memecoin trades against SOL inside pump.fun, not in this pool."
echo "Do not put the bridge, burn, fee, or dev wallet in as liquidity if those wallets are excluded from holder payouts and you still want them excluded: the pool vault itself must be listed in QNTA_POOL_VAULTS or the vault will be treated as a holder."

if [[ -z "${WQNTA}" || -z "${PUMP}" ]]; then
  echo
  echo "Set QNTA_WQNTA_MINT and QNTA_PUMP_MINT. This script will not invent them."
  exit 1
fi

if [[ "${VENUE}" != "raydium" && "${VENUE}" != "meteora" ]]; then
  echo "QNTA_POOL_VENUE must be raydium or meteora" >&2
  exit 1
fi

{
  echo "venue ${VENUE}"
  echo "rpc ${RPC}"
  echo "wsol ${WSOL}"
  echo "wqnta ${WQNTA}"
  echo "pump ${PUMP}"
  echo "wqnta_amount ${WQNTA_AMOUNT:-unset}"
  echo "sol_amount ${SOL_AMOUNT:-unset}"
  echo "pump_amount ${PUMP_AMOUNT:-unset}"
  echo "pool_wqnta_sol ${QNTA_POOL_WQNTA_SOL:-unset}"
  echo "pool_pump_wqnta ${QNTA_POOL_PUMP_WQNTA:-unset}"
  echo "buyback_default wqnta-sol"
  echo "buyback_optional via-pump-pool"
} > "${PLAN}"

echo
echo "Wrote ${PLAN}."
echo "After the UI gives you a pool address, export it:"
echo "  QNTA_POOL_WQNTA_SOL=<wQNTA/SOL pool>"
echo "  QNTA_POOL_PUMP_WQNTA=<pump token/wQNTA pool>"
echo "Those values are copied into the fee log. They are not looked up from a name."

if [[ "${DRY}" != "0" ]]; then
  echo
  echo "dry-run. No RPC call and no pool transaction."
  if [[ -n "${WQNTA_AMOUNT}" || -n "${SOL_AMOUNT}" || -n "${PUMP_AMOUNT}" ]]; then
    echo "Seed amounts are recorded in the plan only."
  fi
  exit 0
fi

if ! command -v spl-token >/dev/null 2>&1; then
  echo "spl-token is not installed; mint display was skipped" >&2
  exit 1
fi
echo
echo "displaying mints (this does not create a pool):"
spl-token display "${WQNTA}" --url "${RPC}"
spl-token display "${PUMP}" --url "${RPC}"
echo "Still no pool transaction. Create and seed the pools in ${VENUE}, then set the pool id env vars."
