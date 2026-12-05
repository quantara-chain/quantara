#!/bin/sh
# Seed node entrypoint: runs the full node and a throttled CPU miner on the same disk.
set -eu
DATA="${QNTA_DATA:-/var/qnta}"
PORT="${PORT:-10000}"
INTERVAL="${QNTA_MINE_INTERVAL:-60}"
mkdir -p "$DATA/chain"
if [ ! -f "$DATA/miner.wallet" ]; then
  qnta-wallet create --out "$DATA/miner.wallet" --label seed-miner
fi
qntad --datadir "$DATA/chain" --listen 0.0.0.0:18444 --rpc "0.0.0.0:$PORT" "$@" &
NODE=$!
(
  sleep 5
  while kill -0 "$NODE" 2>/dev/null; do
    qnta-miner --rpc "http://127.0.0.1:$PORT" --wallet "$DATA/miner.wallet" --blocks 1 || true
    sleep "$INTERVAL"
  done
) &
wait "$NODE"
