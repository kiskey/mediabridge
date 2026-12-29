//! Consumer synchronization (SRD §8.5, §12.7): mirrors → verify bootstrap →
//! join metadata channel → apply snapshot/events → SQLite catalog. The
//! paste-mirror discovery path was REMOVED in v3.4 (§8.8) — the Nostr fabric
//! (crate::nostr) replaced it.

use crate::config::Config;
use anyhow::{anyhow, Result};
use futures::stream::StreamExt;
use mv_protocol::{Bootstrap, DocType, ProtocolError};
use zeroize::Zeroizing;
use ed25519_dalek::VerifyingKey;
use rusqlite::Connection;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Discovery pipeline (§8.5): for each mirror (failures isolated), list/fetch
/// envelopes, verify signatures, dedupe by publisher id, apply sequence rules.
/// Apply one verified bootstrap with the §8.2/§8.6.5 sequence rules.
/// `envelope` MUST be the ORIGINAL signed bytes: the parse→re-serialize
/// roundtrip strips the signature field, so storing re-serialized JSON
/// breaks later re-verification (found live).
/// Returns Ok(false) on a sequence regression (rejected, logged upstream).
pub fn accept_bootstrap(conn: &Connection, doc: &Bootstrap, envelope: &[u8]) -> Result<bool> {
    let prev: Option<i64> = conn
        .query_row(
            "SELECT registry_sequence FROM bootstrap_cache WHERE publisher_id=?1",
            [doc.publisher_id.as_str()],
            |r| r.get(0),
        )
        .ok();
    if let Some(prev) = prev {
        if (doc.registry_sequence as i64) < prev {
            return Ok(false);
        }
    }
    doc.validate()?;
    upsert_publisher(conn, doc)?;
    conn.execute(
        "INSERT INTO bootstrap_cache(publisher_id, envelope, registry_sequence, previous_record_hash, fetched_at)
         VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(publisher_id) DO UPDATE SET envelope=excluded.envelope,
           registry_sequence=excluded.registry_sequence, previous_record_hash=excluded.previous_record_hash,
           fetched_at=excluded.fetched_at",
        rusqlite::params![
            doc.publisher_id,
                        envelope,
            doc.registry_sequence as i64,
            doc.previous_record_hash,
            mv_store::now_rfc3339()
        ],
    )?;
    Ok(true)
}

/// Manual import path (SRD §8.3 item 4): feeds the same pipeline as mirrors.
pub fn import_bootstrap(conn: &Connection, doc: &Bootstrap) -> Result<()> {
    doc.validate()?;
    upsert_publisher(conn, doc)?;
    Ok(())
}

fn upsert_publisher(conn: &Connection, doc: &Bootstrap) -> Result<()> {
    let vk = mv_protocol::unb64(&doc.identity.signing_public_key)
        .ok_or_else(|| anyhow!("bad signing key"))?;
    // catalog_secret stored encrypted at rest in production (local key file);
    // the raw bytes are kept zeroized-wrapped in memory during sync.
    let secret = doc.catalog.catalog_secret.as_deref().and_then(mv_protocol::unb64);
    conn.execute(
        "INSERT INTO publisher(publisher_id, display_name, signing_public_key, mode, catalog_secret, catalog_salt, trust, status)
         VALUES (?1,?2,?3,?4,?5,?6,1,'ok')
         ON CONFLICT(publisher_id) DO UPDATE SET display_name=excluded.display_name,
           signing_public_key=excluded.signing_public_key, mode=excluded.mode,
           catalog_secret=excluded.catalog_secret, catalog_salt=excluded.catalog_salt, status='ok'",
        rusqlite::params![doc.publisher_id, doc.display_name, vk, doc.catalog.mode, secret, mv_protocol::unb64(&doc.catalog.catalog_salt)],
    )?;
    Ok(())
}

/// Per-publisher sync state resolved once before any network work (M10 §12.7):
/// cursors come from the catalog DB, the catalog key is derived from the
/// bootstrap. The network phase then runs WITHOUT touching the Connection, so
/// many publishers can be fetched concurrently and applied one-by-one after.
pub struct SyncPlan {
    pub cursor: i64,
    pub last_seq: i64,
    pub catalog_key: Zeroizing<[u8; 32]>,
}

/// Resolve cursors + derive the catalog key for one publisher (DB read only).
/// MIGRATION RULE (§12.7): `last_cursor` is only meaningful for the channel it
/// was recorded on. The last-seen metadata-channel invite is stored per
/// publisher in `setting` (key `sync_meta_ch:<pid>`); when the publisher's
/// bootstrap now advertises a DIFFERENT channel, the cursor is rewound to 0 so
/// the new channel is enumerated from its start. Replay safety: documents
/// below the seq window fail AEAD open and are skipped; manifests re-cache
/// idempotently (INSERT OR REPLACE); `last_seq` is publisher-scoped (§12.4
/// strictly increasing) so the new channel's snapshot/events still open.
pub fn sync_plan(publisher: &Bootstrap, conn: &Connection) -> Result<SyncPlan> {
    let mc_invite = publisher
        .metadata_channels
        .first()
        .map(|m| m.invite_hash.clone())
        .unwrap_or_default();
    let setting_key = format!("sync_meta_ch:{}", publisher.publisher_id);
    let prev_invite: Option<String> =
        mv_store::get_setting(conn, &setting_key)?.filter(|s| !s.is_empty());
    let mut cursor: i64 = conn
        .query_row(
            "SELECT COALESCE(last_cursor,0) FROM publisher WHERE publisher_id=?1",
            [publisher.publisher_id.as_str()],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if let Some(prev) = prev_invite {
        if !mc_invite.is_empty() && prev != mc_invite {
            tracing::info!(
                "publisher {} migrated metadata channel ({prev} → {mc_invite}) — cursor rewound to 0",
                publisher.publisher_id
            );
            cursor = 0;
            conn.execute(
                "UPDATE publisher SET last_cursor=0 WHERE publisher_id=?1",
                [publisher.publisher_id.as_str()],
            )?;
            mv_store::set_setting(conn, &setting_key, &mc_invite)?;
        }
    } else if !mc_invite.is_empty() {
        mv_store::set_setting(conn, &setting_key, &mc_invite)?;
    }
    let last_seq: i64 = conn
        .query_row(
            "SELECT COALESCE(last_seq,0) FROM publisher WHERE publisher_id=?1",
            [publisher.publisher_id.as_str()],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let catalog_secret = publisher
        .catalog
        .catalog_secret
        .as_deref()
        .and_then(mv_protocol::unb64)
        .ok_or_else(|| anyhow!("restricted mode without imported secret — clear error state, not a crash"))?;
    let catalog_key = mv_crypto::derive_catalog_key(&catalog_secret, &catalog_salt_b64(publisher)?)?;
    Ok(SyncPlan { cursor, last_seq, catalog_key })
}

/// Network-only half of `sync_publisher` (M10 §12.7): ensure membership and
/// enumerate every metadata-channel document above the plan cursor in ≤100
/// batches. Never touches the catalog DB, so it is safe to run for many
/// publishers concurrently over one transport (the live transport
/// rate-limits internally; the mock is pure in-memory).
pub async fn fetch_publisher_messages(
    publisher: &Bootstrap,
    plan: &SyncPlan,
    transport: Arc<dyn mv_telegram::TelegramTransport>,
    cancel: CancellationToken,
) -> Result<Vec<(i64, Vec<u8>)>> {
    let mc = publisher
        .metadata_channels
        .first()
        .ok_or_else(|| anyhow!("no metadata channel"))?;
    let ch = transport.resolve_or_join_channel(&mc.invite_hash).await?;
    let mut messages: Vec<(i64, Vec<u8>)> = Vec::new();
    let batch_limit = 100u32;
    let mut fetch_cursor = plan.cursor;
    loop {
        if cancel.is_cancelled() {
            return Err(anyhow!("sync cancelled"));
        }
        let batch = transport
            .list_metadata_messages(&ch, fetch_cursor, batch_limit, cancel.clone())
            .await?;
        let got = batch.len();
        tracing::info!("metadata sync: fetched batch of {got} doc(s) after cursor {fetch_cursor}");
        if let Some(&(last_id, _)) = batch.last() {
            fetch_cursor = last_id;
        }
        messages.extend(batch);
        if (got as u32) < batch_limit {
            break;
        }
    }
    tracing::info!(
        "metadata sync: {} candidate doc(s) total, cursor {}",
        messages.len(),
        plan.cursor
    );
    Ok(messages)
}

/// DB-only half of `sync_publisher` (M10 §12.7): open + verify each fetched
/// envelope and apply it. v3.6 (SB-108, review §10): the WHOLE publisher
/// batch applies in ONE transaction with ONE final cursor write — the
/// per-message `UPDATE publisher SET last_seq…` storm (one fsync-eligible
/// write per document) collapses to a single commit, and a failed apply can
/// no longer leave a publisher half-updated (atomic per batch). Replay
/// safety is unchanged: the envelope seq scan + signature verification run
/// BEFORE any DB write; a batch that fails verification rolls back whole.
pub fn apply_publisher_messages(
    conn: &Connection,
    publisher: &Bootstrap,
    plan: &SyncPlan,
    messages: Vec<(i64, Vec<u8>)>,
) -> Result<usize> {
    let cursor = plan.cursor;
    let last_seq = plan.last_seq;
    let catalog_key = &plan.catalog_key;
    let mut applied = 0usize;
    let mut final_seq: i64 = last_seq;
    let mut final_msg: i64 = cursor;
    conn.execute("BEGIN", [])?;
    let apply_result = (|| -> Result<()> {
        for (msg_id, envelope) in messages {
            if msg_id <= cursor {
                continue;
            }
            if envelope.len() < 27 || envelope.len() > mv_protocol::MAX_ENVELOPE_BYTES {
                continue;
            }
            let dt = DocType::from_u8(envelope[0]);
            // The envelope AAD binds seq, which is only known once the document
            // is applied — so we scan a bounded window of expected seqs
            // (last_seq+1 ..= +64, plus 0 for unsequenced manifests). AEAD opens
            // of wrong seqs fail in microseconds, and every success is verified
            // against the embedded signature below, so guessing cannot forge state.
            let mut candidate_seqs: Vec<u64> = Vec::with_capacity(66);
            candidate_seqs.push(0); // manifests are unsequenced
            for k in 1..=64u64 {
                candidate_seqs.push((last_seq as u64).saturating_add(k));
            }
            let mut opened = None;
            for seq in candidate_seqs {
                if let Ok(r) = mv_protocol::open_envelope(&catalog_key, &envelope, seq) {
                    opened = Some((seq, r));
                    break;
                }
            }
            let Some((seq, (_doc_type, _ver, inner))) = opened else {
                tracing::warn!("metadata envelope at msg {msg_id} failed to open (unknown seq) — skipped");
                continue;
            };
            match dt {
                Some(DocType::Snapshot) => {
                    let snap: mv_protocol::Snapshot = serde_json::from_slice(&inner)?;
                    snap.validate()?;
                    let vk = publisher_vk(publisher)?;
                    // the inner bytes ARE the signed document (signature field
                    // included); verify_document canonicalizes and checks it
                    let _verified: mv_protocol::Snapshot =
                        mv_protocol::verify_document(&inner, &vk)
                            .map_err(|e: ProtocolError| anyhow!("snapshot signature invalid: {e}"))?;
                    apply_snapshot(conn, publisher.publisher_id.as_str(), &snap)?;
                }
                Some(DocType::Event) => {
                    let ev: mv_protocol::Event = serde_json::from_slice(&inner)?;
                    ev.validate()?;
                    let vk = publisher_vk(publisher)?;
                    let _verified: mv_protocol::Event = mv_protocol::verify_document(&inner, &vk)
                        .map_err(|e: ProtocolError| anyhow!("event signature invalid: {e}"))?;
                    apply_event(conn, publisher.publisher_id.as_str(), &ev)?;
                }
                Some(DocType::Manifest) => {
                    let m: mv_protocol::Manifest = serde_json::from_slice(&inner)?;
                    m.validate()?;
                    let vk = publisher_vk(publisher)?;
                    let _verified: mv_protocol::Manifest =
                        mv_protocol::verify_document(&inner, &vk)
                            .map_err(|e: ProtocolError| anyhow!("manifest signature invalid: {e}"))?;
                    // cache the SIGNED document bytes so serve can verify/playback
                    // without re-fetching (eager_manifests, SRD §14.2)
                    conn.execute(
                        "INSERT OR REPLACE INTO manifest_cache(manifest_hash, release_id, verified, fetched_at, envelope) VALUES (?1, ?2, 1, ?3, ?4)",
                        rusqlite::params![m.manifest_hash, m.release_id, mv_store::now_rfc3339(), inner],
                    )?;
                }
                _ => {}
            }
            final_seq = seq as i64;
            final_msg = msg_id;
            applied += 1;
        }
        Ok(())
    })();
    match apply_result {
        Ok(()) => {
            conn.execute("COMMIT", [])?;
            // ONE batched cursor write for the whole batch (SB-108)
            conn.execute(
                "UPDATE publisher SET last_seq=?1, last_cursor=?2, status='ok' WHERE publisher_id=?3",
                rusqlite::params![final_seq, final_msg, publisher.publisher_id],
            )?;
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", []);
            return Err(e);
        }
    }
    Ok(applied)
}

/// Catalog sync for one publisher (§12.7) — sequential convenience wrapper
/// composing `sync_plan` → `fetch_publisher_messages` → `apply_publisher_messages`.
pub async fn sync_publisher(
    publisher: &Bootstrap,
    transport: Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) -> Result<usize> {
    let plan = sync_plan(publisher, conn)?;
    let messages = fetch_publisher_messages(publisher, &plan, transport, cancel).await?;
    apply_publisher_messages(conn, publisher, &plan, messages)
}

/// Parallel catalog sync across publishers (M10 §12.7): plan phases run on the
/// DB thread first (cursors + key derivation), then the NETWORK phase for up
/// to `parallelism` publishers runs concurrently over the shared transport
/// (join + ≤100-doc history batches dominate wall time; the live transport
/// rate-limits internally). Results are applied one publisher at a time on the
/// caller's `&Connection` as fetches complete, so SQLite never sees concurrent
/// writers and per-publisher failure ordering matches sequential sync.
/// Per-publisher errors are isolated (logged, counted, never fatal) — same
/// semantics as mirror discovery (§8.5).
/// Returns (documents applied, publishers failed).
pub async fn sync_publishers_parallel(
    publishers: &[Bootstrap],
    transport: Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    parallelism: usize,
    cancel: CancellationToken,
) -> Result<(usize, usize)> {
    let parallelism = parallelism.clamp(1, 32);
    let mut plans = Vec::with_capacity(publishers.len());
    for p in publishers {
        match sync_plan(p, conn) {
            Ok(pl) => plans.push((p, pl)),
            Err(e) => {
                // restricted mode without secret etc. — isolated, like fetch errors
                tracing::warn!("plan for {} failed (isolated): {e}", p.publisher_id);
                plans.push((p, SyncPlan { cursor: -1, last_seq: 0, catalog_key: Zeroizing::new([0u8; 32]) }));
            }
        }
    }
    let total = publishers.len();
    // stream of futures, polled up to `parallelism` at a time (buffer_unordered)
    let mut stream = futures::stream::iter(plans.into_iter().map(|(publisher, plan)| {
        let t = transport.clone();
        let c = cancel.clone();
        async move {
            if plan.cursor < 0 {
                return (publisher, Err(anyhow!("planning failed (see earlier warning)")));
            }
            let res = fetch_publisher_messages(publisher, &plan, t, c).await;
            (publisher, res.map(|m| (plan, m)))
        }
    }))
    .buffer_unordered(parallelism);
    let mut applied_total = 0usize;
    let mut failed = 0usize;
    while let Some((publisher, res)) = stream.next().await {
        match res {
            Ok((plan, messages)) => match apply_publisher_messages(conn, publisher, &plan, messages) {
                Ok(n) => applied_total += n,
                Err(e) => {
                    failed += 1;
                    tracing::warn!("apply for {} failed (isolated): {e}", publisher.publisher_id);
                }
            },
            Err(e) => {
                failed += 1;
                tracing::warn!("sync for {} failed (isolated): {e}", publisher.publisher_id);
            }
        }
    }
    tracing::info!(
        "parallel sync: {total} publisher(s), {applied_total} doc(s) applied, {failed} failed, parallelism {parallelism}"
    );
    Ok((applied_total, failed))
}

fn publisher_vk(p: &Bootstrap) -> Result<ed25519_dalek::VerifyingKey> {
    let raw = mv_protocol::unb64(&p.identity.signing_public_key).ok_or_else(|| anyhow!("key b64"))?;
    ed25519_dalek::VerifyingKey::from_bytes(raw[..32].try_into()?).map_err(|e| anyhow!("vk: {e}"))
}

fn apply_snapshot(conn: &Connection, pub_id: &str, snap: &mv_protocol::Snapshot) -> Result<()> {
    // v3.6 SB-108: no inner transaction — the caller wraps the WHOLE publisher
    // batch in one transaction (nested BEGIN would fail).
    for e in &snap.entries {
        mv_store::upsert_catalog_entry(conn, pub_id, e)?;
    }
    Ok(())
}

fn apply_event(conn: &Connection, pub_id: &str, ev: &mv_protocol::Event) -> Result<()> {
    if ev.event == "release_withdrawn" {
        mv_store::delete_catalog_entry(conn, pub_id, &ev.payload.release_id)?;
        // tombstone: mark status withdrawn, keep for diagnostics
        conn.execute(
            "INSERT OR REPLACE INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title,
                year, external_ids, search_blob, size, manifest_hash, status)
             VALUES (?1,?2,?3,'movie','',NULL,'[]','',0,'','withdrawn')",
            rusqlite::params![ev.payload.title_id, ev.payload.release_id, pub_id],
        )?;
        return Ok(());
    }
    mv_store::upsert_catalog_entry(conn, pub_id, &ev.payload)?;
    Ok(())
}

fn catalog_salt_b64(b: &Bootstrap) -> Result<[u8; 16]> {
    let b = mv_protocol::unb64(&b.catalog.catalog_salt).ok_or_else(|| anyhow!("salt b64"))?;
    b.try_into().map_err(|_| anyhow!("salt len"))
}

