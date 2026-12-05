#!/usr/bin/env bash
# Two Quantara nodes, a CPU miner, and one stealth payment.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
cargo build --bins
BIN="$ROOT/target/debug"
DATA="$(mktemp -d)"
N1=""; N2=""
cleanup() {
  if [[ -n "${N1}" ]]; then kill "$N1" 2>/dev/null || true; fi
  if [[ -n "${N2}" ]]; then kill "$N2" 2>/dev/null || true; fi
  rm -rf "$DATA"
}
trap cleanup EXIT

"$BIN/qnta-wallet" create --out "$DATA/miner.wallet" --label miner
"$BIN/qnta-wallet" create --out "$DATA/bob.wallet" --label bob
BOB="$("$BIN/qnta-wallet" paycode --wallet "$DATA/bob.wallet")"

"$BIN/qntad" --datadir "$DATA/n1" --listen 127.0.0.1:18444 --rpc 127.0.0.1:18445 >"$DATA/n1.log" 2>&1 &
N1=$!
sleep 0.4
"$BIN/qntad" --datadir "$DATA/n2" --listen 127.0.0.1:18446 --rpc 127.0.0.1:18447 --peer 127.0.0.1:18444 >"$DATA/n2.log" 2>&1 &
N2=$!

python3 - << 'PY'
import json, time, urllib.request
def get(url):
    with urllib.request.urlopen(url, timeout=2) as r:
        return json.load(r)
for _ in range(50):
    try:
        if get("http://127.0.0.1:18447/status")["peers"] >= 1:
            break
    except Exception:
        pass
    time.sleep(0.1)
else:
    raise SystemExit("node 2 did not connect")
PY

echo "mining 12 blocks on node 1"
"$BIN/qnta-miner" --rpc http://127.0.0.1:18445 --wallet "$DATA/miner.wallet" --blocks 12

python3 - << 'PY'
import json, time, urllib.request
def height(port):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/status", timeout=2) as r:
        return json.load(r)["height"]
for _ in range(50):
    if height(18447) >= 12:
        print(f"node2 height {height(18447)}")
        break
    time.sleep(0.1)
else:
    raise SystemExit("node 2 did not sync")
PY

echo "sending 2 QNTA to bob"
"$BIN/qnta-wallet" send --wallet "$DATA/miner.wallet" --rpc http://127.0.0.1:18445 --to "$BOB" --amount 2 --memo "devnet hello"
"$BIN/qnta-miner" --rpc http://127.0.0.1:18445 --wallet "$DATA/miner.wallet" --blocks 1

python3 - << 'PY'
import json, time, urllib.request
for _ in range(50):
    with urllib.request.urlopen("http://127.0.0.1:18447/status", timeout=2) as r:
        if json.load(r)["height"] >= 13:
            break
    time.sleep(0.1)
else:
    raise SystemExit("payment block did not reach node 2")
PY

echo "bob's scan on node 2:"
"$BIN/qnta-wallet" scan --wallet "$DATA/bob.wallet" --rpc http://127.0.0.1:18447
echo "devnet ok"
