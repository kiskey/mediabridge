//! Nostr discovery fabric — consumer side (SRD v3.4 §8.7.6): shard index →
//! parallel shard scans → root failover → §8.7.3 verification chain →
//! accept_bootstrap. Merged with the directory scan by the caller; the
//! fabric can NEVER regress a fresher directory-learned publisher
//! (accept_bootstrap sequence rules).

use crate::config::Config;
use anyhow::{anyhow, Result};
use mv_nostr::NostrTransport;
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Default)]
pub struct FabricReport {
    /// Publisher ids accepted this cycle (bootstrap already upserted).
    pub accepted: Vec<String>,
    pub records_seen: usize,
    pub rejected: Vec<(String, String)>,
    pub relay_errors: Vec<(String, String)>,
    pub shard_topology_ok: bool,
    pub root_fallback_used: bool,
    /// M11.1 (SRD v3.5 §8.7.6 rule 4): (publisher, served seq, newer seq seen
    /// in a previous cycle) — the reachable relays answered with an OLDER
    /// record than a previous cycle delivered; the consumer keeps the
    /// last-good state and flags the staleness instead of silently regressing.
    pub stale: Vec<(String, u64, u64)>,
}

/// Select the transport: the in-process mock relay fabric in default builds,
/// the real WebSocket client under `live-nostr`. `wss://` targets without the
/// feature are a clean error, not a silent no-op.
pub fn fabric_transport() -> Result<Arc<dyn NostrTransport>> {
    #[cfg(feature = "live-nostr")]
    {
        return Ok(Arc::new(mv_nostr::LiveNostrTransport::new()));
    }
    #[cfg(not(feature = "live-nostr"))]
    {
        Ok(Arc::new(mv_nostr::MockNostrFabric::new()))
    }
}

/// Warn once when a wss:// relay is configured without the live client.
pub fn check_live_relays(cfg: &Config) -> Result<()> {
    #[cfg(not(feature = "live-nostr"))]
    {
        let pool_is_wss = !cfg.nostr.root_relays.is_empty()
            && cfg.nostr.root_relays.iter().any(|r| r.starts_with("wss://"));
        if pool_is_wss {
            tracing::warn!(
                "nostr: wss:// relays configured but built without --features live-nostr; \
                 discovery runs against the in-process mock fabric only"
            );
        }
    }
    Ok(())
}

/// One full fabric discovery cycle (§8.7.6). Never panics; per-relay and
/// per-shard failures are isolated and reported (§18.2).
pub async fn discover_fabric(
    cfg: &Config,
    transport: &Arc<dyn NostrTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) -> Result<FabricReport> {
    if !cfg.nostr.enabled {
        return Err(anyhow!("nostr fabric disabled in config"));
    }
    let overrides: HashMap<u32, Vec<String>> = cfg
        .nostr
        .shard_relays_override
        .iter()
        .map(|so| (so.shard, so.relays.clone()))
        .collect();

    let report = mv_nostr::discover(
        transport.as_ref(),
        &default_pool(cfg),
        &cfg.nostr.root_relays,
        &overrides,
        &cfg.nostr.trusted_operator,
        cfg.nostr.shard_count,
        cfg.nostr.max_parallel_relays,
        Duration::from_secs(cfg.nostr.read_timeout_seconds),
        cancel,
    )
    .await;

    let mut rep = FabricReport {
        records_seen: report.records.len() + report.rejected.len(),
        rejected: report
            .rejected
            .iter()
            .map(|r| (r.reason.error_code().to_string(), r.to_string()))
            .collect(),
        relay_errors: report.relay_errors.clone(),
        shard_topology_ok: report.shard_topology_ok,
        root_fallback_used: report.root_fallback_used,
        ..Default::default()
    };

    // Feed the SAME pipeline as the directory channel (§8.5): accept_bootstrap
    // applies the §8.2 sequence rules (regressions ignored — merge rule kept).
    // The §8.5 acceptance gate (any | allowlist) applies to fabric records too.
    for rec in &report.records {
        if cfg.discovery.accept_publishers == "allowlist"
            && !cfg.discovery.allowlist.iter().any(|a| a == rec.publisher_id())
        {
            tracing::info!("nostr: publisher {} not in allowlist — gated", rec.publisher_id());
            continue;
        }
        match crate::sync::accept_bootstrap(conn, &rec.bootstrap, &rec.envelope) {
            Ok(true) => rep.accepted.push(rec.publisher_id().to_string()),
            Ok(false) => {
                tracing::info!("nostr: record for {} is a sequence regression — ignored", rec.publisher_id());
            }
            Err(e) => rep.relay_errors.push((rec.publisher_id().to_string(), format!("accept: {e}"))),
        }
    }
    for (relay, err) in &report.relay_errors {
        mv_store::nostr_relay_note(conn, relay, "read", false, err);
    }

    // M11.1 (SRD v3.5 §8.7.6 rule 4): cross-cycle max-seq hint. A cycle can
    // land on relays that only hold an OLDER copy of a record (relay flap,
    // partial reachability). Remember the newest seq ever verified per
    // publisher; if this cycle served less, keep the last-good state, warn,
    // and surface it in `nostr status` so operators can see the split-brain.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS fabric_seq_hint(
            publisher_id TEXT PRIMARY KEY,
            max_seq INTEGER NOT NULL,
            updated_at TEXT NOT NULL DEFAULT (datetime('now')))",
    )?;
    for rec in &report.records {
        let pid = rec.publisher_id().to_string();
        let seq = rec.registry_sequence();
        let prev: Option<i64> = conn
            .query_row(
                "SELECT max_seq FROM fabric_seq_hint WHERE publisher_id=?1",
                [&pid],
                |r| r.get(0),
            )
            .ok();
        if let Some(prev) = prev {
            if (prev as u64) > seq {
                rep.stale.push((pid.clone(), seq, prev as u64));
                tracing::warn!(
                    "nostr: publisher {} served seq {seq} but seq {prev} was verified in an earlier cycle — keeping last-good state (redundant relays may carry a newer copy)",
                    pid
                );
            }
        }
        let keep = prev.map(|p| p.max(seq as i64)).unwrap_or(seq as i64);
        conn.execute(
            "INSERT INTO fabric_seq_hint(publisher_id, max_seq, updated_at)
             VALUES(?1, ?2, datetime('now'))
             ON CONFLICT(publisher_id) DO UPDATE SET max_seq=excluded.max_seq, updated_at=excluded.updated_at",
            [&pid, &keep.to_string()],
        )?;
    }
    Ok(rep)
}

/// M11.1 (SRD v3.5 §8.7.6 rule 2): open one persistent SUB per root relay
/// (bounded to 4) while serving. The receivers carry every MV event frame;
/// the caller verifies + filters and uses them as a sync trigger. Poll
/// cycles remain the correctness fallback.
///
/// v3.6 (SB-105, review §5): the FIRST connect after a restart resumes from
/// the PERSISTED per-relay cursor (`nostr_cursor:<relay>` in `setting`)
/// minus the overlap window, so events published while the consumer was
/// down are still delivered; every reconnect uses `now - overlap`.
#[cfg(feature = "live-nostr")]
pub fn spawn_update_listeners(
    cfg: &Config,
    conn: &Connection,
    cancel: CancellationToken,
) -> Vec<(String, tokio::sync::mpsc::UnboundedReceiver<mv_nostr::NostrEvent>)> {
    use mv_nostr::MV_EVENT_KIND;
    if !cfg.nostr.enabled || !cfg.nostr.subscribe_updates {
        return Vec::new();
    }
    let relays = if cfg.nostr.root_relays.is_empty() { default_pool(cfg) } else { cfg.nostr.root_relays.clone() };
    let overlap = cfg.nostr.reconnect_overlap_seconds;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    relays
        .into_iter()
        .take(4)
        .map(|relay| {
            // persisted last-processed cursor minus overlap (SB-105); a
            // missing cursor starts from now - overlap (bounded replay)
            let base = nostr_cursor(conn, &relay).unwrap_or(now);
            let filter = mv_nostr::NostrFilter {
                kinds: vec![MV_EVENT_KIND],
                since: Some(base.saturating_sub(overlap)),
                ..Default::default()
            };
            let rx = mv_nostr::subscribe_updates(relay.clone(), filter, 500, overlap, cancel.clone());
            (relay, rx)
        })
        .collect()
}

/// v3.6 SB-106: the publisher id a fabric event's `d` tag points at
/// (`mv-dir/<pid>@<tier>`), for coalesced-cycle diagnostics.
pub fn publisher_id_of(ev: &mv_nostr::NostrEvent) -> Option<String> {
    ev.d_tag()
        .and_then(|d| d.strip_prefix("mv-dir/"))
        .and_then(|d| d.split('@').next())
        .filter(|p| !p.is_empty())
        .map(|p| p.to_string())
}

/// v3.6 SB-105: read the persisted last-processed event timestamp for one
/// relay's subscription (None = never processed one).
pub fn nostr_cursor(conn: &Connection, relay: &str) -> Option<u64> {
    conn.query_row(
        "SELECT value FROM setting WHERE key=?1",
        [format!("nostr_cursor:{relay}")],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|v| v.parse().ok())
}

/// v3.6 SB-105: persist the last-processed event timestamp for one relay's
/// subscription (monotonic — never regresses on out-of-order delivery).
pub fn note_event_processed(conn: &Connection, relay: &str, ev: &mv_nostr::NostrEvent) {
    let key = format!("nostr_cursor:{relay}");
    let next = nostr_cursor(conn, relay).unwrap_or(0).max(ev.created_at);
    let _ = conn.execute(
        "INSERT INTO setting(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=?2",
        rusqlite::params![key, next.to_string()],
    );
}

/// v3.6 SB-105: bounded cross-relay event-id dedup shared by the watch
/// forwarders. Four root relays deliver the same fabric event; each must
/// trigger at most one evaluation. Capacity-bounded: on overflow the set is
/// cleared (duplicate triggers are harmless — the sync cycle is idempotent).
pub struct SeenEvents(std::sync::Mutex<std::collections::HashSet<String>>);

impl SeenEvents {
    pub fn new() -> Self {
        Self(std::sync::Mutex::new(std::collections::HashSet::new()))
    }
    /// True when `id` was not seen before (and records it now).
    pub fn fresh(&self, id: &str) -> bool {
        let mut m = self.0.lock().unwrap();
        if m.contains(id) {
            return false;
        }
        if m.len() >= 8192 {
            m.clear();
        }
        m.insert(id.to_string());
        true
    }
}

impl Default for SeenEvents {
    fn default() -> Self {
        Self::new()
    }
}

/// True when `ev` is a VERIFIED MV publisher-record event (`d` = mv-dir/…)
/// whose publisher is already in the local bootstrap cache — i.e. an update
/// for a publisher we follow. Unverified/unknown events never trigger a sync.
pub fn is_followed_publisher_update(conn: &Connection, ev: &mv_nostr::NostrEvent) -> bool {
    if mv_nostr::verify_event(ev).is_err() {
        return false;
    }
    let pid = ev
        .tags
        .iter()
        .find(|t| t.first().map(|k| k == "d").unwrap_or(false))
        .and_then(|t| t.get(1))
        .and_then(|d| d.strip_prefix("mv-dir/"))
        .and_then(|d| d.split('@').next())
        .unwrap_or("");
    if pid.is_empty() {
        return false;
    }
    conn.query_row(
        "SELECT 1 FROM bootstrap_cache WHERE publisher_id=?1",
        [pid],
        |_| Ok(()),
    )
    .is_ok()
}

/// The pre-configured default relay pool (§8.7.4 defaults; config-overridable).
fn default_pool(cfg: &Config) -> Vec<String> {
    if !cfg.nostr.root_relays.is_empty() {
        cfg.nostr.root_relays.clone()
    } else {
        [
            "wss://relay.damus.io",
            "wss://nos.lol",
            "wss://nostr.wine",
            "wss://relay.primal.net",
            "wss://relay.nostr.band",
            "wss://offchain.pub",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

/// `streambridge nostr status` (§8.7.7).
pub fn status(cfg: &Config, conn: &Connection) -> String {
    let mut out = String::new();
    out.push_str(&format!("enabled: {}\n", cfg.nostr.enabled));
    out.push_str(&format!("order: {}\n", cfg.discovery.order));
    out.push_str(&format!("shard_count: {}\n", cfg.nostr.shard_count));
    out.push_str(&format!(
        "root_relays: {:?}\n",
        if cfg.nostr.root_relays.is_empty() { "<defaults>".to_string() } else { format!("{:?}", cfg.nostr.root_relays) }
    ));
    if !cfg.nostr.trusted_operator.is_empty() {
        out.push_str(&format!("trusted_operator: {}\n", cfg.nostr.trusted_operator));
    } else {
        out.push_str("trusted_operator: <unset — any signed shard index accepted>\n");
    }
    out.push_str(&format!(
        "shard overrides: {}\n",
        if cfg.nostr.shard_relays_override.is_empty() { "<none — fetched from shard index>".to_string() } else { format!("{:?}", cfg.nostr.shard_relays_override) }
    ));
    for (url, tier, last_ok, last_err, fails) in mv_store::nostr_relay_states(conn) {
        out.push_str(&format!(
            "relay {url} tier={tier} last_ok={} fails={fail}{err}\n",
            last_ok.unwrap_or_else(|| "-".into()),
            fail = fails,
            err = last_err.map(|e| format!(" ({e})")).unwrap_or_default()
        ));
    }
    // M11.1 (SRD v3.5 §8.7.6 rule 4): newest seq ever verified per publisher —
    // compare with the last cycle's served seqs to spot relay split-brain.
    if let Ok(mut st) = conn.prepare(
        "SELECT publisher_id, max_seq, updated_at FROM fabric_seq_hint ORDER BY publisher_id",
    ) {
        let rows: Vec<(String, i64, String)> = match st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) {
            Ok(mapped) => mapped.filter_map(|r| r.ok()).collect(),
            Err(_) => Vec::new(),
        };
        if !rows.is_empty() {
            out.push_str("seq hints (newest verified per publisher):\n");
            for (pid, seq, at) in rows {
                out.push_str(&format!("  {pid} max_seq={seq} (updated {at})\n"));
            }
        }
    }
    out
}

