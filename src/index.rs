//! What the explorer knows, caught up with its node every few seconds.
//!
//! The node keeps the state at the tip and the blocks; the explorer adds
//! what a node has no use for: transactions by id, each name's history, the
//! blocks each key built, and which Bitcoin blocks held covenant slots. The
//! history follows the node's best chain: on a reorg, the blocks that left
//! it are taken out of the index again, newest first, before the new ones
//! go in.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, RwLock, RwLockReadGuard};
use std::time::Duration;

use anyhow::Result;
use bitcoin::{OutPoint, Txid};
use namespace_core::{Anchor, Announcement, Block, BlockHash, BuilderKey, Hash256, Name, NameRecord, Params, Tx};
use namespace_node::Bitcoin;
use namespace_node::bitcoin_source::{BitcoinCore, BitcoinSource, Esplora};
use namespace_node::node::Node;
use namespace_node::store::ScanRecord;
use tracing::{info, warn};

/// Scanned Bitcoin blocks shown on the strip on the front page.
pub const RECENT_SCANS: usize = 36;

/// Where a transaction of the best chain is.
#[derive(Clone, Copy, Debug)]
pub struct TxLoc {
    pub block: BlockHash,
    pub height: u64,
    pub pos: usize,
}

/// A transaction on a name, in a block of the best chain.
#[derive(Clone, Debug)]
pub struct Event {
    pub height: u64,
    pub block: BlockHash,
    pub txid: Hash256,
    pub builder: BuilderKey,
    pub tx: Tx,
}

/// A Bitcoin block that held a covenant transaction: one slot for a
/// namespace block, filled if an anchor spent its anchor output.
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    /// Counting from 1, the first covenant transaction.
    pub number: u64,
    pub btc_height: u32,
    pub btc_block: bitcoin::BlockHash,
    /// The covenant transaction.
    pub covenant_txid: Txid,
    pub anchor: Option<Anchor>,
}

/// One scanned Bitcoin block, for the front page's strip.
#[derive(Clone, Copy, Debug)]
pub struct Scan {
    pub btc_height: u32,
    pub btc_block: bitcoin::BlockHash,
    /// The slot this block held, if it held one.
    pub slot: Option<u64>,
    pub anchor: Option<Anchor>,
}

/// Where an anchored block stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// On the best chain.
    Best,
    /// Valid as far as anyone checked, but on a branch that lost.
    Orphaned,
    /// It, or a block it builds on, broke the rules.
    Invalid,
    /// Anchored, but nobody has sent its body.
    Missing,
}

#[derive(Default)]
pub struct Data {
    pub params: Option<Params>,
    pub tip: BlockHash,
    pub state_root: Hash256,
    /// The best chain after genesis: `best[i]` is at height `i + 1`.
    pub best: Vec<BlockHash>,
    pub on_best: HashMap<BlockHash, u64>,
    /// Every block body the explorer has seen: the best chain and the
    /// anchored blocks off it.
    pub blocks: HashMap<BlockHash, Arc<Block>>,
    /// Every anchor, in Bitcoin order.
    pub anchors: Vec<Anchor>,
    /// Each block's first anchor, the one fork choice goes by.
    pub anchor_of: HashMap<BlockHash, Anchor>,
    pub invalid: HashSet<BlockHash>,
    pub missing: Vec<BlockHash>,
    pub txs: HashMap<Hash256, TxLoc>,
    /// Each name's transactions on the best chain, oldest first.
    pub history: BTreeMap<Name, Vec<Event>>,
    /// The heights of the blocks each key built on the best chain.
    pub built: HashMap<BuilderKey, Vec<u64>>,
    /// The state at the tip.
    pub names: BTreeMap<Name, NameRecord>,
    pub announcements: BTreeMap<Name, Announcement>,
    pub mempool: Vec<Tx>,
    /// Covenant slots, oldest first.
    pub slots: Vec<Slot>,
    pub slot_of_btc: HashMap<u32, usize>,
    pub recent_scans: Vec<Scan>,
    pub scanned: Option<(u32, u32)>,
    pub covenant_start: Option<OutPoint>,
    pub covenant_start_height: u32,
    pub covenant_outpoint: Option<OutPoint>,
    /// Bitcoin block times, for the blocks that held anchors.
    pub btc_times: HashMap<bitcoin::BlockHash, u32>,
    pub peers: usize,
    pub endpoint_id: String,
    /// Whether the index has caught up with the node once.
    pub ready: bool,
    scans_seen: Option<(usize, Option<(u32, ScanRecord)>)>,
}

impl Data {
    pub fn height(&self) -> u64 {
        self.best.len() as u64
    }

    pub fn params(&self) -> &Params {
        self.params.as_ref().expect("set on the first refresh")
    }

    pub fn block_at(&self, height: u64) -> Option<&Arc<Block>> {
        let hash = self.best.get(usize::try_from(height.checked_sub(1)?).ok()?)?;
        self.blocks.get(hash)
    }

    pub fn standing(&self, hash: &BlockHash) -> Standing {
        if self.on_best.contains_key(hash) {
            Standing::Best
        } else if self.invalid.contains(hash) {
            Standing::Invalid
        } else if self.blocks.contains_key(hash) {
            Standing::Orphaned
        } else {
            Standing::Missing
        }
    }

    pub fn time_of(&self, hash: &BlockHash) -> Option<u32> {
        let anchor = self.anchor_of.get(hash)?;
        self.btc_times.get(&anchor.btc_block).copied()
    }

    /// Anchored blocks off the best chain, newest anchor first.
    pub fn side_blocks(&self) -> Vec<&Anchor> {
        let mut seen = HashSet::new();
        self.anchors
            .iter()
            .rev()
            .filter(|a| !self.on_best.contains_key(&a.block_hash) && seen.insert(a.block_hash))
            .collect()
    }

    fn unindex(&mut self, hash: &BlockHash, height: u64) {
        let Some(block) = self.blocks.get(hash).cloned() else {
            return;
        };
        for tx in block.txs.iter().rev() {
            let txid = tx.txid();
            if self.txs.get(&txid).is_some_and(|l| l.block == *hash) {
                self.txs.remove(&txid);
            }
            if let Some(events) = self.history.get_mut(tx.name()) {
                if events.last().is_some_and(|e| e.block == *hash) {
                    events.pop();
                }
                if events.is_empty() {
                    self.history.remove(tx.name());
                }
            }
        }
        if let Some(heights) = self.built.get_mut(&block.header.builder)
            && heights.last() == Some(&height)
        {
            heights.pop();
        }
        self.on_best.remove(hash);
    }

    fn index(&mut self, block: &Arc<Block>) {
        let hash = block.hash();
        let height = block.header.height;
        for (pos, tx) in block.txs.iter().enumerate() {
            let txid = tx.txid();
            self.txs.insert(txid, TxLoc { block: hash, height, pos });
            self.history.entry(tx.name().clone()).or_default().push(Event {
                height,
                block: hash,
                txid,
                builder: block.header.builder,
                tx: tx.clone(),
            });
        }
        self.built.entry(block.header.builder).or_default().push(height);
        self.on_best.insert(hash, height);
    }

    fn set_scans(&mut self, start: OutPoint, scans: &BTreeMap<u32, ScanRecord>) {
        self.slots.clear();
        self.slot_of_btc.clear();
        let mut prev = start;
        let mut recent = VecDeque::with_capacity(RECENT_SCANS + 1);
        for (&height, record) in scans {
            let slot = (record.next != prev).then(|| {
                self.slots.push(Slot {
                    number: self.slots.len() as u64 + 1,
                    btc_height: height,
                    btc_block: record.btc_hash,
                    covenant_txid: record.next.txid,
                    anchor: record.anchor,
                });
                self.slot_of_btc.insert(height, self.slots.len() - 1);
                self.slots.len() as u64
            });
            prev = record.next;
            recent.push_back(Scan {
                btc_height: height,
                btc_block: record.btc_hash,
                slot,
                anchor: record.anchor,
            });
            if recent.len() > RECENT_SCANS {
                recent.pop_front();
            }
        }
        self.recent_scans = recent.into();
        self.scanned = scans
            .keys()
            .next()
            .copied()
            .zip(scans.keys().next_back().copied());
    }
}

pub struct Index {
    node: Arc<Node>,
    data: RwLock<Data>,
    times_path: PathBuf,
}

/// What a refresh copies out of the node while holding its lock.
struct Seen {
    params: Params,
    tip: BlockHash,
    state_root: Hash256,
    best: Vec<BlockHash>,
    anchors: Vec<Anchor>,
    invalid: HashSet<BlockHash>,
    missing: Vec<BlockHash>,
    state: Option<(BTreeMap<Name, NameRecord>, BTreeMap<Name, Announcement>)>,
    mempool: Vec<Tx>,
    scans: Option<BTreeMap<u32, ScanRecord>>,
    scans_seen: (usize, Option<(u32, ScanRecord)>),
    covenant_start: OutPoint,
    covenant_start_height: u32,
    covenant_outpoint: OutPoint,
}

impl Index {
    pub fn new(node: Arc<Node>, times_path: PathBuf) -> Self {
        let btc_times = std::fs::read(&times_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<HashMap<bitcoin::BlockHash, u32>>(&b).ok())
            .unwrap_or_default();
        Self {
            node,
            data: RwLock::new(Data {
                btc_times,
                ..Data::default()
            }),
            times_path,
        }
    }

    pub fn read(&self) -> RwLockReadGuard<'_, Data> {
        self.data.read().expect("index lock")
    }

    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Catches up with the node.
    pub fn refresh(&self) -> Result<()> {
        let (old_tip, old_scans) = {
            let d = self.read();
            (d.ready.then_some(d.tip), d.scans_seen)
        };
        let seen = {
            let chain = self.node.chain();
            let state = chain.state();
            let index = chain.index();
            let anchors = index.anchors().to_vec();
            let invalid = anchors
                .iter()
                .map(|a| a.block_hash)
                .filter(|h| index.is_invalid(h))
                .collect();
            let scans_seen = (
                chain.scans().len(),
                chain.last_scan().map(|(h, r)| (h, *r)),
            );
            Seen {
                params: chain.params().clone(),
                tip: state.tip(),
                state_root: state.state_root(),
                best: chain.best_chain().copied().collect(),
                anchors,
                invalid,
                missing: chain.missing_bodies(),
                state: (old_tip != Some(state.tip())).then(|| {
                    (
                        state.names().map(|(n, r)| (n.clone(), *r)).collect(),
                        state.announcements().map(|(n, a)| (n.clone(), *a)).collect(),
                    )
                }),
                mempool: chain.mempool().to_vec(),
                scans: (old_scans != Some(scans_seen)).then(|| chain.scans().clone()),
                scans_seen,
                covenant_start: chain.covenant().start,
                covenant_start_height: chain.covenant().start_height,
                covenant_outpoint: chain.covenant_outpoint(),
            }
        };

        // Read the new bodies from the store without holding either lock.
        let wanted: Vec<BlockHash> = {
            let d = self.read();
            seen.best
                .iter()
                .chain(seen.anchors.iter().map(|a| &a.block_hash))
                .filter(|h| !d.blocks.contains_key(*h))
                .copied()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect()
        };
        let mut fetched = HashMap::new();
        for hash in wanted {
            if let Some(block) = self.node.store.block(&hash)? {
                fetched.insert(hash, Arc::new(block));
            }
        }

        let peers = self.node.peer_count();
        let endpoint_id = self.node.endpoint.id().to_string();
        let mut d = self.data.write().expect("index lock");
        d.blocks.extend(fetched);
        let common = d
            .best
            .iter()
            .zip(&seen.best)
            .take_while(|(a, b)| a == b)
            .count();
        if common < d.best.len() {
            info!(
                from = d.best.len(),
                to = common,
                "reorg: taking blocks out of the index"
            );
        }
        while d.best.len() > common {
            let hash = d.best.pop().expect("longer than common");
            let height = d.best.len() as u64 + 1;
            d.unindex(&hash, height);
        }
        for hash in &seen.best[common..] {
            let Some(block) = d.blocks.get(hash).cloned() else {
                // The node applied it, so the store has it; try again next time.
                warn!(%hash, "best-chain block not in the store yet");
                break;
            };
            d.index(&block);
            d.best.push(*hash);
        }
        d.anchor_of.clear();
        for a in &seen.anchors {
            d.anchor_of.entry(a.block_hash).or_insert(*a);
        }
        d.anchors = seen.anchors;
        d.invalid = seen.invalid;
        d.missing = seen.missing;
        if let Some((names, announcements)) = seen.state {
            d.names = names;
            d.announcements = announcements;
        }
        if let Some(scans) = &seen.scans {
            d.set_scans(seen.covenant_start, scans);
        }
        d.scans_seen = Some(seen.scans_seen);
        d.mempool = seen.mempool;
        d.params = Some(seen.params);
        d.tip = seen.tip;
        d.state_root = seen.state_root;
        d.covenant_start = Some(seen.covenant_start);
        d.covenant_start_height = seen.covenant_start_height;
        d.covenant_outpoint = Some(seen.covenant_outpoint);
        d.peers = peers;
        d.endpoint_id = endpoint_id;
        d.ready = true;
        Ok(())
    }

    fn save_times(&self) {
        let bytes = serde_json::to_vec(&self.read().btc_times).expect("serializable");
        if let Err(e) = std::fs::write(&self.times_path, bytes) {
            warn!(error = %e, "saving Bitcoin block times");
        }
    }
}

/// Looks up the times of the Bitcoin blocks that held anchors, newest
/// first, and keeps them in the data directory.
pub async fn fetch_times(index: Arc<Index>, bitcoin: Bitcoin) {
    match bitcoin {
        Bitcoin::Esplora { url } => match Esplora::new(url) {
            Ok(source) => fetch_times_from(index, source).await,
            Err(e) => warn!(error = %e, "no Bitcoin source for block times"),
        },
        Bitcoin::Core { url, auth } => match BitcoinCore::new(url, auth) {
            Ok(source) => fetch_times_from(index, source).await,
            Err(e) => warn!(error = %e, "no Bitcoin source for block times"),
        },
    }
}

/// Lookups per round, so a long history fills in without flooding the
/// Bitcoin backend.
const TIMES_PER_ROUND: usize = 20;

async fn fetch_times_from(index: Arc<Index>, source: impl BitcoinSource) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        let wanted: Vec<bitcoin::BlockHash> = {
            let d = index.read();
            d.slots
                .iter()
                .rev()
                .filter_map(|s| s.anchor.map(|a| a.btc_block))
                .filter(|h| !d.btc_times.contains_key(h))
                .take(TIMES_PER_ROUND)
                .collect()
        };
        if wanted.is_empty() {
            continue;
        }
        let mut found = 0;
        for hash in wanted {
            match source.block(hash).await {
                Ok(block) => {
                    index
                        .data
                        .write()
                        .expect("index lock")
                        .btc_times
                        .insert(hash, block.header.time);
                    found += 1;
                }
                Err(e) => {
                    warn!(%hash, error = %e, "looking up a Bitcoin block's time");
                    break;
                }
            }
        }
        if found > 0 {
            index.save_times();
        }
    }
}
