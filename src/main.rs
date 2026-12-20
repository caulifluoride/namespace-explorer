//! A block explorer for a namespace chain. It runs a node of its own, keeps
//! an index of what the node knows (see [`index`]), and serves it as web
//! pages and a small JSON API (see [`pages`]).

mod index;
mod pages;
mod records;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use namespace_client::Explorer;
use namespace_node::Bitcoin;
use namespace_node::args::{NodeArgs, params, parse_network};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::index::Index;

#[derive(Parser)]
#[command(
    name = "namespace-explorer",
    about = "Block explorer for a namespace chain, with its own node"
)]
struct Args {
    /// The Bitcoin network: bitcoin, signet (or mutinynet, a signet),
    /// testnet4 or regtest. Every one but bitcoin gets the small test
    /// parameters.
    #[arg(long, default_value_t = bitcoin::Network::Bitcoin, value_parser = parse_network)]
    network: bitcoin::Network,
    /// Where to serve the explorer.
    #[arg(long, default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
    /// A Bitcoin block explorer to link to, such as `https://mutinynet.com`.
    /// Worked out from `--bitcoin-url` when that's an Esplora API.
    #[arg(long)]
    bitcoin_explorer: Option<String>,
    #[command(flatten)]
    node: NodeArgs,
}

/// How often the index catches up with the node.
const REFRESH: Duration = Duration::from_secs(2);

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,iroh=warn".into()),
        )
        .init();
    let args = Args::parse();
    let config = args.node.config(params(args.network))?;
    let explorer = match (&args.bitcoin_explorer, &config.bitcoin) {
        (Some(url), _) => Some(Explorer::from_esplora(url)),
        (None, Bitcoin::Esplora { url }) => Some(Explorer::from_esplora(url)),
        (None, Bitcoin::Core { .. }) => None,
    };
    let times_path = config.data_dir.join("explorer-btc-times.json");
    let bitcoin = config.bitcoin.clone();

    let running = namespace_node::start(config).await?;
    let index = Arc::new(Index::new(running.node.clone(), times_path));

    let refresher = index.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(REFRESH);
        loop {
            tick.tick().await;
            let index = refresher.clone();
            match tokio::task::spawn_blocking(move || index.refresh()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => warn!(error = %e, "refreshing the index"),
                Err(e) => warn!(error = %e, "refresh task failed"),
            }
        }
    });
    tokio::spawn(index::fetch_times(index.clone(), bitcoin));

    let app = pages::router(pages::App::new(index, explorer)?);
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    info!(addr = %listener.local_addr()?, "explorer listening");
    tokio::select! {
        r = axum::serve(listener, app) => r?,
        r = tokio::signal::ctrl_c() => r?,
    }
    info!("shutting down");
    running.stop().await
}
