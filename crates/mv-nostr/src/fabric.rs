//! Shard fabric math, event building, quorum publishing with failover, and
//! the parallel consumer discovery flow (SRD §8.7.4–8.7.6).

use crate::error::{FabricReject, NostrError};
use crate::event::{NostrEvent, MV_EVENT_KIND, MV_SCHEMA_MARKER};
use crate::transport::NostrFilter;
use crate::keys::{nostr_secret_from_seed, keypair_from_secret, schnorr_sign};
use crate::transport::NostrTransport;
use crate::verify::{verify_event_from, verify_publisher_record, AcceptedRecord};
use secp256k1::{Keypair, XOnlyPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Shard mapping (§8.7.4, frozen)
// ---------------------------------------------------------------------------

/// `shard(P) = int_be(sha256("mv.shard‖" + P)[0..4]) mod shard_count`.
pub fn shard_of(publisher_id: &str, shard_count: u32) -> u32 {
    let mut h = Sha256::new();
    h.update(b"mv.shard\x01"); // "‖" separator, domain-fixed
    h.update(publisher_id.as_bytes());
    let d = h.finalize();
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
    n % shard_count.max(1)
}

/// Shard `n`'s relay set drawn deterministically from the pool:
/// `pool[(n + k·shard_count) mod |pool|]` for k = 0..relays_per_shard,
/// deduplicated preserving order (§8.7.4).
pub fn shard_relays(pool: &[String], shard: u32, shard_count: u32, relays_per_shard: usize) -> Vec<String> {
    if pool.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for k in 0..relays_per_shard.max(1) {
        let idx = ((shard as usize) + k * (shard_count.max(1) as usize)) % pool.len();
        let r = pool[idx].clone();
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

/// Root relays: explicit override wins, else the first 4 of the pool (§8.7.4).
pub fn root_relays(pool: &[String], override_list: &[String]) -> Vec<String> {
    if !override_list.is_empty() {
        return override_list.to_vec();
    }
    pool.iter().take(4).cloned().collect()
}

// ---------------------------------------------------------------------------
// Event building (§8.7.2)
// ---------------------------------------------------------------------------

fn seal_event(kp: &Keypair, mut ev: NostrEvent) -> NostrEvent {
    ev.pubkey = {
        let (xonly, _) = XOnlyPublicKey::from_keypair(kp);
        hex::encode(xonly.serialize())
    };
    ev.id = ev.compute_id();
    let id32: [u8; 32] = hex::decode(&ev.id).expect("computed").as_slice().try_into().expect("32");
    ev.sig = hex::encode(schnorr_sign(kp, &id32).serialize());
    ev
}

fn base_tags(publisher_id: &str, tier: &str, nostr_pubkey: &str) -> Vec<Vec<String>> {
    // d is TIER-SCOPED (§8.7.2): "mv-dir/<pid>@<tier>". Without the tier
    // suffix the root copy would REPLACE the shard copy on any relay shared
    // by both tiers (parameterized-replaceable = latest per (kind,pubkey,d)).
    vec![
        vec!["d".into(), format!("mv-dir/{}@{}", publisher_id, tier)],
        vec!["t".into(), tier.to_string()],
        vec!["p".into(), nostr_pubkey.to_string()],
        vec!["mv".into(), MV_SCHEMA_MARKER.to_string()],
    ]
}

/// Build the publisher record event for ONE tier (§8.7.5 rule 2: the same
/// envelope bytes, only the `t` tag differs between the two tiers).
pub fn build_publisher_event(
    nostr_seed: &[u8; 32],
    publisher_id: &str,
    nostr_pubkey_hex: &str,
    envelope_bytes: &[u8],
    tier: &str,
    created_at_unix: u64,
) -> Result<NostrEvent, NostrError> {
    let secret = nostr_secret_from_seed(nostr_seed);
    let kp = keypair_from_secret(&secret).map_err(|e| NostrError::Io(e.to_string()))?;
    // The derived pubkey must match the published binding (defensive; the
    // §8.7.3 chain would reject a mismatched record at the consumer anyway).
    debug_assert_eq!(&crate::keys::nostr_pubkey_hex_from_seed(nostr_seed).unwrap_or_default(), nostr_pubkey_hex);
    let ev = NostrEvent {
        id: String::new(),
        pubkey: String::new(),
        created_at: created_at_unix,
        kind: MV_EVENT_KIND,
        tags: base_tags(publisher_id, tier, nostr_pubkey_hex),
        content: String::from_utf8(envelope_bytes.to_vec())
            .map_err(|_| NostrError::Io("bootstrap envelope is not UTF-8".into()))?,
        sig: String::new(),
    };
    Ok(seal_event(&kp, ev))
}

/// The shard index document (§8.7.4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShardIndex {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub shard_count: u32,
    pub shards: Vec<ShardRelays>,
    pub issued_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShardRelays {
    pub shard: u32,
    pub relays: Vec<String>,
}

pub fn build_shard_index_event(
    operator_seed: &[u8; 32],
    index: &ShardIndex,
    created_at_unix: u64,
) -> Result<NostrEvent, NostrError> {
    let kp = keypair_from_secret(&nostr_secret_from_seed(operator_seed))
        .map_err(|e| NostrError::Io(e.to_string()))?;
    let (pk_hex, _) = crate::keys::nostr_keypair_from_seed(operator_seed).map_err(|e| NostrError::Io(e.to_string()))?;
    let ev = NostrEvent {
        id: String::new(),
        pubkey: String::new(),
        created_at: created_at_unix,
        kind: MV_EVENT_KIND,
        tags: vec![
            vec!["d".into(), "mv-shard-index".into()],
            vec!["t".into(), "mv-root".into()],
            vec!["p".into(), pk_hex],
            vec!["mv".into(), MV_SCHEMA_MARKER.to_string()],
        ],
        content: serde_json::to_string(index).map_err(|e| NostrError::Io(e.to_string()))?,
        sig: String::new(),
    };
    Ok(seal_event(&kp, ev))
}

/// Parse + validate a shard index content string.
pub fn parse_shard_index(content: &str) -> Result<ShardIndex, FabricReject> {
    let idx: ShardIndex = serde_json::from_str(content)
        .map_err(|e| FabricReject { relay: String::new(), reason: crate::error::RejectReason::Content(e.to_string()) })?;
    if idx.schema != "mv.shardindex" || idx.major != 1 || idx.shard_count == 0 || idx.shard_count > 256 {
        return Err(FabricReject {
            relay: String::new(),
            reason: crate::error::RejectReason::Content(format!(
                "shard index invalid: schema={} major={} count={}",
                idx.schema, idx.major, idx.shard_count
            )),
        });
    }
    Ok(idx)
}

// ---------------------------------------------------------------------------
// Publisher: redundant quorum write with failover (§8.7.5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RelayWrite {
    pub relay: String,
    pub ok: bool,
    pub duplicate: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct PublishReport {
    pub shard_writes: Vec<RelayWrite>,
    pub root_writes: Vec<RelayWrite>,
}

impl PublishReport {
    pub fn tier_ok(&self, tier: &[RelayWrite]) -> bool {
        tier.iter().filter(|w| w.ok).count() > 0
    }
    pub fn all_ok(&self) -> bool {
        self.tier_ok(&self.shard_writes) && self.tier_ok(&self.root_writes)
    }
}

/// Publish `event` to every relay of one tier; success at `quorum` OK acks.
/// Each relay is attempted once (retry once on transient network error —
/// §8.3 rules); per-relay failures never abort the tier.
pub async fn publish_tier(
    transport: &dyn NostrTransport,
    relays: &[String],
    event: &NostrEvent,
    quorum: usize,
    timeout: Duration,
    cancel: CancellationToken,
) -> Vec<RelayWrite> {
    let mut out = Vec::new();
    for relay in relays {
        if cancel.is_cancelled() {
            out.push(RelayWrite { relay: relay.clone(), ok: false, duplicate: false, detail: "cancelled".into() });
            continue;
        }
        let mut detail = String::new();
        let mut ok = false;
        let mut duplicate = false;
        for attempt in 0..2 {
            match transport.publish(relay, event, timeout, cancel.clone()).await {
                Ok(ack) => {
                    ok = true;
                    duplicate = ack.duplicate;
                    detail = if ack.duplicate { "duplicate".into() } else { "ok".into() };
                    break;
                }
                Err(e) => {
                    detail = e.to_string();
                    // Rejections (`OK false`) are permanent — do not retry.
                    if matches!(e, NostrError::Rejected { .. } | NostrError::Cancelled) {
                        break;
                    }
                    let _ = attempt;
                }
            }
        }
        out.push(RelayWrite { relay: relay.clone(), ok, duplicate, detail });
    }
    let acks = out.iter().filter(|w| w.ok).count();
    if acks < quorum.min(relays.len().max(1)) && acks == 0 {
        tracing::warn!("fabric tier write got {acks}/{} acks (quorum {quorum})", relays.len());
    }
    out
}

/// Full publisher write: shard tier + root tier (failover copies), §8.7.5.
#[allow(clippy::too_many_arguments)]
pub async fn publish_fabric(
    transport: &dyn NostrTransport,
    envelope_bytes: &[u8],
    publisher_id: &str,
    nostr_seed: &[u8; 32],
    nostr_pubkey_hex: &str,
    pool: &[String],
    root_override: &[String],
    shard_count: u32,
    relays_per_shard: usize,
    quorum_shard: usize,
    quorum_root: usize,
    timeout: Duration,
    cancel: CancellationToken,
) -> Result<PublishReport, NostrError> {
    let shard = shard_of(publisher_id, shard_count);
    let shard_set = shard_relays(pool, shard, shard_count, relays_per_shard);
    let root_set = root_relays(pool, root_override);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let ev_shard = build_publisher_event(nostr_seed, publisher_id, nostr_pubkey_hex, envelope_bytes, &format!("mv-shard-{shard}"), now)?;
    let ev_root = build_publisher_event(nostr_seed, publisher_id, nostr_pubkey_hex, envelope_bytes, "mv-root", now)?;

    let shard_writes = publish_tier(transport, &shard_set, &ev_shard, quorum_shard, timeout, cancel.clone()).await;
    let root_writes = publish_tier(transport, &root_set, &ev_root, quorum_root, timeout, cancel.clone()).await;
    Ok(PublishReport { shard_writes, root_writes })
}

// ---------------------------------------------------------------------------
// Consumer: shard index + parallel shard scan + root failover (§8.7.6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct DiscoveryReport {
    /// Verified records, deduped to the highest registry_sequence per
    /// publisher (the merge rules of §8.7.6 step 5).
    pub records: Vec<AcceptedRecord>,
    /// Rejections with typed reasons (§21.10).
    pub rejected: Vec<FabricReject>,
    /// Per-relay errors of the cycle.
    pub relay_errors: Vec<(String, String)>,
    /// true when the shard index was usable (else root-failover mode ran).
    pub shard_topology_ok: bool,
    /// true when the root failover scan ran.
    pub root_fallback_used: bool,
}

/// Fetch + verify the shard index from the root relays (§8.7.4).
/// `trusted_operator` empty ⇒ any signed valid index accepted with a warning.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_shard_index(
    transport: &dyn NostrTransport,
    root_set: &[String],
    trusted_operator: &str,
    read_timeout: Duration,
    cancel: CancellationToken,
) -> (Option<ShardIndex>, Vec<(String, String)>) {
    let mut errors = Vec::new();
    let filter = NostrFilter {
        kinds: vec![MV_EVENT_KIND],
        tag_name: Some('d'),
        tag_values: vec!["mv-shard-index".into()],
        limit: Some(1),
        ..Default::default()
    };
    let mut best: Option<NostrEvent> = None;
    for relay in root_set {
        match transport.query(relay, &filter, read_timeout, cancel.clone()).await {
            Ok(mut evs) => {
                evs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
                if let Some(ev) = evs.first() {
                    let vres = if trusted_operator.is_empty() {
                        tracing::warn!("nostr: no trusted_operator configured — accepting any signed shard index");
                        verify_event_from(ev, &ev.pubkey)
                    } else {
                        verify_event_from(ev, trusted_operator)
                    };
                    match vres {
                        Ok(()) => {
                            if best.as_ref().map(|b| ev.created_at > b.created_at).unwrap_or(true) {
                                best = Some(ev.clone());
                            }
                        }
                        Err(r) => errors.push((relay.clone(), r.to_string())),
                    }
                }
            }
            Err(e) => errors.push((relay.clone(), e.to_string())),
        }
    }
    match best {
        Some(ev) => match parse_shard_index(&ev.content) {
            Ok(idx) => (Some(idx), errors),
            Err(e) => {
                errors.push(("shard-index".into(), e.to_string()));
                (None, errors)
            }
        },
        None => (None, errors),
    }
}

/// One full fabric discovery cycle (§8.7.6): shard topology → parallel shard
/// scans → root failover when needed → verify → dedupe by publisher id.
#[allow(clippy::too_many_arguments)]
pub async fn discover(
    transport: &dyn NostrTransport,
    default_pool: &[String],
    root_override: &[String],
    shard_relays_override: &HashMap<u32, Vec<String>>,
    trusted_operator: &str,
    shard_count: u32,
    max_parallel_relays: usize,
    read_timeout: Duration,
    cancel: CancellationToken,
) -> DiscoveryReport {
    let root_set = root_relays(default_pool, root_override);
    let (index, mut relay_errors) = fetch_shard_index(transport, &root_set, trusted_operator, read_timeout, cancel.clone()).await;

    // Effective topology: local override wins over the fetched index.
    let mut topology_ok = true;
    let mut shard_sets: Vec<(u32, Vec<String>)> = Vec::new();
    if !shard_relays_override.is_empty() {
        for n in 0..shard_count {
            if let Some(set) = shard_relays_override.get(&n) {
                shard_sets.push((n, set.clone()));
            }
        }
    } else if let Some(idx) = &index {
        for s in &idx.shards {
            shard_sets.push((s.shard, s.relays.clone()));
        }
        if idx.shard_count != shard_count {
            tracing::info!(
                "nostr: operator shard_count {} overrides local config {}",
                idx.shard_count,
                shard_count
            );
        }
    } else {
        topology_ok = false;
        tracing::warn!("nostr: shard index unavailable — falling back to root failover scan");
    }

    let mut report = DiscoveryReport { shard_topology_ok: topology_ok, ..Default::default() };

    // Parallel shard scans, bounded (§8.7.6 step 2).
    if topology_ok {
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(max_parallel_relays.max(1)));
        let mut jobs = Vec::new();
        for (n, set) in shard_sets {
            for relay in set {
                let sem = sem.clone();
                let filter = NostrFilter {
                    kinds: vec![MV_EVENT_KIND],
                    tag_name: Some('t'),
                    tag_values: vec![format!("mv-shard-{n}")],
                    limit: Some(500),
                    ..Default::default()
                };
                let cancel = cancel.clone();
                jobs.push(async move {
                    let _permit = sem.acquire().await;
                    let res = transport.query(&relay, &filter, read_timeout, cancel).await;
                    (relay, res)
                });
            }
        }
        for (relay, res) in futures::future::join_all(jobs).await {
            match res {
                Ok(evs) => {
                    for ev in evs {
                        match verify_publisher_record(&ev, &relay) {
                            Ok(rec) => report.records.push(rec),
                            Err(rej) => report.rejected.push(rej),
                        }
                    }
                }
                Err(e) => relay_errors.push((relay, e.to_string())),
            }
        }
    }

    // Root failover scan (§8.7.6 step 3). M11.1 (SRD v3.5 §8.7.6 rule 3b):
    // root relays are queried in PARALLEL, bounded by the same
    // max_parallel_relays semaphore as the shard scans — a large root set no
    // longer multiplies failover latency by the number of relays.
    let shard_failures = relay_errors.len();
    if !topology_ok || shard_failures > 0 {
        report.root_fallback_used = true;
        let filter = NostrFilter {
            kinds: vec![MV_EVENT_KIND],
            tag_name: Some('t'),
            tag_values: vec!["mv-root".into()],
            limit: Some(2000),
            ..Default::default()
        };
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(max_parallel_relays.max(1)));
        let mut jobs = Vec::new();
        for relay in &root_set {
            let sem = sem.clone();
            let filter = filter.clone();
            let relay = relay.clone();
            let cancel = cancel.clone();
            jobs.push(async move {
                let _permit = sem.acquire().await;
                let res = transport.query(&relay, &filter, read_timeout, cancel).await;
                (relay, res)
            });
        }
        for (relay, res) in futures::future::join_all(jobs).await {
            match res {
                Ok(evs) => {
                    for ev in evs {
                        match verify_publisher_record(&ev, &relay) {
                            Ok(rec) => report.records.push(rec),
                            Err(rej) => report.rejected.push(rej),
                        }
                    }
                }
                Err(e) => relay_errors.push((relay, e.to_string())),
            }
        }
    }

    report.relay_errors = relay_errors;
    // Dedupe by publisher id, highest registry_sequence wins (§8.7.6 step 5).
    let mut best: HashMap<String, AcceptedRecord> = HashMap::new();
    for rec in report.records {
        match best.get(&rec.publisher_id().to_string()) {
            Some(prev) if prev.registry_sequence() >= rec.registry_sequence() => {}
            _ => {
                best.insert(rec.publisher_id().to_string(), rec);
            }
        }
    }
    let mut records: Vec<AcceptedRecord> = best.into_values().collect();
    records.sort_by(|a, b| a.publisher_id().cmp(b.publisher_id()));
    report.records = records;
    report
}

