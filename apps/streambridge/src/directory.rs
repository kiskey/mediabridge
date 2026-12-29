//! Directory channel scan (SRD §8.6.5, §14.9): the directory channel is the
//! PRIMARY discovery source. Scan history from the stored cursor, verify every
//! bootstrap envelope (signature, publisher-id-from-key, sequence continuity),
//! upsert publishers, and report. Paste mirrors are the FALLBACK path.

use crate::config::Config;
use mv_protocol::Bootstrap;
use rusqlite::Connection;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Default)]
pub struct DirectoryReport {
    pub channel_ref: String,
    pub records_scanned: usize,
    pub accepted: Vec<Bootstrap>,
    pub cursor: i64,
    /// Error that made the scan impossible (transport down, channel gone) —
    /// the caller uses it to decide the mirror fallback (§8.6.5).
    pub error: Option<String>,
}

/// One directory-channel scan cycle. Never panics; every failure is reported
/// so the caller can fall back to mirrors (§18.2: a directory outage is a
/// RETRIABLE state, never a withdrawal signal).
pub async fn scan(
    cfg: &Config,
    transport: Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) -> DirectoryReport {
    let mut rep = DirectoryReport {
        channel_ref: cfg.directory.channel.clone(),
        ..Default::default()
    };
    if !cfg.directory.enabled || cfg.directory.channel.is_empty() {
        rep.error = Some("directory channel not configured".into());
        return rep;
    }
    let cursor: i64 = conn
        .query_row(
            "SELECT COALESCE(last_cursor,0) FROM directory_state WHERE channel_ref=?1",
            [rep.channel_ref.as_str()],
            |r| r.get(0),
        )
        .unwrap_or(0);
    rep.cursor = cursor;
    // self-heal: if the stored cursor is ahead but the publisher store is
    // empty (wiped bootstrap_cache), rewind the cursor and rescan the channel
    let known: i64 = conn
        .query_row("SELECT COUNT(*) FROM bootstrap_cache", [], |r| r.get(0))
        .unwrap_or(0);
    let start_cursor = if cursor > 0 && known == 0 {
        tracing::info!("directory: bootstrap store empty but cursor={cursor} — rescanning from 0");
        0
    } else {
        cursor
    };
    let ch = match transport.resolve_or_join_channel(&cfg.directory.channel).await {
        Ok(c) => c,
        Err(e) => {
            rep.error = Some(format!("resolve/join directory channel: {e}"));
            return rep;
        }
    };
    // enumerate documents above the cursor in <=100 batches (§12.7 batch rule)
    let mut accepted: Vec<(Bootstrap, Vec<u8>)> = Vec::new();
    let mut fetch_cursor = start_cursor;
    let mut scanned = 0usize;
    let mut highest = start_cursor;
    loop {
        if cancel.is_cancelled() {
            rep.error = Some("scan cancelled".into());
            return rep;
        }
        let batch = match transport
            .list_metadata_messages(&ch, fetch_cursor, 100, cancel.clone())
            .await
        {
            Ok(b) => b,
            Err(e) => {
                rep.error = Some(format!("directory history fetch: {e}"));
                return rep;
            }
        };
        let got = batch.len();
        if let Some(&(last_id, _)) = batch.last() {
            fetch_cursor = last_id;
        }
        for (msg_id, bytes) in batch {
            if msg_id <= start_cursor {
                continue;
            }
            scanned += 1;
            // plaintext signed bootstrap (verify-or-skip: hostile/garbage
            // documents on a shared channel are rejected, never fatal)
            let doc = match Bootstrap::verify_from_bytes(&bytes) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("directory record at msg {msg_id} rejected: {e}");
                    continue;
                }
            };
            // dedupe by publisher id; highest registry_sequence wins (§8.6.5)
            if let Some(prev) = accepted.iter_mut().find(|b| b.0.publisher_id == doc.publisher_id) {
                if doc.registry_sequence > prev.0.registry_sequence {
                    *prev = (doc, bytes);
                }
                continue;
            }
            highest = highest.max(msg_id);
            accepted.push((doc, bytes));
        }
        if got < 100 {
            break;
        }
    }
    // allowlist gate + sequence rules + persistence
    let mut kept = Vec::new();
    for (doc, raw) in accepted {
        if let Err(reason) = gate(cfg, &doc) {
            tracing::warn!("directory record rejected: {reason}");
            continue;
        }
        match crate::sync::accept_bootstrap(conn, &doc, &raw) {
            Ok(true) => kept.push(doc),
            Ok(false) => tracing::warn!(
                "bootstrap sequence regression for {} — ignored and logged",
                doc.publisher_id
            ),
            Err(e) => tracing::warn!("bootstrap persist failed (isolated): {e}"),
        }
    }
    rep.accepted = kept;
    rep.records_scanned = scanned;
    rep.cursor = highest;
    let _ = conn.execute(
        "INSERT INTO directory_state(channel_ref, last_cursor, records_seen, last_scan_at)
         VALUES (?1,?2,?3,?4)
         ON CONFLICT(channel_ref) DO UPDATE SET last_cursor=excluded.last_cursor,
           records_seen=records_seen+excluded.records_seen, last_scan_at=excluded.last_scan_at",
        rusqlite::params![
            rep.channel_ref,
            rep.cursor,
            rep.records_scanned as i64,
            mv_store::now_rfc3339()
        ],
    );
    rep
}

fn gate(cfg: &Config, doc: &Bootstrap) -> Result<(), String> {
    if cfg.discovery.accept_publishers == "allowlist"
        && !cfg.discovery.allowlist.iter().any(|p| p == &doc.publisher_id)
    {
        return Err(format!("publisher {} not in allowlist", doc.publisher_id));
    }
    Ok(())
}

/// `streambridge directory status` (§8.6.6).
pub fn status(conn: &Connection) -> String {
    let mut out = String::new();
    let st = conn.prepare(
        "SELECT channel_ref, last_cursor, records_seen, last_scan_at FROM directory_state",
    );
    let mut st = match st {
        Ok(s) => s,
        Err(e) => return format!("directory_state unavailable: {e}\n"),
    };
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .map(|it| it.filter_map(|r| r.ok()).collect::<Vec<_>>())
        .unwrap_or_default();
    if rows.is_empty() {
        out.push_str("no directory scans yet\n");
    }
    for (ch, cur, seen, at) in rows {
        out.push_str(&format!(
            "{ch}\tcursor={cur}\trecords_seen={seen}\tlast_scan={}\n",
            at.unwrap_or_default()
        ));
    }
    out
}

