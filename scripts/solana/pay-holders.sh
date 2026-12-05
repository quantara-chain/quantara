#!/usr/bin/env bash
# Send the planned wQNTA payouts, one Solana transaction per holder.
#
# qnta-fees writes qnta-payout-plan.json. This script does not build that plan
# and does not invent recipients. Dry-run (default) prints the spl-token
# command and does not record a signature.
#
# A real run needs QNTA_FEE_DRY_RUN=0, QNTA_WQNTA_MINT, and SOLANA_KEYPAIR as a
# path. Each transfer is its own transaction. Packing several into one
# transaction needs a transaction builder this repo does not ship.
# spl-token transfer --fund-recipient pays the rent for a new wQNTA account
# (about 0.00203928 SOL for a classic 165-byte token account, more for
# Token-2022) plus the signature fee (5000 lamports before any priority fee).
set -euo pipefail

PLAN="${QNTA_PAYOUT_PLAN:-qnta-payout-plan.json}"
STATE="${QNTA_PAYOUT_STATE:-qnta-payout-state.json}"
MINT="${QNTA_WQNTA_MINT:-}"
DRY="${QNTA_FEE_DRY_RUN:-1}"
KEYPAIR="${SOLANA_KEYPAIR:-}"
RPC="${SOLANA_RPC_URL:-https://api.devnet.solana.com}"
FEES="${QNTA_FEES_BIN:-qnta-fees}"

if [[ ! -f "${PLAN}" ]]; then
  echo "missing ${PLAN}. Run qnta-fees --snapshot <file> --acquired <raw units> first." >&2
  exit 1
fi

if [[ -z "${MINT}" ]]; then
  echo "QNTA_WQNTA_MINT is required. The plan's mint is the pump.fun token, not the asset being sent." >&2
  exit 1
fi

python3 - "${PLAN}" "${STATE}" << 'PY' | while IFS=$'\t' read -r sid owner amount; do
import json, sys
plan = json.load(open(sys.argv[1]))
try:
    state = json.load(open(sys.argv[2])).get("submitted", {})
except FileNotFoundError:
    state = {}
sid = plan["snapshot_id"]
for row in plan["transfers"]:
    key = f"{sid}:{row['owner']}"
    if key in state:
        continue
    print(f"{sid}\t{row['owner']}\t{row['amount']}")
PY
  if [[ -z "${sid:-}" ]]; then
    continue
  fi
  echo "payout ${amount} raw units of ${MINT} to ${owner} (snapshot ${sid})"
  if [[ "${DRY}" != "0" ]]; then
    echo "  dry-run: spl-token transfer ${MINT} ${amount} ${owner} --fund-recipient --url ${RPC}"
    continue
  fi
  if [[ -z "${KEYPAIR}" || ! -f "${KEYPAIR}" ]]; then
    echo "SOLANA_KEYPAIR must be a path to a keypair file" >&2
    exit 1
  fi
  out="$(spl-token transfer "${MINT}" "${amount}" "${owner}" --fund-recipient --url "${RPC}" --keypair "${KEYPAIR}")"
  sig="$(printf '%s\n' "${out}" | sed -n 's/^Signature: //p' | head -n 1)"
  if [[ -z "${sig}" ]]; then
    echo "spl-token did not print a Signature line; not recording a payout" >&2
    printf '%s\n' "${out}" >&2
    exit 1
  fi
  "${FEES}" --record --snapshot-id "${sid}" --owner "${owner}" --signature "${sig}"
done
