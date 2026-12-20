//! A name's DNS records, which its owner publishes with pkarr. The chain
//! only says which key owns a name; the records are the apex of that key's
//! pkarr zone, and `www` in the zone is `www.<name>`.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use namespace_core::OwnerKey;
use pkarr::dns::rdata::RData;
use pkarr::{Client, ResolvePolicy, SignedPacket};

/// How long a lookup is reused for.
const CACHE_FOR: Duration = Duration::from_secs(60);
/// How long a page waits for the DHT and the relays.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct Record {
    /// Relative to the name: `@` for the name itself.
    pub name: String,
    pub kind: String,
    pub value: String,
    pub ttl: u32,
}

#[derive(Clone, Debug)]
pub enum Lookup {
    Found {
        records: Vec<Record>,
        /// When the owner signed them, in seconds since the epoch.
        signed_at: u64,
    },
    NotFound,
    Failed(String),
}

pub struct Resolver {
    client: Client,
    cache: Mutex<HashMap<OwnerKey, (Instant, Lookup)>>,
}

impl Resolver {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            client: Client::builder().build()?,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub async fn lookup(&self, owner: &OwnerKey) -> Lookup {
        if let Some((at, lookup)) = self.cache.lock().expect("cache lock").get(owner)
            && at.elapsed() < CACHE_FOR
        {
            return lookup.clone();
        }
        let resolved = tokio::time::timeout(
            TIMEOUT,
            self.client
                .resolve(&owner.to_pkarr(), ResolvePolicy::NetworkOnly),
        )
        .await;
        let lookup = match resolved {
            Ok(Ok(packet)) => Lookup::Found {
                records: records(&packet),
                signed_at: packet.timestamp().as_u64() / 1_000_000,
            },
            Ok(Err(pkarr::errors::ResolveError::NotFound)) => Lookup::NotFound,
            Ok(Err(e)) => Lookup::Failed(e.to_string()),
            Err(_) => Lookup::Failed("timed out".into()),
        };
        let mut cache = self.cache.lock().expect("cache lock");
        cache.retain(|_, (at, _)| at.elapsed() < CACHE_FOR);
        cache.insert(*owner, (Instant::now(), lookup.clone()));
        lookup
    }
}

fn records(packet: &SignedPacket) -> Vec<Record> {
    let origin = packet.public_key().to_z32();
    packet
        .all_resource_records()
        .map(|rr| {
            let full = rr.name.to_string();
            let name = match full.strip_suffix(&origin) {
                Some("") => "@".to_owned(),
                Some(sub) => sub.trim_end_matches('.').to_owned(),
                None => full,
            };
            let (kind, value) = match &rr.rdata {
                RData::A(a) => ("A".into(), Ipv4Addr::from(a.address).to_string()),
                RData::AAAA(a) => ("AAAA".into(), Ipv6Addr::from(a.address).to_string()),
                RData::CNAME(c) => ("CNAME".into(), c.0.to_string()),
                RData::TXT(t) => ("TXT".into(), String::try_from(t.clone()).unwrap_or_default()),
                other => (format!("{:?}", other.type_code()), "…".into()),
            };
            Record {
                name,
                kind,
                value,
                ttl: rr.ttl,
            }
        })
        .collect()
}
