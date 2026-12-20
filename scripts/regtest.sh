#!/usr/bin/env bash
# A local regtest chain for trying the explorer: bitcoind, a one-person
# covenant, the explorer's own node building blocks, anchored by hand.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
S=$ROOT/testdata
mkdir -p "$S"
NS=$ROOT/../namespace/target/release/ns
EXPLORER=$ROOT/target/debug/namespace-explorer
B="bitcoin-cli -regtest -datadir=$S/btc -rpcuser=u -rpcpassword=p -rpcport=18543"
NODE=http://127.0.0.1:17340

case "${1:-}" in
setup)
  rm -rf "$S/btc" "$S/explorer-regtest" "$S/cov.sigs" "$S"/*.key
  mkdir -p "$S/btc"
  bitcoind -regtest -datadir="$S/btc" -rpcuser=u -rpcpassword=p -rpcport=18543 -port=18544 \
    -fallbackfee=0.0002 -txindex -daemon -listen=0
  until $B getblockchaininfo >/dev/null 2>&1; do sleep 0.3; done
  $B createwallet w >/dev/null
  ADDR=$($B getnewaddress "" bech32m)
  $B generatetoaddress 110 "$ADDR" >/dev/null

  # The covenant: a one-participant ceremony, funded from the wallet.
  rm -f "$S/fifo"; mkfifo "$S/fifo"
  ( $NS covenant --participants 1 --host --count 60 --out "$S/cov.sigs" --network regtest \
      < "$S/fifo" > "$S/covenant.out" 2> "$S/covenant.err" ) &
  exec 3> "$S/fifo"
  until [ -s "$S/covenant.out" ]; do sleep 0.3; done
  COV_ADDR=$(head -1 "$S/covenant.out")
  TXID=$($B sendtoaddress "$COV_ADDR" 0.00001000)
  $B generatetoaddress 1 "$ADDR" >/dev/null
  VOUT=$($B getrawtransaction "$TXID" 1 | python3 -c "import json,sys; t=json.load(sys.stdin); print(next(o['n'] for o in t['vout'] if o['scriptPubKey'].get('address')=='$COV_ADDR'))")
  echo "$TXID:$VOUT 1000" >&3
  exec 3>&-
  wait
  HEIGHT=$($B getblockcount)
  echo "COV_START=$TXID:$VOUT" > "$S/regtest.env"
  echo "COV_HEIGHT=$HEIGHT" >> "$S/regtest.env"
  cat "$S/regtest.env"
  ;;
explorer)
  source "$S/regtest.env"
  exec $EXPLORER --network regtest --listen 127.0.0.1:18080 --data-dir "$S/explorer-regtest" \
    --rpc-addr 127.0.0.1:17340 --bitcoin-backend core --bitcoin-url http://127.0.0.1:18543 \
    --bitcoin-auth u:p --covenant-start "$COV_START" --covenant-start-height "$COV_HEIGHT" \
    --covenant-sigs "$S/cov.sigs"
  ;;
block)
  # Mine past the covenant delay, then build, anchor and confirm one block.
  ADDR=$($B getnewaddress "" bech32m)
  $B generatetoaddress 3 "$ADDR" >/dev/null
  sleep 3
  UTXO=$($B listunspent 1 9999999 | python3 -c "import json,sys; u=max(json.load(sys.stdin), key=lambda u: u['amount']); print(u['txid'], u['vout'], round(u['amount']*1e8), u['address'])")
  read -r UTXID UVOUT UAMT UADDR <<< "$UTXO"
  OUT=$($NS --node $NODE anchor --chain "$S/cov.sigs" --utxo "$UTXID:$UVOUT" --utxo-amount "$UAMT" \
    --utxo-address "$UADDR" --change "$ADDR" --fee-rate 3 --network regtest 2>/dev/null)
  echo "$OUT" | head -1
  PARENT=$(echo "$OUT" | sed -n 's/^covenant tx: //p')
  PSBT=$(echo "$OUT" | sed -n 's/^child psbt: //p')
  SIGNED=$($B walletprocesspsbt "$PSBT" | python3 -c "import json,sys; print(json.load(sys.stdin)['psbt'])")
  CHILD=$($NS finalize "$SIGNED" 2>/dev/null | tail -1)
  $B submitpackage "[\"$PARENT\", \"$CHILD\"]" | python3 -c "import json,sys; r=json.load(sys.stdin); print('package:', r['package_msg'])"
  $B generatetoaddress 1 "$ADDR" >/dev/null
  ;;
stop)
  $B stop || true
  ;;
*)
  echo "usage: $0 setup|explorer|block|stop"; exit 1 ;;
esac
