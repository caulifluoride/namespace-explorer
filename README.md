# namespace explorer

A block explorer for a [namespace](../namespace) chain. It runs a namespace node of its own
and serves what that node knows:

- **Blocks**: every block of the best chain, with its builder, transactions, roots and the
  Bitcoin transaction that anchored it. Blocks off the best chain show as orphaned, invalid,
  or anchored with a missing body.
- **Bitcoin**: every covenant slot, filled or empty, with its covenant transaction, its
  anchor and the namespace block it put on the chain. The front page draws the latest Bitcoin
  blocks above the namespace blocks they anchor.
- **Names**: every name with its owner, registration and expiry, its full history, its
  pending announcement, its DNS records (resolved from the owner's pkarr packet) and a proof
  of its record against the tip's state root.
- **Keys**: the names a key owns, the blocks it built and the announcements it holds.
- **Announcements**, the **mempool**, **forks**, and search by name, height, block hash,
  transaction id, Bitcoin txid or block hash, or key.
- A JSON API under `/api` (listed at `/api`).

## Running it

It takes the same flags as `namespaced`, plus `--listen` for the web server. Give it its own
data directory and RPC port when a node already runs on the machine:

```sh
cargo run --release -- --network mutinynet --listen 127.0.0.1:8080 \
  --data-dir ./explorer-node --rpc-addr 127.0.0.1:7342 \
  --bitcoin-url https://mutinynet.com/api \
  --covenant-start <COV_START> \
  --peer <endpoint id of any node on the chain>
```

Bitcoin links go to the Esplora site behind `--bitcoin-url`, or to `--bitcoin-explorer`.
With `--bitcoin-backend core` there are none unless `--bitcoin-explorer` is given.

The index lives in memory. It's rebuilt from the node's store on start, and follows the
node's best chain through reorgs. The times of the Bitcoin blocks that held anchors are
looked up and kept in `explorer-btc-times.json` in the data directory.

## A local chain to try it on

`scripts/regtest.sh` runs bitcoind on regtest, makes a one-person covenant, and starts the
explorer, whose node builds the blocks. Build `ns` first (`cargo build --release -p
namespace-cli` in `../namespace`), then:

```sh
cargo build
scripts/regtest.sh setup      # bitcoind and the covenant; writes testdata/regtest.env
scripts/regtest.sh explorer   # in another terminal; http://127.0.0.1:18080
ns --node http://127.0.0.1:17340 announce alice
scripts/regtest.sh block      # builds, anchors and confirms one block
scripts/regtest.sh stop
```
