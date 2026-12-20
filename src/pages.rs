//! The explorer's pages, and a JSON API under `/api`.

use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use maud::{DOCTYPE, Html, html};
use namespace_client::Explorer;
use namespace_core::{
    Anchor, Announcement, Block, BlockHash, Hash256, Name, NameRecord, OwnerKey, TierRate, Tx,
};
use serde::Deserialize;
use serde_json::json;

use crate::index::{Data, Event, Index, Standing};
use crate::records::{Lookup, Resolver};

const CSS: &str = include_str!("style.css");
const PER_PAGE: usize = 50;

pub struct App {
    index: Arc<Index>,
    explorer: Option<Explorer>,
    resolver: Resolver,
}

impl App {
    pub fn new(index: Arc<Index>, explorer: Option<Explorer>) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            index,
            explorer,
            resolver: Resolver::new()?,
        }))
    }
}

type AppState = State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/blocks", get(blocks))
        .route("/block/{id}", get(block))
        .route("/tx/{txid}", get(tx))
        .route("/names", get(names))
        .route("/name/{name}", get(name))
        .route("/key/{key}", get(key))
        .route("/announcements", get(announcements))
        .route("/mempool", get(mempool))
        .route("/bitcoin", get(bitcoin))
        .route("/btc/{height}", get(btc))
        .route("/forks", get(forks))
        .route("/search", get(search))
        .route("/api", get(api_index))
        .route("/api/status", get(api_status))
        .route("/api/block/{id}", get(api_block))
        .route("/api/tx/{txid}", get(api_tx))
        .route("/api/name/{name}", get(api_name))
        .route("/api/proof/{name}", get(api_proof))
        .fallback(|State(app): AppState| async move {
            not_found(&app.index.read(), "There's no page here.")
        })
        .with_state(app)
}

// ---------------------------------------------------------------------------
// Formatting

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn short(s: impl Display) -> String {
    let s = s.to_string();
    if s.len() <= 20 {
        return s;
    }
    format!("{}…{}", &s[..10], &s[s.len() - 6..])
}

fn ago(time: u64) -> String {
    let secs = now().saturating_sub(time);
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3_600 => format!("{} min ago", secs / 60),
        3_600..86_400 => format!("{} h ago", secs / 3_600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

fn blocks_from(n: u64) -> String {
    match n {
        1 => "1 block".into(),
        n => format!("{n} blocks"),
    }
}

fn block_link(hash: &BlockHash) -> Html {
    html! { a.mono href={"/block/" (hash)} title=(hash) { (short(hash)) } }
}

fn height_link(height: u64) -> Html {
    html! { a href={"/block/" (height)} { (height) } }
}

fn tx_link(txid: &Hash256) -> Html {
    html! { a.mono href={"/tx/" (txid)} title=(txid) { (short(txid)) } }
}

fn key_link(key: &OwnerKey) -> Html {
    html! { a.mono href={"/key/" (key)} title=(key) { (short(key)) } }
}

fn name_link(name: &Name) -> Html {
    html! { a href={"/name/" (name)} { (name) } }
}

fn btc_height_link(height: u32) -> Html {
    html! { a href={"/btc/" (height)} { (height) } }
}

impl App {
    /// A Bitcoin transaction id, linked to the Bitcoin explorer if there is one.
    fn btc_tx(&self, txid: impl Display) -> Html {
        let text = short(&txid);
        match &self.explorer {
            Some(e) => html! { a.mono href=(e.tx(&txid)) title=(txid) rel="external" { (text) " ↗" } },
            None => html! { span.mono title=(txid) { (text) } },
        }
    }

    fn btc_block(&self, hash: impl Display) -> Html {
        let text = short(&hash);
        match &self.explorer {
            Some(e) => html! { a.mono href=(e.block(&hash)) title=(hash) rel="external" { (text) " ↗" } },
            None => html! { span.mono title=(hash) { (text) } },
        }
    }

    fn btc_outpoint(&self, outpoint: impl Display) -> Html {
        let s = outpoint.to_string();
        match &self.explorer {
            Some(e) => html! { a.mono href=(e.outpoint(&s)) title=(s) rel="external" { (short(&s)) " ↗" } },
            None => html! { span.mono title=(s) { (short(&s)) } },
        }
    }
}

fn op(tx: &Tx) -> Html {
    let (class, label) = match tx {
        Tx::Announce { .. } => ("announce", "announce"),
        Tx::Register { .. } => ("register", "register"),
        Tx::Renew { .. } => ("renew", "renew"),
        Tx::Transfer { .. } => ("transfer", "transfer"),
    };
    html! { span class={"op " (class)} { (label) } }
}

/// What a transaction did, given the block it's in.
fn effect(tx: &Tx, height: Option<u64>, d: &Data) -> Html {
    let p = d.params();
    match tx {
        Tx::Announce { .. } => match height {
            Some(h) => html! {
                "registrable by this block's builder from block " (height_link(h + p.announce_delay))
            },
            None => html! { "opens the name for registration " (blocks_from(p.announce_delay)) " later" },
        },
        Tx::Register { owner, .. } => html! {
            "to " (key_link(owner))
            @if let Some(h) = height { ", until block " (h + p.expiry_period) }
        },
        Tx::Renew { seq, .. } => html! {
            @if let Some(h) = height { "until block " (h + p.expiry_period) ", " }
            "seq " (seq)
        },
        Tx::Transfer { new_owner, seq, .. } => html! {
            "to " (key_link(new_owner)) ", seq " (seq)
        },
    }
}

fn standing_badge(s: Standing) -> Html {
    match s {
        Standing::Best => html! { span.badge.good { "best chain" } },
        Standing::Orphaned => html! { span.badge.warn { "orphaned" } },
        Standing::Invalid => html! { span.badge.bad { "invalid" } },
        Standing::Missing => html! { span.badge { "body missing" } },
    }
}

fn record_badge(r: &NameRecord, height: u64) -> Html {
    if r.is_active(height) {
        html! { span.badge.good { "active" } }
    } else {
        html! { span.badge { "expired" } }
    }
}

fn announcement_state(a: &Announcement, d: &Data) -> Html {
    let p = d.params();
    let next = d.height() + 1;
    if a.lapsed {
        html! {
            span.badge.bad { "lapsed" } " released at block " (a.released_at(p))
        }
    } else if next < a.opens_at(p) {
        html! {
            span.badge.accent { "waiting" } " registration opens at block " (a.opens_at(p))
            " (" (blocks_from(a.opens_at(p) - next)) ")"
        }
    } else {
        html! {
            span.badge.warn { "open" } " the builder's next block must register it"
        }
    }
}

fn tier_rate(rate: TierRate) -> String {
    match rate {
        TierRate::Closed { opens_at } => format!("closed until block {opens_at}"),
        TierRate::Every { blocks } => format!("1 every {blocks} blocks"),
        TierRate::PerBlock { count } => format!("{count} per block"),
    }
}

// ---------------------------------------------------------------------------
// Layout

fn page(d: &Data, title: &str, on: &str, body: Html) -> Html {
    let nav = [
        ("/blocks", "Blocks"),
        ("/bitcoin", "Bitcoin"),
        ("/names", "Names"),
        ("/announcements", "Announcements"),
        ("/mempool", "Mempool"),
        ("/forks", "Forks"),
    ];
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · namespace explorer" }
                style { (Html::from_already_escaped_const(CSS)) }
            }
            body {
                header.top {
                    div.wrap {
                        a.brand href="/" { "namespace" span { "explorer" } }
                        nav aria-label="Sections" {
                            @for (href, label) in nav {
                                a href=(href) class=[(on == href).then_some("on")] { (label) }
                            }
                        }
                        form.search action="/search" role="search" {
                            input type="search" name="q" placeholder="Name, height, hash, txid or key" aria-label="Search";
                        }
                    }
                }
                main {
                    div.wrap {
                        @if !d.ready {
                            div.notice.warn { "The explorer's node is still starting; the pages fill in as it catches up." }
                        }
                        (body)
                    }
                }
                footer {
                    div.wrap {
                        span { "Height " (d.height()) }
                        span { "Tip " span.mono title=(d.tip) { (short(d.tip)) } }
                        @if let Some((_, last)) = d.scanned { span { "Bitcoin scanned to " (last) } }
                        span { (d.peers) " peers" }
                        a href="/api" { "JSON API" }
                    }
                }
            }
        }
    }
}

fn not_found(d: &Data, why: &str) -> Response {
    let body = html! {
        h1 { "Not found" }
        p.lede { (why) }
    };
    (StatusCode::NOT_FOUND, page(d, "Not found", "", body)).into_response()
}

fn pager(base: &str, page: usize, total: usize) -> Html {
    let pages = total.div_ceil(PER_PAGE).max(1);
    let sep = if base.contains('?') { '&' } else { '?' };
    html! {
        @if pages > 1 {
            div.pager {
                span { @if page > 1 { a href={(base) (sep) "page=" (page - 1)} { "← Newer" } } }
                span.muted { "Page " (page) " of " (pages) }
                span { @if page < pages { a href={(base) (sep) "page=" (page + 1)} { "Older →" } } }
            }
        }
    }
}

fn page_of<T>(items: &[T], page: usize) -> &[T] {
    let start = (page.max(1) - 1) * PER_PAGE;
    items.get(start..).map_or(&[], |rest| &rest[..rest.len().min(PER_PAGE)])
}

#[derive(Deserialize, Default)]
struct PageQuery {
    page: Option<usize>,
}

// ---------------------------------------------------------------------------
// Pages

fn blocks_table(d: &Data, heights: impl Iterator<Item = u64>) -> Html {
    html! {
        div.table-wrap { table {
            thead { tr {
                th.n { "Height" } th { "Hash" } th { "Builder" } th.n { "Txs" }
                th { "Bitcoin block" } th { "Time" }
            } }
            tbody {
                @for h in heights {
                    @if let Some(b) = d.block_at(h) {
                        @let hash = b.hash();
                        @let anchor = d.anchor_of.get(&hash);
                        tr {
                            td.n { (height_link(h)) }
                            td { (block_link(&hash)) }
                            td { (key_link(&b.header.builder)) }
                            td.n { (b.txs.len()) }
                            td { @if let Some(a) = anchor { (btc_height_link(a.btc_height)) } }
                            td.muted { @if let Some(t) = d.time_of(&hash) { (ago(t.into())) } }
                        }
                    }
                }
            }
        } }
    }
}

fn strip(d: &Data) -> Html {
    html! {
        div.strip-wrap {
            div.strip role="img" aria-label="Recent Bitcoin blocks and the namespace blocks anchored in them" {
                @for s in d.recent_scans.iter().rev() {
                    @let class = match (s.slot, s.anchor) {
                        (_, Some(_)) => "btc anchored",
                        (Some(_), None) => "btc slot",
                        _ => "btc",
                    };
                    a class=(class) href={"/btc/" (s.btc_height)} title={"Bitcoin block " (s.btc_height) " " (s.btc_block)} {
                        (s.btc_height % 1000)
                    }
                    @match (s.slot, s.anchor) {
                        (_, Some(a)) => {
                            span.link.on {}
                            @let standing = d.standing(&a.block_hash);
                            @let label = d.on_best.get(&a.block_hash).map_or("?".to_owned(), |h| h.to_string());
                            a class={"ns " (if standing == Standing::Best { "best" } else { "side" })}
                                href={"/block/" (a.block_hash)} title={"namespace block " (a.block_hash)} { (label) }
                        }
                        (Some(_), None) => { span.link {} span.ns.empty title="Empty slot" { "–" } }
                        _ => { span.link {} span {} }
                    }
                }
            }
        }
        div.legend {
            span { i {} "Bitcoin block" }
            span { i.slot {} "holds a covenant slot" }
            span { i.anchored {} "slot filled by an anchor" }
            span { i.best {} "namespace block, best chain" }
            span { i.side {} "off the best chain" }
        }
    }
}

async fn home(State(app): AppState) -> Html {
    let d = app.index.read();
    if d.params.is_none() {
        return page(&d, "Home", "", html! { h1 { "namespace explorer" } });
    }
    let height = d.height();
    let active = d.names.values().filter(|r| r.is_active(height)).count();
    let filled = d.slots.iter().filter(|s| s.anchor.is_some()).count();
    let p = d.params();
    let body = html! {
        h1 { "namespace explorer" }
        p.lede {
            "A chain of names anchored in Bitcoin. Each namespace block is put on the chain by a Bitcoin transaction that commits to its hash, in a slot of the covenant."
        }
        div.grid {
            div.card { div.k { "Height" } div.v { (height) } div.s { "tip " span.mono title=(d.tip) { (short(d.tip)) } } }
            div.card { div.k { "Names" } div.v { (active) } div.s { (d.names.len() - active) " expired" } }
            div.card { div.k { "Announced" } div.v { (d.announcements.len()) } div.s { "waiting to register" } }
            div.card { div.k { "Mempool" } div.v { (d.mempool.len()) } div.s { "transactions" } }
            div.card { div.k { "Covenant slots" } div.v { (d.slots.len()) } div.s { (filled) " filled, " (d.slots.len() - filled) " empty" } }
            div.card {
                div.k { "Bitcoin" }
                div.v { @if let Some((_, last)) = d.scanned { (last) } @else { "–" } }
                div.s { "scanned height" }
            }
        }
        h2 { "Bitcoin and the namespace" small { "the last " (d.recent_scans.len()) " Bitcoin blocks, newest first" } }
        (strip(&d))
        h2 { "Latest blocks" small { a href="/blocks" { "all blocks →" } } }
        (blocks_table(&d, (height.saturating_sub(9).max(1)..=height).rev()))
        h2 { "Announcements" small { "how many names of each length the next block can announce" } }
        div.table-wrap { table {
            thead { tr { th { "Length" } th { "Next block" } } }
            tbody {
                @for t in 0..p.tiers() {
                    tr { td { (p.tier_lengths(t)) } td { (tier_rate(p.tier_rate(height + 1, t))) } }
                }
            }
        } }
    };
    page(&d, "Home", "", body)
}

async fn blocks(State(app): AppState, Query(q): Query<PageQuery>) -> Html {
    let d = app.index.read();
    let page_no = q.page.unwrap_or(1).max(1);
    let height = d.height() as usize;
    let start = height.saturating_sub((page_no - 1) * PER_PAGE);
    let end = start.saturating_sub(PER_PAGE);
    let body = html! {
        h1 { "Blocks" small { (height) " on the best chain" } }
        @if d.params.is_some() {
            (blocks_table(&d, ((end + 1)..=start).rev().map(|h| h as u64)))
        }
        (pager("/blocks", page_no, height))
    };
    page(&d, "Blocks", "/blocks", body)
}

fn find_block(d: &Data, id: &str) -> Option<Arc<Block>> {
    if let Ok(h) = id.parse::<u64>() {
        return d.block_at(h).cloned();
    }
    d.blocks.get(&id.parse::<Hash256>().ok()?).cloned()
}

async fn block(State(app): AppState, Path(id): Path<String>) -> Response {
    let d = app.index.read();
    let Some(b) = find_block(&d, &id) else {
        if let Ok(hash) = id.parse::<Hash256>()
            && let Some(a) = d.anchor_of.get(&hash)
        {
            let body = html! {
                h1 { "Block " small.mono { (short(hash)) } }
                p.lede { (standing_badge(Standing::Missing)) " It was anchored in Bitcoin block " (btc_height_link(a.btc_height)) ", but no node has sent its body, so it can't count. Blocks built on it don't either." }
            };
            return page(&d, "Block", "/blocks", body).into_response();
        }
        return not_found(&d, &format!("No block {id} is known."));
    };
    let hash = b.hash();
    let h = b.header.height;
    let standing = d.standing(&hash);
    let anchors: Vec<&Anchor> = d.anchors.iter().filter(|a| a.block_hash == hash).collect();
    let children: Vec<&Arc<Block>> = d.blocks.values().filter(|c| c.header.parent == hash).collect();
    let genesis = Block::genesis().hash();
    let body = html! {
        h1 { "Block " (h) " " (standing_badge(standing)) }
        @if standing == Standing::Best {
            div.pager {
                span { @if h > 1 { a href={"/block/" (h - 1)} { "← Block " (h - 1) } } }
                span { @if h < d.height() { a href={"/block/" (h + 1)} { "Block " (h + 1) " →" } } }
            }
        }
        dl.fields {
            dt { "Hash" } dd.mono { (hash) }
            dt { "Height" } dd { (h) }
            dt { "Parent" }
            dd {
                @if b.header.parent == genesis { "genesis " span.mono.muted { (short(genesis)) } }
                @else { (block_link(&b.header.parent)) " " (standing_badge(d.standing(&b.header.parent))) }
            }
            dt { "Children" }
            dd {
                @if children.is_empty() { span.muted { "none known" } }
                @for c in &children { (block_link(&c.hash())) " " (standing_badge(d.standing(&c.hash()))) " " }
            }
            dt { "Builder" } dd { a.mono href={"/key/" (b.header.builder)} { (b.header.builder) } }
            dt { "Signature" }
            dd { @if b.verify_sig() { span.badge.good { "valid" } } @else { span.badge.bad { "bad" } } }
            dt { "Transactions" } dd { (b.txs.len()) }
            dt { "Tx root" } dd.mono { (b.header.tx_root) }
            dt { "State root" } dd.mono { (b.header.state_root) }
            dt { "Version" } dd { (b.header.version) }
        }
        h2 { "Bitcoin anchor" }
        @if anchors.is_empty() {
            p.muted { "Not anchored in Bitcoin." }
        }
        @for (i, a) in anchors.iter().enumerate() {
            @if i == 1 { p.muted { "Anchored again later; only the first anchor counts." } }
            dl.fields {
                dt { "Bitcoin block" }
                dd {
                    (btc_height_link(a.btc_height)) " · " (app.btc_block(a.btc_block))
                    @if let Some(t) = d.btc_times.get(&a.btc_block) { " · " (ago((*t).into())) }
                }
                dt { "Anchor transaction" } dd { (app.btc_tx(a.txid)) }
                @if let Some(slot) = d.slot_of_btc.get(&a.btc_height).map(|i| &d.slots[*i]) {
                    dt { "Covenant slot" } dd { "#" (slot.number) " · covenant transaction " (app.btc_tx(slot.covenant_txid)) }
                }
            }
        }
        h2 { "Transactions" }
        @if b.txs.is_empty() { p.muted { "No transactions." } }
        @else {
            div.table-wrap { table {
                thead { tr { th.n { "#" } th { "Txid" } th { "Op" } th { "Name" } th { "Effect" } } }
                tbody {
                    @for (i, tx) in b.txs.iter().enumerate() {
                        tr {
                            td.n { (i) }
                            td { (tx_link(&tx.txid())) }
                            td { (op(tx)) }
                            td { (name_link(tx.name())) }
                            td { (effect(tx, Some(h), &d)) }
                        }
                    }
                }
            } }
        }
    };
    page(&d, &format!("Block {h}"), "/blocks", body).into_response()
}

async fn tx(State(app): AppState, Path(txid): Path<String>) -> Response {
    let d = app.index.read();
    let Ok(id) = txid.parse::<Hash256>() else {
        return not_found(&d, "That isn't a transaction id.");
    };
    let (tx, loc) = if let Some(loc) = d.txs.get(&id) {
        (d.blocks[&loc.block].txs[loc.pos].clone(), Some(*loc))
    } else if let Some(tx) = d.mempool.iter().find(|t| t.txid() == id) {
        (tx.clone(), None)
    } else {
        return not_found(&d, &format!("No transaction {txid} on the best chain or in the mempool."));
    };
    let body = html! {
        h1 { "Transaction " (op(&tx)) }
        dl.fields {
            dt { "Txid" } dd.mono { (id) }
            dt { "Status" }
            dd {
                @match loc {
                    Some(l) => { span.badge.good { "confirmed" } " in block " (height_link(l.height)) ", position " (l.pos) }
                    None => { span.badge.accent { "mempool" } " waiting for a block" }
                }
            }
            dt { "Name" } dd { (name_link(tx.name())) }
            @match &tx {
                Tx::Announce { .. } => {}
                Tx::Register { owner, .. } => { dt { "Owner" } dd { a.mono href={"/key/" (owner)} { (owner) } } }
                Tx::Renew { seq, sig, .. } => {
                    dt { "Seq" } dd { (seq) }
                    dt { "Owner signature" } dd.mono { (hex::encode(sig.to_bytes())) }
                }
                Tx::Transfer { new_owner, seq, sig, .. } => {
                    dt { "New owner" } dd { a.mono href={"/key/" (new_owner)} { (new_owner) } }
                    dt { "Seq" } dd { (seq) }
                    dt { "Owner signature" } dd.mono { (hex::encode(sig.to_bytes())) }
                }
            }
            dt { "Effect" } dd { (effect(&tx, loc.map(|l| l.height), &d)) }
            @if let Some(l) = loc {
                dt { "Built by" } dd { (key_link(&d.blocks[&l.block].header.builder)) }
            }
            dt { "Encoded" } dd.mono { (hex::encode(namespace_core::Encode::to_bytes(&tx))) }
        }
    };
    page(&d, "Transaction", "", body).into_response()
}

#[derive(Deserialize, Default)]
struct NamesQuery {
    page: Option<usize>,
    q: Option<String>,
    show: Option<String>,
}

async fn names(State(app): AppState, Query(q): Query<NamesQuery>) -> Html {
    let d = app.index.read();
    let height = d.height();
    let filter = q.q.as_deref().unwrap_or("").trim().to_lowercase();
    let show = q.show.as_deref().unwrap_or("active");
    let rows: Vec<(&Name, &NameRecord)> = d
        .names
        .iter()
        .filter(|(n, _)| n.as_str().contains(&filter))
        .filter(|(_, r)| match show {
            "expired" => !r.is_active(height),
            "all" => true,
            _ => r.is_active(height),
        })
        .collect();
    let page_no = q.page.unwrap_or(1).max(1);
    let base = format!("/names?show={show}&q={filter}");
    let body = html! {
        h1 { "Names" small { (rows.len()) " " (show) } }
        form.pager method="get" action="/names" {
            span {
                @for s in ["active", "expired", "all"] {
                    @if s == show { strong { (s) } } @else { a href={"/names?show=" (s) "&q=" (filter)} { (s) } }
                    " "
                }
            }
            input type="hidden" name="show" value=(show);
            input type="search" name="q" value=(filter) placeholder="Filter names" aria-label="Filter names";
        }
        div.table-wrap { table {
            thead { tr { th { "Name" } th { "Owner" } th.n { "Registered" } th.n { "Expires" } th { "Status" } } }
            tbody {
                @for (n, r) in page_of(&rows, page_no) {
                    tr {
                        td { (name_link(n)) }
                        td { (key_link(&r.owner)) }
                        td.n { (height_link(r.registered_at)) }
                        td.n {
                            (r.expires_at)
                            @if r.is_active(height) { span.muted { " (in " (blocks_from(r.expires_at - height)) ")" } }
                        }
                        td { (record_badge(r, height)) }
                    }
                }
            }
        } }
        (pager(&base, page_no, rows.len()))
    };
    page(&d, "Names", "/names", body)
}

fn history_table(d: &Data, events: &[Event], with_name: bool) -> Html {
    html! {
        div.table-wrap { table {
            thead { tr {
                th.n { "Block" } @if with_name { th { "Name" } } th { "Op" } th { "Effect" } th { "Txid" } th { "Builder" }
            } }
            tbody {
                @for e in events.iter().rev() {
                    tr {
                        td.n { (height_link(e.height)) }
                        @if with_name { td { (name_link(e.tx.name())) } }
                        td { (op(&e.tx)) }
                        td { (effect(&e.tx, Some(e.height), d)) }
                        td { (tx_link(&e.txid)) }
                        td { (key_link(&e.builder)) }
                    }
                }
            }
        } }
    }
}

async fn name(State(app): AppState, Path(raw): Path<String>) -> Response {
    let parsed = Name::new(&raw.to_lowercase());
    let (body, owner) = {
        let d = app.index.read();
        let Ok(name) = parsed else {
            return not_found(&d, &format!("{raw:?} isn't a valid name: names are 1–63 characters of a-z, 0-9 and '-', not starting or ending with '-'."));
        };
        if d.params.is_none() {
            return not_found(&d, "The explorer is still starting.");
        }
        let height = d.height();
        let p = d.params();
        let record = d.names.get(&name);
        let announcement = d.announcements.get(&name);
        let pending: Vec<&Tx> = d.mempool.iter().filter(|t| t.name() == &name).collect();
        let events = d.history.get(&name).map_or(&[][..], Vec::as_slice);
        let tier = p.tier(name.as_str().len());
        let body = html! {
            h1 {
                (name) " "
                @match (record, announcement) {
                    (Some(r), _) => (record_badge(r, height)),
                    (None, Some(_)) => span.badge.accent { "announced" },
                    (None, None) => span.badge { "available" },
                }
            }
            @if let Some(r) = record {
                dl.fields {
                    dt { "Owner" } dd { a.mono href={"/key/" (r.owner)} { (r.owner) } }
                    dt { "Registered" } dd { "block " (height_link(r.registered_at)) }
                    dt { "Expires" }
                    dd {
                        "block " (r.expires_at)
                        @if r.is_active(height) { span.muted { " · in " (blocks_from(r.expires_at - height)) } }
                        @else { span.muted { " · " (blocks_from(height - r.expires_at)) " ago" } }
                    }
                    dt { "Next seq" } dd { (r.seq) }
                    dt { "Proof" } dd { a href={"/api/proof/" (name)} { "against the tip's state root (JSON)" } }
                }
            }
            @if let Some(a) = announcement {
                h2 { "Announcement" }
                dl.fields {
                    dt { "Announced" } dd { "block " (height_link(a.announced_at)) }
                    dt { "Builder" } dd { a.mono href={"/key/" (a.builder)} { (a.builder) } " " span.muted { "only its blocks can register the name" } }
                    dt { "Status" } dd { (announcement_state(a, &d)) }
                    @if !a.lapsed {
                        dt { "Released" } dd { "block " (a.released_at(p)) span.muted { ", if it isn't registered by then" } }
                    }
                }
            }
            @if record.is_none_or(|r| !r.is_active(height)) && announcement.is_none() {
                p.lede {
                    "Nobody holds " strong { (name) } " now. Names of " (name.as_str().len()) " characters: "
                    (tier_rate(p.tier_rate(height + 1, tier))) " can be announced in the next block."
                }
            }
            @if record.is_some_and(|r| r.is_active(height)) {
                h2 { "Records" small { "published by the owner with pkarr" } }
                div #records { "{{records}}" }
            }
            @if !pending.is_empty() {
                h2 { "In the mempool" }
                div.table-wrap { table {
                    thead { tr { th { "Op" } th { "Effect" } th { "Txid" } } }
                    tbody { @for t in &pending { tr { td { (op(t)) } td { (effect(t, None, &d)) } td { (tx_link(&t.txid())) } } } }
                } }
            }
            h2 { "History" small { (events.len()) " transactions" } }
            @if events.is_empty() { p.muted { "No transactions on this name on the best chain." } }
            @else { (history_table(&d, events, false)) }
        };
        let owner = record.filter(|r| r.is_active(height)).map(|r| r.owner);
        (page(&d, name.as_str(), "/names", body), owner)
    };
    let Some(owner) = owner else {
        return body.into_response();
    };
    let records = match app.resolver.lookup(&owner).await {
        Lookup::Found { records, signed_at } => html! {
            div.table-wrap { table.records {
                thead { tr { th { "Name" } th { "Type" } th { "Value" } th.n { "TTL" } } }
                tbody {
                    @for r in &records {
                        tr { td { (r.name) } td { (r.kind) } td.wrap-ok { (r.value) } td.n { (r.ttl) } }
                    }
                }
            } }
            p.muted { "Signed " (ago(signed_at)) ". " code { "@" } " is the name itself." }
        },
        Lookup::NotFound => html! { p.muted { "The owner hasn't published any records." } },
        Lookup::Failed(e) => html! { p.muted { "Couldn't look the records up: " (e) } },
    };
    // The page is rendered before the lookup, so the index isn't locked
    // while waiting for the network.
    let page = body
        .into_string()
        .replacen("{{records}}", &records.into_string(), 1);
    Html::from_already_escaped(page).into_response()
}

async fn key(State(app): AppState, Path(raw): Path<String>) -> Response {
    let d = app.index.read();
    let Ok(key) = OwnerKey::from_str(&raw) else {
        return not_found(&d, "That isn't a key: keys are Ed25519 keys in z-base-32.");
    };
    let height = d.height();
    let owned: Vec<(&Name, &NameRecord)> = d
        .names
        .iter()
        .filter(|(_, r)| r.owner == key && r.is_active(height))
        .collect();
    let built = d.built.get(&key).map_or(&[][..], Vec::as_slice);
    let held: Vec<(&Name, &Announcement)> =
        d.announcements.iter().filter(|(_, a)| a.builder == key).collect();
    let mut events: Vec<Event> = d
        .history
        .values()
        .flatten()
        .filter(|e| match &e.tx {
            Tx::Register { owner, .. } => *owner == key,
            Tx::Transfer { new_owner, .. } => *new_owner == key,
            _ => false,
        })
        .cloned()
        .collect();
    events.sort_by_key(|e| e.height);
    let is_us = d.ready && app.index.node().builder_key() == key;
    let body = html! {
        h1 { "Key" }
        p.mono { (key) }
        @if is_us { p.muted { "This is the explorer's own node's builder key." } }
        div.grid {
            div.card { div.k { "Names owned" } div.v { (owned.len()) } }
            div.card { div.k { "Blocks built" } div.v { (built.len()) } }
            div.card { div.k { "Announcements held" } div.v { (held.len()) } }
        }
        @if !owned.is_empty() {
            h2 { "Names owned" }
            div.table-wrap { table {
                thead { tr { th { "Name" } th.n { "Registered" } th.n { "Expires" } } }
                tbody { @for (n, r) in &owned { tr { td { (name_link(n)) } td.n { (height_link(r.registered_at)) } td.n { (r.expires_at) } } } }
            } }
        }
        @if !held.is_empty() {
            h2 { "Announcements held" small { "names only this builder can register" } }
            div.table-wrap { table {
                thead { tr { th { "Name" } th.n { "Announced" } th { "Status" } } }
                tbody { @for (n, a) in &held { tr { td { (name_link(n)) } td.n { (height_link(a.announced_at)) } td { (announcement_state(a, &d)) } } } }
            } }
        }
        @if !built.is_empty() {
            h2 { "Blocks built" small { "the latest " (built.len().min(PER_PAGE)) } }
            (blocks_table(&d, built.iter().rev().take(PER_PAGE).copied()))
        }
        @if !events.is_empty() {
            h2 { "Names given to this key" }
            (history_table(&d, &events, true))
        }
    };
    page(&d, "Key", "", body).into_response()
}

async fn announcements(State(app): AppState) -> Html {
    let d = app.index.read();
    let mut rows: Vec<(&Name, &Announcement)> = d.announcements.iter().collect();
    rows.sort_by_key(|(_, a)| std::cmp::Reverse(a.announced_at));
    let body = html! {
        h1 { "Announcements" small { (rows.len()) " pending" } }
        p.lede { "A name is announced first, and only the builder of the announcing block can register it, once the delay has passed. Its first block from then on must, or the announcement lapses and the name is released later." }
        @if d.params.is_some() {
            div.table-wrap { table {
                thead { tr { th { "Name" } th.n { "Announced" } th { "Builder" } th { "Status" } } }
                tbody {
                    @for (n, a) in &rows {
                        tr {
                            td { (name_link(n)) }
                            td.n { (height_link(a.announced_at)) }
                            td { (key_link(&a.builder)) }
                            td { (announcement_state(a, &d)) }
                        }
                    }
                }
            } }
        }
    };
    page(&d, "Announcements", "/announcements", body)
}

async fn mempool(State(app): AppState) -> Html {
    let d = app.index.read();
    let body = html! {
        h1 { "Mempool" small { (d.mempool.len()) " transactions" } }
        p.lede { "Transactions this node has seen that aren't in a block yet. Miners keep their own pools, with what users pay them." }
        @if d.params.is_some() && !d.mempool.is_empty() {
            div.table-wrap { table {
                thead { tr { th { "Txid" } th { "Op" } th { "Name" } th { "Effect" } } }
                tbody {
                    @for t in &d.mempool {
                        tr { td { (tx_link(&t.txid())) } td { (op(t)) } td { (name_link(t.name())) } td { (effect(t, None, &d)) } }
                    }
                }
            } }
        }
    };
    page(&d, "Mempool", "/mempool", body)
}

async fn bitcoin(State(app): AppState, Query(q): Query<PageQuery>) -> Html {
    let d = app.index.read();
    let slots: Vec<_> = d.slots.iter().rev().collect();
    let filled = slots.iter().filter(|s| s.anchor.is_some()).count();
    let page_no = q.page.unwrap_or(1).max(1);
    let body = html! {
        h1 { "Bitcoin" }
        p.lede {
            "The covenant is a chain of pre-signed Bitcoin transactions, each spendable only by the next, at most one every "
            (namespace_core::anchor::COVENANT_DELAY) " Bitcoin blocks. Each one is a slot: whoever spends its anchor output with a commitment to a namespace block puts that block on the chain."
        }
        dl.fields {
            dt { "Covenant start" }
            dd { @if let Some(s) = d.covenant_start { (app.btc_outpoint(s)) } " · confirmed in " (btc_height_link(d.covenant_start_height)) }
            dt { "Next covenant output" } dd { @if let Some(o) = d.covenant_outpoint { (app.btc_outpoint(o)) } }
            dt { "Scanned" } dd { @if let Some((a, b)) = d.scanned { "Bitcoin blocks " (a) "–" (b) } }
            dt { "Slots" } dd { (slots.len()) " · " (filled) " filled · " (slots.len() - filled) " empty" }
        }
        h2 { "Slots" small { "newest first" } }
        div.table-wrap { table {
            thead { tr {
                th.n { "Slot" } th.n { "Bitcoin block" } th { "Covenant tx" } th { "Anchor tx" } th { "Namespace block" } th { "Time" }
            } }
            tbody {
                @for s in page_of(&slots, page_no) {
                    tr {
                        td.n { "#" (s.number) }
                        td.n { (btc_height_link(s.btc_height)) }
                        td { (app.btc_tx(s.covenant_txid)) }
                        @match s.anchor {
                            Some(a) => {
                                td { (app.btc_tx(a.txid)) }
                                td {
                                    @if let Some(h) = d.on_best.get(&a.block_hash) { (height_link(*h)) " " }
                                    @else { (block_link(&a.block_hash)) " " }
                                    (standing_badge(d.standing(&a.block_hash)))
                                }
                                td.muted { @if let Some(t) = d.btc_times.get(&a.btc_block) { (ago((*t).into())) } }
                            }
                            None => { td.muted { "–" } td.muted { "empty slot" } td {} }
                        }
                    }
                }
            }
        } }
        (pager("/bitcoin", page_no, slots.len()))
    };
    page(&d, "Bitcoin", "/bitcoin", body)
}

async fn btc(State(app): AppState, Path(height): Path<u32>) -> Response {
    let d = app.index.read();
    let slot = d.slot_of_btc.get(&height).map(|i| d.slots[*i]);
    let scanned = d.scanned.is_some_and(|(a, b)| (a..=b).contains(&height));
    if !scanned {
        return not_found(&d, &format!("Bitcoin block {height} hasn't been scanned: the covenant started at {}.", d.covenant_start_height));
    }
    let body = html! {
        h1 { "Bitcoin block " (height) }
        div.pager {
            span { a href={"/btc/" (height.saturating_sub(1))} { "← " (height.saturating_sub(1)) } }
            span { a href={"/btc/" (height + 1)} { (height + 1) " →" } }
        }
        @match slot {
            None => p.lede { "No covenant transaction confirmed in this block, so it holds no slot." },
            Some(s) => {
                dl.fields {
                    dt { "Block" } dd { (app.btc_block(s.btc_block)) }
                    dt { "Slot" } dd { "#" (s.number) }
                    dt { "Covenant transaction" } dd { (app.btc_tx(s.covenant_txid)) }
                    @match s.anchor {
                        Some(a) => {
                            dt { "Anchor transaction" } dd { (app.btc_tx(a.txid)) }
                            dt { "Namespace block" }
                            dd {
                                @if let Some(h) = d.on_best.get(&a.block_hash) { "height " (height_link(*h)) " · " }
                                (block_link(&a.block_hash)) " " (standing_badge(d.standing(&a.block_hash)))
                            }
                            @if let Some(t) = d.btc_times.get(&a.btc_block) { dt { "Time" } dd { (ago((*t).into())) } }
                        }
                        None => { dt { "Anchor" } dd.muted { "none: the slot went unused" } }
                    }
                }
            }
        }
    };
    page(&d, &format!("Bitcoin block {height}"), "/bitcoin", body).into_response()
}

async fn forks(State(app): AppState) -> Html {
    let d = app.index.read();
    let side = d.side_blocks();
    let body = html! {
        h1 { "Forks" small { (side.len()) " anchored blocks off the best chain" } }
        p.lede { "Every anchored block names its own parent, so anchored blocks form a tree. The best chain is the highest one whose bodies are known and valid, ties going to the earliest anchor. These are the rest." }
        @if !side.is_empty() {
            div.table-wrap { table {
                thead { tr { th { "Block" } th.n { "Height" } th { "Parent" } th { "Builder" } th.n { "Bitcoin block" } th { "Standing" } } }
                tbody {
                    @for a in &side {
                        @let b = d.blocks.get(&a.block_hash);
                        tr {
                            td { (block_link(&a.block_hash)) }
                            td.n { @if let Some(b) = b { (b.header.height) } }
                            td { @if let Some(b) = b { (block_link(&b.header.parent)) } }
                            td { @if let Some(b) = b { (key_link(&b.header.builder)) } }
                            td.n { (btc_height_link(a.btc_height)) }
                            td { (standing_badge(d.standing(&a.block_hash))) }
                        }
                    }
                }
            } }
        }
    };
    page(&d, "Forks", "/forks", body)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

async fn search(State(app): AppState, Query(SearchQuery { q }): Query<SearchQuery>) -> Response {
    let d = app.index.read();
    let q = q.trim();
    let lower = q.to_lowercase();
    if lower.parse::<u64>().is_ok() {
        return Redirect::to(&format!("/block/{lower}")).into_response();
    }
    if let Ok(hash) = lower.parse::<Hash256>() {
        if d.blocks.contains_key(&hash) || d.anchor_of.contains_key(&hash) {
            return Redirect::to(&format!("/block/{hash}")).into_response();
        }
        if d.txs.contains_key(&hash) || d.mempool.iter().any(|t| t.txid() == hash) {
            return Redirect::to(&format!("/tx/{hash}")).into_response();
        }
    }
    if let Ok(txid) = lower.parse::<bitcoin::Txid>() {
        if let Some(a) = d.anchors.iter().find(|a| a.txid == txid) {
            return Redirect::to(&format!("/btc/{}", a.btc_height)).into_response();
        }
        if let Some(s) = d.slots.iter().find(|s| s.covenant_txid == txid) {
            return Redirect::to(&format!("/btc/{}", s.btc_height)).into_response();
        }
    }
    if let Ok(hash) = lower.parse::<bitcoin::BlockHash>()
        && let Some(s) = d.slots.iter().find(|s| s.btc_block == hash)
    {
        return Redirect::to(&format!("/btc/{}", s.btc_height)).into_response();
    }
    if let Ok(name) = Name::new(&lower) {
        // A 52-character name could also be a key; a name with history wins.
        let known = d.names.contains_key(&name)
            || d.announcements.contains_key(&name)
            || d.history.contains_key(&name);
        if known || OwnerKey::from_str(q).is_err() {
            return Redirect::to(&format!("/name/{name}")).into_response();
        }
    }
    if let Ok(key) = OwnerKey::from_str(q) {
        return Redirect::to(&format!("/key/{key}")).into_response();
    }
    not_found(&d, &format!("Nothing matches {q:?}: try a name, a block height or hash, a transaction id, a Bitcoin txid or a key."))
}

// ---------------------------------------------------------------------------
// JSON API

async fn api_index(State(app): AppState) -> Html {
    let d = app.index.read();
    let routes = [
        ("/api/status", "height, tip, counts and the covenant's progress"),
        ("/api/block/{height or hash}", "a block, where it stands, and its anchor"),
        ("/api/tx/{txid}", "a transaction and where it is"),
        ("/api/name/{name}", "a name's record, announcement and history"),
        ("/api/proof/{name}", "a proof of a name's record against the tip's state root"),
    ];
    let body = html! {
        h1 { "JSON API" }
        div.table-wrap { table {
            thead { tr { th { "Path" } th { "Returns" } } }
            tbody { @for (path, what) in routes { tr { td.mono { (path) } td { (what) } } } }
        } }
    };
    page(&d, "API", "", body)
}

fn api_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn standing_str(s: Standing) -> &'static str {
    match s {
        Standing::Best => "best",
        Standing::Orphaned => "orphaned",
        Standing::Invalid => "invalid",
        Standing::Missing => "missing",
    }
}

async fn api_status(State(app): AppState) -> Response {
    let d = app.index.read();
    let height = d.height();
    Json(json!({
        "ready": d.ready,
        "height": height,
        "tip": d.tip,
        "state_root": d.state_root,
        "names": d.names.values().filter(|r| r.is_active(height)).count(),
        "expired_names": d.names.values().filter(|r| !r.is_active(height)).count(),
        "announcements": d.announcements.len(),
        "mempool": d.mempool.len(),
        "slots": d.slots.len(),
        "filled_slots": d.slots.iter().filter(|s| s.anchor.is_some()).count(),
        "orphaned_blocks": d.side_blocks().len(),
        "scanned": d.scanned,
        "covenant_start": d.covenant_start.map(|o| o.to_string()),
        "covenant_outpoint": d.covenant_outpoint.map(|o| o.to_string()),
        "peers": d.peers,
        "endpoint_id": d.endpoint_id,
    }))
    .into_response()
}

async fn api_block(State(app): AppState, Path(id): Path<String>) -> Response {
    let d = app.index.read();
    let Some(b) = find_block(&d, &id) else {
        return api_error(StatusCode::NOT_FOUND, "unknown block");
    };
    let hash = b.hash();
    Json(json!({
        "hash": hash,
        "standing": standing_str(d.standing(&hash)),
        "header": b.header,
        "sig": b.sig,
        "txs": b.txs.iter().map(|t| json!({ "txid": t.txid(), "tx": t })).collect::<Vec<_>>(),
        "anchor": d.anchor_of.get(&hash),
        "btc_time": d.time_of(&hash),
    }))
    .into_response()
}

async fn api_tx(State(app): AppState, Path(txid): Path<String>) -> Response {
    let d = app.index.read();
    let Ok(id) = txid.parse::<Hash256>() else {
        return api_error(StatusCode::BAD_REQUEST, "not a txid");
    };
    if let Some(loc) = d.txs.get(&id) {
        let tx = &d.blocks[&loc.block].txs[loc.pos];
        return Json(json!({ "txid": id, "tx": tx, "block": loc.block, "height": loc.height, "pos": loc.pos }))
            .into_response();
    }
    if let Some(tx) = d.mempool.iter().find(|t| t.txid() == id) {
        return Json(json!({ "txid": id, "tx": tx, "mempool": true })).into_response();
    }
    api_error(StatusCode::NOT_FOUND, "unknown transaction")
}

async fn api_name(State(app): AppState, Path(raw): Path<String>) -> Response {
    let d = app.index.read();
    let Ok(name) = Name::new(&raw) else {
        return api_error(StatusCode::BAD_REQUEST, "not a valid name");
    };
    let record = d.names.get(&name);
    let history: Vec<_> = d
        .history
        .get(&name)
        .into_iter()
        .flatten()
        .map(|e| json!({ "height": e.height, "block": e.block, "txid": e.txid, "builder": e.builder, "tx": e.tx }))
        .collect();
    Json(json!({
        "name": name,
        "height": d.height(),
        "record": record,
        "active": record.is_some_and(|r| r.is_active(d.height())),
        "announcement": d.announcements.get(&name),
        "history": history,
    }))
    .into_response()
}

async fn api_proof(State(app): AppState, Path(raw): Path<String>) -> Response {
    let Ok(name) = Name::new(&raw) else {
        return api_error(StatusCode::BAD_REQUEST, "not a valid name");
    };
    let chain = app.index.node().chain();
    let state = chain.state();
    Json(json!({
        "tip": state.tip(),
        "height": state.height(),
        "state_root": state.state_root(),
        "proof": state.prove_name(&name),
    }))
    .into_response()
}
