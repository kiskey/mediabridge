
//! Publish pipeline (SRD §13.1) + upload journal state machine (§13.2).
//! Transport-agnostic: tests drive it with the mock transport; the live
//! binary constructs a LiveTransport behind `--features live-telegram`.

use crate::config::Config;
use anyhow::{anyhow, Context, Result};
use mv_crypto::DekEnvelope;
use mv_engine::encrypt_and_pack;
use mv_identity::PublisherIdentity;
use mv_telegram::UploadJournalSink;
use mv_protocol::{
    AudioTrack, ClientInfo, DekEnvelopeField, EncryptionInfo, ExternalId, Manifest,
    ObjectEntry, ObjectLocation, Provenance, ProvenanceExtra, PublishConfigSnapshot,
    ReleaseInfo, SeriesCoords, SubtitleTrack, TelegramLimitsAtPublish, TitleMeta, VideoInfo,
};
use mv_store::open as open_db;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Streaming SHA-256 of a file (4 MiB buffer, never whole-file RAM — §13.1 step 2).
pub fn file_sha256(path: &Path) -> Result<(u64, [u8; 32])> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    let mut total = 0u64;
    loop {
        use std::io::Read;
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().into()))
}

/// Everything about a release that staging persists so `publish` can finish
/// later (SRD §13.1). `job.json` inside the staging dir holds the DEK: it is
/// written 0600 and lives next to the encrypted objects on the publisher's
/// own disk (the real design keeps it in the local keystore; this is the CLI
/// stop-gap until M8).
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct StagedJob {
    pub release_id: String,
    pub rid_hex: String,
    pub np_b64: String,
    pub dek_hex: String,
    pub source_path: String,
    pub file_size: u64,
    pub file_hash_hex: String,
    pub encrypted_size: u64,
    pub record_count: u64,
    pub record_size: u64,
    pub object_target_bytes: u64,
    pub meta: mv_meta::ExtractedMeta,
    /// v3.2 §11.4: AI enrichment snapshot (None when disabled/failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<mv_meta::ai::AiMeta>,
    /// Fields the AI actually applied (audit trail for ai_enrichment).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ai_applied: Vec<String>,
}

pub struct Prepared {
    job: StagedJob,
    dek: Zeroizing<[u8; 32]>,
    rid: [u8; 12],
    np: [u8; 16],
    staging: PathBuf,
    objects: Vec<mv_engine::ObjectInfo>,
}

/// Verified storage channels from the DB, in label order (§10.2).
///
/// Follow-up2 audit P0.3: eligibility requires CURRENT `channel_access`
/// evidence (`state='can_post'`) for the channel's Telegram identity — a
/// legacy `verified=1` bit alone is NOT sufficient (it can never be set by
/// the Android UI, and upgrade migration resets it). The access table may
/// not exist in old CLI databases; in that case no channel is eligible and
/// publishing fails closed with an explicit readiness error.
const CHANNEL_ACCESS_TTL_SECS: u64 = 7 * 24 * 3600;

fn parse_rfc3339_utc_secs(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.len() < 19 {
        return None;
    }
    let y: i64 = t.get(0..4)?.parse().ok()?;
    if t.as_bytes().get(4)? != &b'-' { return None; }
    let mo: i64 = t.get(5..7)?.parse().ok()?;
    if t.as_bytes().get(7)? != &b'-' { return None; }
    let d: i64 = t.get(8..10)?.parse().ok()?;
    let sep = *t.as_bytes().get(10)?;
    if sep != b'T' && sep != b' ' { return None; }
    let h: i64 = t.get(11..13)?.parse().ok()?;
    if t.as_bytes().get(13)? != &b':' { return None; }
    let m: i64 = t.get(14..16)?.parse().ok()?;
    if t.as_bytes().get(16)? != &b':' { return None; }
    let sec: i64 = t.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = mo + if mo > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + (h as u64) * 3600 + (m as u64) * 60 + (sec as u64))
}

fn is_channel_access_fresh(checked_at: &str, now_secs: u64) -> bool {
    let Some(ts) = parse_rfc3339_utc_secs(checked_at) else {
        return false;
    };
    now_secs.saturating_sub(ts) <= CHANNEL_ACCESS_TTL_SECS
}

fn load_storage_channels(conn: &Connection) -> Result<Vec<(String, String)>> {
    let access_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='channel_access')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .unwrap_or(false);
    if !access_exists {
        anyhow::bail!("no storage destination is publish-ready: run a positive 'Check access' rights test for at least one storage channel");
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut st = conn.prepare(
        "SELECT c.label, \
         CASE WHEN c.invite_hash IS NULL OR c.invite_hash='' THEN '#' || c.tg_channel_id \
         ELSE c.invite_hash END, a.checked_at \
         FROM channel c JOIN channel_access a \
           ON a.state='can_post' AND a.ch_key = \
              CASE WHEN c.tg_channel_id IS NOT NULL AND c.tg_channel_id != 0 \
                   THEN '#' || c.tg_channel_id ELSE 'L:' || c.label END \
         WHERE c.kind='storage' \
         ORDER BY c.label",
    )?;
    let rows: Vec<(String, String)> = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|(_, _, checked_at)| is_channel_access_fresh(checked_at, now_secs))
        .map(|(label, reference, _)| (label, reference))
        .collect();
    if rows.is_empty() {
        anyhow::bail!(
            "no storage destination is publish-ready: every storage channel needs a fresh (<7d) positive write-permission check (can_post)"
        );
    }
    Ok(rows)
}

/// SRD §13.1 steps 1-5, fully offline: hash → metadata → ids → encrypt+pack.
/// Channel presence is checked later (upload time) so staging works with no
/// Telegram session at all.
fn prepare_release(
    cfg: &Config,
    data_dir: &Path,
    source: &Path,
    metadata_json: Option<&Path>,
) -> Result<Prepared> {
    prepare_release_with_ai(cfg, data_dir, source, metadata_json, None)
}

fn prepare_release_with_ai(
    cfg: &Config,
    data_dir: &Path,
    source: &Path,
    metadata_json: Option<&Path>,
    reviewed_ai: Option<&mv_meta::ai::AiMeta>,
) -> Result<Prepared> {
    let mut p = prepare_release_prefix_with_ai(cfg, data_dir, source, metadata_json, reviewed_ai)?;
    // v3.7 (BUG-1 fix, SRD §9.4.1a): object cutting must ALSO respect the
    // Telegram hard limit of TELEGRAM_UPLOAD_MAX_FILEPARTS parts per upload
    // session. An object with encrypted_size E uploaded with part size P
    // occupies ceil(E/P) parts, so the per-object byte target is additionally
    // capped at part_bytes × 4000. The CONFIGURED object_target_bytes stays
    // what goes into the manifest's PublishConfigSnapshot (job field below);
    // the cut below uses the effective (min) target.
    let part_cap_bytes =
        (cfg.publish.upload_part_bytes as u64).saturating_mul(mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS);
    let effective_object_target = cfg.publish.object_target_bytes.min(part_cap_bytes);
    let pack = encrypt_and_pack(
        source,
        &p.staging,
        p.job.file_size,
        cfg.record_size(),
        effective_object_target,
        &p.dek,
        &p.np,
        &p.rid,
    )?;
    let pack_hash = hex32(&pack.file_sha256);
    if pack_hash != p.job.file_hash_hex {
        return Err(anyhow!(
            "source file {} changed while staging (pre-hash {} != packed hash {})",
            source.display(),
            p.job.file_hash_hex,
            pack_hash
        ));
    }
    p.job.encrypted_size = pack.encrypted_size;
    p.job.record_count = pack.record_count;
    p.objects = pack.objects;
    Ok(p)
}

/// v3.8 (SRD §13.1.5): §13.1 steps 1–5 — everything BEFORE the packer runs.
/// Returns the Prepared with the pack-derived fields (encrypted_size,
/// record_count, objects) still empty; the caller either packs inline
/// (`prepare_release`) or streams sealed objects to the uploader while
/// staging continues (`publish_path` with `publish.pipeline_overlap`).
fn prepare_release_prefix(
    cfg: &Config,
    data_dir: &Path,
    source: &Path,
    metadata_json: Option<&Path>,
) -> Result<Prepared> {
    prepare_release_prefix_with_ai(cfg, data_dir, source, metadata_json, None)
}

fn prepare_release_prefix_with_ai(
    cfg: &Config,
    data_dir: &Path,
    source: &Path,
    metadata_json: Option<&Path>,
    reviewed_ai: Option<&mv_meta::ai::AiMeta>,
) -> Result<Prepared> {
    use rand::RngCore;
    // 1. resolve + hash
    let (file_size, file_hash) = file_sha256(source)?;
    // 2. parse metadata (filename → folder); failed extraction never blocks
    let parsed = mv_meta::parse_path(&source.to_string_lossy());
    let mut meta = parsed.meta.clone();
    if let Some(mp) = metadata_json {
        let txt = std::fs::read_to_string(mp)?;
        let manual: mv_meta::ExtractedMeta = serde_json::from_str(&txt)?;
        apply_manual(&mut meta, manual);
    }
    // 2b. v3.2 §11.4: optional AI enrichment from the FILE NAME (off unless
    // configured). When the caller passes `reviewed_ai`, persist that exact
    // reviewed snapshot and skip re-calling the AI provider (30.4 audit).
    // Cache hit = zero network calls. Failure NEVER blocks.
    let mut ai_meta: Option<mv_meta::ai::AiMeta> = None;
    let mut ai_applied: Vec<String> = Vec::new();
    if let Some(reviewed) = reviewed_ai {
        ai_applied = mv_meta::ai::apply_to_extracted(&mut meta, reviewed, cfg.ai.mode == "override");
        ai_meta = Some(reviewed.clone());
    } else if cfg.ai.enabled {
        let name = source.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string();
        let folder = source
            .parent()
            .and_then(|x| x.file_name())
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_string();
        let hints = metadata_json
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        match ai_extract_cached(cfg, data_dir, &name, &folder, &hints) {
            Ok(Some(m)) => {
                ai_applied = mv_meta::ai::apply_to_extracted(&mut meta, &m, cfg.ai.mode == "override");
                ai_meta = Some(m);
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("AI enrichment failed (never blocks publishing): {e}"),
        }
    }
    // 3. allocate ids
    let mut rid = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut rid);
    let mut np = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut np);
    let mut dek = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut dek);
    let dek = Zeroizing::new(dek);
    let release_id = format!("rl_{}", rid.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let staging = data_dir.join("staging").join(&release_id);
    let job = StagedJob {
        release_id,
        rid_hex: rid.iter().map(|b| format!("{b:02x}")).collect(),
        np_b64: mv_protocol::b64(&np),
        dek_hex: dek.iter().map(|b| format!("{b:02x}")).collect(),
        source_path: source.to_string_lossy().into_owned(),
        file_size,
        file_hash_hex: hex32(&file_hash),
        encrypted_size: 0, // filled by the packer
        record_count: 0,   // filled by the packer
        record_size: cfg.record_size() as u64,
        object_target_bytes: cfg.publish.object_target_bytes,
        meta,
        ai: ai_meta,
        ai_applied,
    };
    Ok(Prepared {
        job,
        dek,
        rid,
        np,
        staging,
        objects: Vec::new(),
    })
}

/// Offline `add` (SRD §13.1 steps 1-5): parse, encrypt, pack, record
/// staged_object rows + job bundle. Never constructs a transport.
pub fn stage_path(
    cfg: &Config,
    data_dir: &Path,
    conn: &Connection,
    source: &Path,
    metadata_json: Option<&Path>,
    confirm_parsed: bool,
) -> Result<StagedJob> {
    stage_path_with_ai(cfg, data_dir, conn, source, metadata_json, confirm_parsed, None)
}

/// Offline `add` preserving an explicit reviewed AI metadata snapshot when supplied.
pub fn stage_path_with_ai(
    cfg: &Config,
    data_dir: &Path,
    conn: &Connection,
    source: &Path,
    metadata_json: Option<&Path>,
    confirm_parsed: bool,
    reviewed_ai: Option<&mv_meta::ai::AiMeta>,
) -> Result<StagedJob> {
    let _ = confirm_parsed; // --yes marks parsed fields publisher_confirmed
    let p = prepare_release_with_ai(cfg, data_dir, source, metadata_json, reviewed_ai)?;
    // v3.6 (MV-101): enforce the staging quota AFTER staging (fail visibly,
    // keep the artifacts — the operator decides what `staging clean` removes).
    let quota = cfg.publish.staging_quota_gib.saturating_mul(1024 * 1024 * 1024);
    if quota > 0 {
        let used = dir_size(data_dir.join("staging").as_path());
        if used > quota {
            return Err(anyhow!(
                "staging quota exceeded: {} bytes in staging, quota {} GiB \
                 (run `mediavault staging clean --dry-run` to see reclaimable space)",
                used,
                cfg.publish.staging_quota_gib
            ));
        }
    }
    // persist the job bundle (0600: holds the DEK) next to the staged objects
    let job_path = p.staging.join("job.json");
    let mut txt = serde_json::to_string_pretty(&p.job)?;
    txt.push('\n');
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&job_path)?;
        f.write_all(txt.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&job_path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    // staged_object rows — what `publish` reads back
    for obj in &p.objects {
        // v3.8 §13.1.4: the packer already computed object_sha256 while
        // writing; never re-hash just to name the row. sealed_stat (§13.1.3)
        // is the seal generation tuple the publish-time gate compares against.
        let oid = staged_object_id(obj.object_index, &obj.object_sha256);
        conn.execute(
            "INSERT OR REPLACE INTO staged_object(object_id, release_id, staging_path, \
             object_sha256, encrypted_size, record_first, record_count, created_at, sealed_stat) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            rusqlite::params![
                oid,
                p.job.release_id,
                obj.staging_path.to_string_lossy(),
                hex32(&obj.object_sha256),
                obj.encrypted_size as i64,
                obj.record_first as i64,
                obj.record_count as i64,
                mv_store::now_rfc3339(),
                obj.sealed_stat,
            ],
        )?;
    }
    Ok(p.job)
}

/// v3.6 (MV-101): staging quota helper — total bytes under `dir` (recursive).
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            total += dir_size(&entry.path());
        } else {
            total += meta.len();
        }
    }
    total
}

/// v3.6 (MV-101, review §2C): staging cleanup policy. A staged release dir is
/// RECLAIMABLE when ANY of:
/// 1. it is older than `days` days (job.json mtime),
/// 2. its release is already published (`release.status = 'active'`),
/// 3. it has no job.json at all (interrupted staging debris).
/// Returns (removed release ids, freed bytes). `dry_run` only lists.
pub fn staging_clean(
    data_dir: &Path,
    conn: &Connection,
    days: u64,
    dry_run: bool,
) -> Result<(Vec<String>, u64)> {
    let staging = data_dir.join("staging");
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86400);
    let mut removed = Vec::new();
    let mut freed = 0u64;
    if let Ok(rd) = std::fs::read_dir(&staging) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(release_id) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let size = dir_size(&path);
            let job = path.join("job.json");
            let published: bool = conn
                .query_row(
                    "SELECT 1 FROM release WHERE release_id=?1 AND status='active'",
                    [release_id],
                    |_| Ok(()),
                )
                .is_ok();
            let expired = std::fs::metadata(&job)
                .and_then(|m| m.modified())
                .map(|t| t < cutoff)
                .unwrap_or(false);
            let orphaned = !job.exists();
            if !(published || expired || orphaned) {
                continue;
            }
            let reason = if published {
                "published"
            } else if expired {
                "expired"
            } else {
                "orphaned"
            };
            if dry_run {
                println!("would remove {release_id} ({reason}, {} bytes)", size);
            } else {
                std::fs::remove_dir_all(&path)?;
                conn.execute("DELETE FROM staged_object WHERE release_id=?1", [release_id])?;
                println!("removed {release_id} ({reason}, {size} bytes)");
            }
            removed.push(release_id.to_string());
            freed += size;
        }
    }
    // A9: also sweep stale inbox/ copies older than `days` days.
    let inbox = data_dir.join("inbox");
    if let Ok(rd) = std::fs::read_dir(&inbox) {
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let expired = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .map(|t| t < cutoff)
                .unwrap_or(false);
            if !expired {
                continue;
            }
            let size = if path.is_dir() {
                dir_size(&path)
            } else {
                std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
            };
            if dry_run {
                println!("would remove inbox/{name} (expired, {size} bytes)");
            } else if path.is_dir() {
                std::fs::remove_dir_all(&path)?;
                println!("removed inbox/{name} (expired, {size} bytes)");
            } else {
                std::fs::remove_file(&path)?;
                println!("removed inbox/{name} (expired, {size} bytes)");
            }
            removed.push(format!("inbox/{name}"));
            freed += size;
        }
    }
    if dry_run {
        println!("dry run: {} dir(s), {} bytes reclaimable", removed.len(), freed);
    } else {
        println!("cleaned {} dir(s), {} bytes freed", removed.len(), freed);
    }
    Ok((removed, freed))
}
/// staged_object row id (v3.8): `ob_{index:04}_{sha[..6]}` — identical to the
/// format `stage_path` writes, so fingerprints written by the publish path
/// match rows written at add time.
fn staged_object_id(index: u64, sha: &[u8; 32]) -> String {
    format!("ob_{:04}_{}", index, hex::encode(&sha[..6]))
}

/// v3.8 §C (PERF-03 test instrumentation): counts full SHA-256 passes over
/// staged artifacts performed by `open_verified_artifact`, PER RELEASE (the
/// §13.1.4 fingerprint-skip path is NOT counted). Tests assert that a resumed
/// publish over sealed artifacts performs ZERO hash passes.
pub static ARTIFACT_HASH_PASSES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::OnceLock::new();

fn artifact_hash_pass_incr(release_id: &str) {
    let m = ARTIFACT_HASH_PASSES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    *m.lock().unwrap_or_else(|e| e.into_inner()).entry(release_id.to_string()).or_insert(0) += 1;
}

/// v3.8 §C: total hash passes recorded for one release (test oracle).
pub fn artifact_hash_passes(release_id: &str) -> u64 {
    ARTIFACT_HASH_PASSES
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(release_id)
        .copied()
        .unwrap_or(0)
}

/// v3.8 (SRD §13.1.3 + §13.1.4): open, verify and fingerprint ONE staged
/// artifact, and return the OPEN handle. The upload MUST read through this
/// handle (or a duplicate of the same open file description) — a second,
/// path-derived handle on the publish path is FORBIDDEN, so the bytes
/// uploaded are provably the bytes verified (TOCTOU closure).
///
/// Gate rules:
/// - the SIZE check is NEVER skipped (§13.1.4 rule 3 — a stat is always taken);
/// - a sealed artifact whose generation tuple (size:mtime_ns:inode) differs
///   from the seal-time tuple aborts with an `integrity` error (§13.1.3 rule 3);
/// - a sealed artifact with a MATCHING stored verification fingerprint skips
///   the full SHA-256 pass (§13.1.4 rule 2) — immutability is established;
/// - otherwise the streaming SHA-256 is computed through THIS handle, and on
///   success the fingerprint is persisted (`verified_stat`/`verified_at`) so
///   a resumed publish never re-hashes a sealed artifact (PERF-03).
async fn open_verified_artifact(
    conn: &Connection,
    release_id: &str,
    obj: &mv_engine::ObjectInfo,
) -> Result<tokio::fs::File> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
    let name = obj.staging_path.display();
    let meta = tokio::fs::metadata(&obj.staging_path)
        .await
        .with_context(|| format!("staged artifact {name} integrity check failed (cannot stat)"))?;
    if meta.len() != obj.encrypted_size {
        return Err(anyhow!(
            "staged artifact {name} integrity mismatch: on-disk size {} != staged encrypted_size {} \
             (run `mediavault staging clean` and re-add)",
            meta.len(),
            obj.encrypted_size
        ));
    }
    // §13.1.3 rule 2/3: compare the CURRENT generation tuple with the seal
    let cur = mv_engine::packer::stat_tuple(&obj.staging_path)
        .with_context(|| format!("staged artifact {name} integrity check failed (cannot stat)"))?;
    if let Some(sealed) = &obj.sealed_stat {
        if sealed != &cur {
            return Err(anyhow!(
                "staged artifact {name} integrity mismatch: seal generation tuple changed after \
                 staging (size/mtime/inode drift — the artifact was rewritten or replaced; run \
                 `mediavault staging clean` and re-add)"
            ));
        }
    }
    let oid = staged_object_id(obj.object_index, &obj.object_sha256);
    let verified_stat: Option<String> = conn
        .query_row(
            "SELECT verified_stat FROM staged_object WHERE release_id=?1 AND object_id=?2",
            rusqlite::params![release_id, oid],
            |r| r.get(0),
        )
        .unwrap_or(None);
    let mut file = tokio::fs::File::open(&obj.staging_path)
        .await
        .with_context(|| format!("staged artifact {name} integrity check failed (cannot open)"))?;
    if obj.sealed_stat.is_some() && verified_stat.as_deref() == Some(cur.as_str()) {
        tracing::debug!(
            "staged artifact {name} verified by fingerprint (§13.1.4) — skipping SHA-256 re-hash"
        );
        return Ok(file);
    }
    // full streaming SHA-256 THROUGH the handle the upload will use
    artifact_hash_pass_incr(release_id);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut read_total: u64 = 0;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        read_total += n as u64;
    }
    if read_total != obj.encrypted_size {
        return Err(anyhow!(
            "staged artifact {name} integrity mismatch: read {read_total} bytes, staged encrypted_size {} \
             (run `mediavault staging clean` and re-add)",
            obj.encrypted_size
        ));
    }
    let sha: [u8; 32] = hasher.finalize().into();
    if sha != obj.object_sha256 {
        return Err(anyhow!(
            "staged artifact {name} integrity mismatch: SHA-256 differs from the hash recorded at staging \
             (run `mediavault staging clean` and re-add)"
        ));
    }
    file.seek(SeekFrom::Start(0)).await?;
    // persist the fingerprint (§13.1.4 rule 2). The publish-path flows never
    // staged rows (`add` does); create the row so a resume hits the skip.
    let changed = conn.execute(
        "UPDATE staged_object SET verified_stat=?1, verified_at=?2 WHERE release_id=?3 AND object_id=?4",
        rusqlite::params![cur, mv_store::now_rfc3339(), release_id, oid],
    )?;
    if changed == 0 {
        conn.execute(
            "INSERT OR REPLACE INTO staged_object(object_id, release_id, staging_path, object_sha256, \
             encrypted_size, record_first, record_count, created_at, sealed_stat, verified_stat, verified_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            rusqlite::params![
                oid,
                release_id,
                obj.staging_path.to_string_lossy(),
                hex32(&obj.object_sha256),
                obj.encrypted_size as i64,
                obj.record_first as i64,
                obj.record_count as i64,
                mv_store::now_rfc3339(),
                obj.sealed_stat,
                cur,
                mv_store::now_rfc3339(),
            ],
        )?;
    }
    Ok(file)
}

/// v3.8 (SRD §9.6.2 / §T): log + persist the per-run transport accounting,
/// and raise the operator-visible flood-budget warning (> 64 flood events).
fn log_run_stats(
    release_id: &str,
    stats: &mv_telegram::engine::UploadStats,
    wall: std::time::Duration,
    conn: &Connection,
) -> Result<()> {
    let s = stats.snapshot();
    tracing::info!(
        "publish run {release_id}: {} part(s) sent ({} re-sent on resume), {} retry(ies), {} flood event(s), {} byte(s) uploaded in {:.1}s",
        s.parts_sent, s.resumed_parts_sent, s.part_retries, s.flood_events, s.bytes_uploaded, wall.as_secs_f64()
    );
    if s.flood_events > mv_telegram::engine::FLOOD_EVENT_BUDGET {
        tracing::warn!(
            "publish run {release_id}: flood budget exceeded ({} > {} events) — the account is \
             being throttled; consider lowering publish.upload_inflight_parts / spreading releases",
            s.flood_events,
            mv_telegram::engine::FLOOD_EVENT_BUDGET
        );
    }
    conn.execute(
        "INSERT OR REPLACE INTO setting(key, value) VALUES (?1, ?2)",
        rusqlite::params![
            format!("publish_stats:{release_id}"),
            serde_json::to_string(&s)?,
        ],
    )?;
    Ok(())
}

/// v3.8: upload ONE already-verified object (all replicas + verification),
/// reading every replica through handles duplicated from the verified open
/// file description (§13.1.3 rule 2). Shared by the gate-then-upload path
/// (`upload_objects`) and the stage→upload overlap path (§13.1.5).
fn is_replica_mismatch_error(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("head size mismatch")
        || msg.contains("head hash mismatch")
        || msg.contains("tail hash mismatch")
        || msg.contains("full hash mismatch")
        || msg.contains("size mismatch")
}

async fn resolve_channels_once(
    channels: &[(String, String)],
    transport: &dyn mv_telegram::TelegramTransport,
) -> Result<Vec<mv_telegram::ChannelRef>> {
    let mut out = Vec::with_capacity(channels.len());
    for (label, invite) in channels {
        let ch = transport
            .resolve_or_join_channel(invite)
            .await
            .with_context(|| format!("resolve/join storage channel {label}"))?;
        out.push(ch);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn upload_one_object(
    cfg: &Config,
    _conn: &Connection,
    channels: &[(String, String)],
    resolved_channels: &[mv_telegram::ChannelRef],
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    governor: &std::sync::Arc<mv_telegram::TelegramGovernor>,
    journal: &SqliteJournal,
    stats: &std::sync::Arc<mv_telegram::engine::UploadStats>,
    release_id: &str,
    obj: &mv_engine::ObjectInfo,
    src: &mut tokio::fs::File,
    cancel: CancellationToken,
) -> Result<ObjectEntry> {
    use tokio::io::{AsyncSeekExt, SeekFrom};
    // v3.7 (BUG-1 fail-closed check, §9.4.1a rule 3): an object staged by an
    // OLDER binary or staged before a part-size config change may exceed the
    // Telegram hard part limit. Refuse to start such an upload session —
    // this object's transport calls never begin (zero-call abort).
    let parts = obj.encrypted_size.div_ceil(cfg.publish.upload_part_bytes as u64);
    if parts > mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS {
        return Err(anyhow!(
            "object {} would need {} upload parts, exceeding Telegram's hard limit \
             (upload_max_fileparts = {}); lower publish.object_target_bytes / raise \
             publish.upload_part_bytes and re-run `mediavault add`",
            obj.staging_path.display(),
            parts,
            mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS
        ));
    }
    let replica_count = cfg.publish.replica_count.min(channels.len());
    let eng_cfg = mv_telegram::engine::UploadEngineConfig {
        part_size: cfg.publish.upload_part_bytes,
        inflight_parts: cfg.publish.upload_inflight_parts,
        stats: std::sync::Arc::clone(stats),
        ..Default::default()
    };
    let mut locations: Vec<ObjectLocation> = Vec::new();
    let replica_slots = mv_engine::assign_replicas(
        obj.object_index,
        channels.len(),
        replica_count,
        &cfg.publish.distribution_policy,
    );
    for (ri, ch_idx) in replica_slots.iter().enumerate() {
        let (label, invite) = &channels[*ch_idx];
        let ch = &resolved_channels[*ch_idx];
        // M11.4 + U4 fix: journal keys are RELEASE-scoped and store release_id.
        let obj_journal = std::sync::Arc::new(journal.for_object(
            release_id,
            &format!("{}_ob_{}", release_id, obj.object_index),
            ri,
        ));
        // v3.6 (review §3 / MV-102) + P1-4: crash-idempotent publish. Only
        // reset and re-upload on a genuine replica mismatch error; propagate
        // transient network/timeout/cancel errors so the posted doc is kept.
        let uploaded = match obj_journal.resume_uploaded() {
            Some(doc) => {
                let dr = mv_telegram::DocumentRef {
                    channel_id: doc.channel_id,
                    message_id: doc.message_id,
                    document_id: doc.document_id.clone(),
                    access_hash: doc.access_hash.clone(),
                    file_reference: doc.file_reference_b64.clone(),
                };
                match verify_replica(
                    &*transport,
                    governor,
                    &dr,
                    obj,
                    cfg.publish.verify_full_hash,
                    cancel.clone(),
                )
                .await
                {
                    Ok(()) => {
                        obj_journal.note_state("verified");
                        tracing::info!(
                            "replica {ri} of ob_{} already finalized and still valid — reusing document {}",
                            obj.object_index,
                            doc.document_id
                        );
                        doc
                    }
                    Err(e) if is_replica_mismatch_error(&e) => {
                        tracing::warn!(
                            "stored replica {ri} of ob_{} failed re-verification ({e}) — re-uploading",
                            obj.object_index
                        );
                        obj_journal.reset_uploaded();
                        src.seek(SeekFrom::Start(0)).await?;
                        let dup = src.try_clone().await?;
                        upload_replica(
                            std::sync::Arc::clone(&transport),
                            governor,
                            ch,
                            label,
                            invite,
                            obj,
                            &eng_cfg,
                            std::sync::Arc::clone(&obj_journal),
                            dup,
                            cancel.clone(),
                        )
                        .await?
                    }
                    Err(e) => return Err(e),
                }
            }
            None => {
                src.seek(SeekFrom::Start(0)).await?;
                let dup = src.try_clone().await?;
                upload_replica(
                    std::sync::Arc::clone(&transport),
                    governor,
                    ch,
                    label,
                    invite,
                    obj,
                    &eng_cfg,
                    std::sync::Arc::clone(&obj_journal),
                    dup,
                    cancel.clone(),
                )
                .await?
            }
        };
        // verify replica (§9.4): size + name + first/last part hash
        let dr = mv_telegram::DocumentRef {
            channel_id: uploaded.channel_id,
            message_id: uploaded.message_id,
            document_id: uploaded.document_id.clone(),
            access_hash: uploaded.access_hash.clone(),
            file_reference: uploaded.file_reference_b64.clone(),
        };
        verify_replica(
            &*transport,
            governor,
            &dr,
            obj,
            cfg.publish.verify_full_hash,
            cancel.clone(),
        )
        .await?;
        obj_journal.note_state("verified");
        locations.push(ObjectLocation {
            channel_id: uploaded.channel_id,
            invite_label: label.clone(),
            message_id: uploaded.message_id,
            document_id: uploaded.document_id.clone(),
            access_hash: uploaded.access_hash.clone(),
            file_reference: uploaded.file_reference_b64.clone(),
            is_primary: ri == 0,
        });
    }
    Ok(ObjectEntry {
        // the staged object_sha256 IS the artifact hash (computed while the
        // packer wrote it, re-checked by the gate above) — v3.8 §13.1.4:
        // never re-hash just to name the object
        object_id: format!("ob_{}", hex::encode(&obj.object_sha256[..6])),
        object_index: obj.object_index,
        encrypted_size: obj.encrypted_size,
        object_sha256: hex32(&obj.object_sha256),
        record_first: obj.record_first,
        record_count: obj.record_count,
        record_wire_size: cfg.record_size() + 16,
        locations,
    })
}

async fn upload_objects(
    cfg: &Config,
    db_path: &Path,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    p: &Prepared,
    cancel: CancellationToken,
) -> Result<Vec<ObjectEntry>> {
    let channels = load_storage_channels(conn)?;
    if channels.is_empty() {
        return Err(anyhow!(
            "no verified storage channels configured (mediavault channel add)"
        ));
    }
    // v3.7 (BUG-2 fix, SRD §13.1 fail-closed): verify EVERY staged artifact's
    // size and SHA-256 against the staged_object rows BEFORE any transport
    // call. v3.8 §13.1.3: verification happens through the handle the upload
    // will use (TOCTOU closure). v3.8 §13.1.4: a sealed artifact with a
    // matching fingerprint skips the SHA-256 pass — a resumed publish
    // re-hashes NOTHING (PERF-03).
    let mut handles = Vec::with_capacity(p.objects.len());
    for obj in &p.objects {
        handles.push(open_verified_artifact(conn, &p.job.release_id, obj).await?);
    }
    // v3.7 (BUG-1 fail-closed check, §9.4.1a rule 3): hoisted here so an
    // over-limit staged object aborts with ZERO transport calls (same
    // fail-closed ordering as the integrity gate above).
    for obj in &p.objects {
        let parts = obj.encrypted_size.div_ceil(cfg.publish.upload_part_bytes as u64);
        if parts > mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS {
            return Err(anyhow!(
                "object {} would need {} upload parts, exceeding Telegram's hard limit \
                 (upload_max_fileparts = {}); lower publish.object_target_bytes / raise \
                 publish.upload_part_bytes and re-run `mediavault add`",
                obj.staging_path.display(),
                parts,
                mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS
            ));
        }
    }
    // U11: resolve each configured storage channel ONCE per release.
    // (AFTER the integrity gate above: a fail-closed publish must make ZERO
    // transport calls for a truncated/tampered staged artifact.)
    let resolved_channels = resolve_channels_once(&channels, &*transport).await?;
    // v3.6 §9.6.1: ONE central governor for the whole publish run — admission
    // budgets (global + per-channel) apply across every object and replica.
    let governor = std::sync::Arc::new(mv_telegram::TelegramGovernor::with_admission(
        cfg.publish.upload_global_inflight_requests,
        cfg.publish.upload_channel_inflight_requests,
    ));
    let journal = SqliteJournal::open(db_path)?;
    // v3.8 §9.6.2: per-run retry/amplification accounting (§T telemetry)
    let stats = std::sync::Arc::new(mv_telegram::engine::UploadStats::default());
    let mut object_entries: Vec<ObjectEntry> = Vec::new();
    let t0 = std::time::Instant::now();
    for (obj, src) in p.objects.iter().zip(handles.iter_mut()) {
        let entry = upload_one_object(
            cfg,
            conn,
            &channels,
            &resolved_channels,
            std::sync::Arc::clone(&transport),
            &governor,
            &journal,
            &stats,
            &p.job.release_id,
            obj,
            src,
            cancel.clone(),
        )
        .await?;
        object_entries.push(entry);
    }
    log_run_stats(&p.job.release_id, &stats, t0.elapsed(), conn)?;
    Ok(object_entries)
}

/// v3.8 (SRD §13.1.5) bounded stage→upload overlap: object k's upload begins
/// as soon as object k is SEALED, while objects k+1.. continue staging behind
/// it. Bounded by construction: ONE object upload stream under the run's
/// single governor (parallel_uploads = 1), staging memory unchanged (the disk
/// staging area is the pipeline's buffer, bounded by the MV-101 quota), and
/// the bounded channel (capacity 1) applies backpressure to the packer.
/// The publication barrier is unchanged: the manifest is built only after
/// EVERY object passed replica verification (finish_publish).
async fn upload_objects_streaming(
    cfg: &Config,
    db_path: &Path,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    release_id: &str,
    mut rx: tokio::sync::mpsc::Receiver<mv_engine::ObjectInfo>,
    cancel: CancellationToken,
) -> Result<Vec<ObjectEntry>> {
    let channels = load_storage_channels(conn)?;
    if channels.is_empty() {
        return Err(anyhow!(
            "no verified storage channels configured (mediavault channel add)"
        ));
    }
    let resolved_channels = resolve_channels_once(&channels, &*transport).await?;
    let governor = std::sync::Arc::new(mv_telegram::TelegramGovernor::with_admission(
        cfg.publish.upload_global_inflight_requests,
        cfg.publish.upload_channel_inflight_requests,
    ));
    let journal = SqliteJournal::open(db_path)?;
    let stats = std::sync::Arc::new(mv_telegram::engine::UploadStats::default());
    let mut object_entries: Vec<ObjectEntry> = Vec::new();
    let t0 = std::time::Instant::now();
    // NOTE (§13.1.5 rule 1, which supersedes the verify-all-first ordering of
    // §13.1.2 on THIS path only): each artifact is verified through its own
    // handle immediately BEFORE that object's first transport call — the
    // per-object gate is never skipped, only the global ordering overlaps.
    while let Some(obj) = rx.recv().await {
        let mut src = open_verified_artifact(conn, release_id, &obj).await?;
        let entry = upload_one_object(
            cfg,
            conn,
            &channels,
            &resolved_channels,
            std::sync::Arc::clone(&transport),
            &governor,
            &journal,
            &stats,
            release_id,
            &obj,
            &mut src,
            cancel.clone(),
        )
        .await?;
        object_entries.push(entry);
    }
    log_run_stats(release_id, &stats, t0.elapsed(), conn)?;
    Ok(object_entries)
}

/// SRD §13.1 steps 7-9: build + sign the manifest, publish manifest + catalog
/// event to the metadata channel, persist the release locally.
async fn finish_publish(
    cfg: &Config,
    db_path: &Path,
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    p: &Prepared,
    object_entries: Vec<ObjectEntry>,
    cancel: CancellationToken,
) -> Result<Manifest> {
    let governor = std::sync::Arc::new(mv_telegram::TelegramGovernor::default());
    let journal = SqliteJournal::open(db_path)?;
    let eng_cfg = mv_telegram::engine::UploadEngineConfig {
        part_size: cfg.publish.upload_part_bytes,
        inflight_parts: cfg.publish.upload_inflight_parts,
        ..Default::default()
    };
    let meta = &p.job.meta;
    let channels = load_storage_channels(conn)?;
    let replica_count = cfg.publish.replica_count.min(channels.len());
    // 7. build + sign the manifest (§11)
    let release_id_full = p.job.release_id.clone();
    let kwk = identity.derive_key_wrap_key()?;
    let envelope = mv_crypto::wrap_dek(&kwk, &p.rid, &p.dek);
    let (encrypted_size, record_count) = (p.job.encrypted_size, p.job.record_count);
    let imdb = meta.imdb_id.value.clone();
    let primary_title = meta.primary_title.value.clone().unwrap_or_else(|| {
        Path::new(&p.job.source_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown Title")
            .to_string()
    });
    let kind = meta.kind.value.clone().unwrap_or_else(|| "movie".into());
    let year = meta.year.value;
    let title_id = mv_protocol::title_id_from_key(&mv_protocol::normalized_title_key(
        &kind,
        imdb.as_deref(),
        &primary_title,
        year,
    ));
    let (encrypted_size, record_count) = (encrypted_size, record_count);
    let audio: Vec<AudioTrack> = meta
        .audio_langs
        .value
        .clone()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, l)| AudioTrack { index: i as i64, lang_bcp47: Some(l.clone()), codec: None, channels: None, default: i == 0 })
        .collect();
    let subs: Vec<SubtitleTrack> = meta
        .subtitle_langs
        .value
        .clone()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, l)| SubtitleTrack { index: i as i64, lang_bcp47: Some(l.clone()), format: None, forced: false })
        .collect();
    let container = meta.container.value.clone();
    let now = mv_store::now_rfc3339();
    // v3.6 (MV-110) + U5/P0-6: streaming Merkle root off the async worker.
    let merkle_hex = {
        let objs = p.objects.clone();
        let file_size = p.job.file_size;
        let rec_size = p.job.record_size;
        tokio::task::spawn_blocking(move || compute_record_merkle_root(&objs, file_size, rec_size))
            .await
            .map_err(|e| anyhow!("merkle task join failed: {e}"))??
    };
    let mut manifest = Manifest {
        schema: "mv.manifest".into(),
        major: 1,
        minor: 1, // v3.2: additive only (ai_enrichment)
        manifest_hash: String::new(), // filled after envelope assembly
        release_id: release_id_full,
        revision: 1,
        title_id,
        publisher_id: identity.publisher_id(),
        created_at: now.clone(),
        published_at: now.clone(),
        previous_manifest_hash: None,
        title: TitleMeta {
            kind: kind.clone(),
            primary_title,
            original_title: None,
            aliases: vec![],
            year,
            end_year: if kind == "series" { meta.year.value } else { None },
            genres: vec![],
            synopsis: None,
            external_ids: imdb
                .map(|id| vec![ExternalId { provider: "imdb".into(), entity: entity_of(&kind).into(), id }])
                .unwrap_or_default(),
            poster_url: None,
            background_url: None,
        },
        series: if kind == "episode" {
            Some(SeriesCoords {
                season: meta.season.value.unwrap_or(1),
                episode: meta.episode.value.unwrap_or(1),
                episode_title: meta.episode_title.value.clone(),
            })
        } else {
            None
        },
        release: ReleaseInfo {
            label: label_of(meta),
            original_filename: Path::new(&p.job.source_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string(),
            container: container.clone(),
            file_size: p.job.file_size,
            file_sha256: p.job.file_hash_hex.clone(),
            duration_seconds: meta.duration_seconds.value,
            video: VideoInfo {
                resolution: meta.resolution.value.clone(),
                width: None,
                height: None,
                codec: meta.codec.value.clone(),
                hdr: meta.hdr.value.clone(),
                frame_rate: None,
            },
            audio_tracks: audio,
            subtitle_tracks: subs,
            edition: meta.edition.value.clone(),
            source: meta.source.value.clone(),
            release_group: meta.release_group.value.clone(),
        },
        provenance: Provenance {
            primary_title: Some("publisher_confirmed".into()),
            year: Some("publisher_confirmed".into()),
            extra: ProvenanceExtra {
                video_resolution: Some("filename".into()),
                video_codec: Some("filename".into()),
                video_hdr: meta.hdr.value.as_ref().map(|_| "filename".into()),
                audio_tracks: Some("publisher_confirmed".into()),
                subtitle_tracks: Some("publisher_confirmed".into()),
                ..Default::default()
            },
        },
        encryption: EncryptionInfo {
            aead: "XChaCha20-Poly1305".into(),
            format_version: 1,
            record_size: p.job.record_size,
            record_count,
            nonce_prefix: p.job.np_b64.clone(),
            dek_envelope: DekEnvelopeField {
                wrap_nonce: envelope.wrap_nonce,
                wrapped_dek: envelope.wrapped_dek,
            },
            encrypted_size,
            content_hash_algo: "sha256".into(),
        },
        objects: object_entries,
        publish_config: PublishConfigSnapshot {
            distribution_policy: cfg.publish.distribution_policy.clone(),
            replica_count: replica_count as u64,
            object_target_bytes: p.job.object_target_bytes,
            telegram_limits_at_publish: TelegramLimitsAtPublish {
                upload_max_fileparts: mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS,
                effective_max_object_bytes: 2_097_152_000,
            },
            upload_part_bytes: cfg.publish.upload_part_bytes as u64,
            client: ClientInfo { app: "mediavault".into(), version: env!("CARGO_PKG_VERSION").into() },
        },
        subtitle_assets: vec![],
        ai_enrichment: p.job.ai.as_ref().map(|m| {
            serde_json::json!({
                "provider": cfg.ai.provider,
                "model": cfg.ai.model,
                "prompt_version": mv_meta::ai::PROMPT_VERSION,
                "normalized": serde_json::to_value(m).unwrap_or(serde_json::Value::Null),
                "applied_fields": p.job.ai_applied,
            })
        }),
        status: "active".into(),
        signature: None,
        records_merkle_root: Some(hex32(&merkle_hex)),
    };
    // v3.7 (BUG-3 fix, SRD §9.4.2 rule 3a): the rebuilt manifest's
    // non-deterministic inputs are the timestamps AND the freshly re-wrapped
    // DEK envelope (wrap_dek seals with a RANDOM nonce every call). When this
    // release is ALREADY published (`release.status='active'`), reuse the
    // STORED published_at and STORED dek_envelope so the rebuilt manifest is
    // byte-identical (same manifest_hash) to the one on the metadata channel;
    // the upload below is then skipped entirely.
    let stored_pub_at: Option<(String, String)> = conn
        .query_row(
            "SELECT published_at, dek_envelope FROM release WHERE release_id=?1 AND status='active'",
            [p.job.release_id.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .ok();
    if let Some((ts, dek_env_json)) = &stored_pub_at {
        manifest.created_at = ts.clone();
        manifest.published_at = ts.clone();
        manifest.encryption.dek_envelope = serde_json::from_str::<DekEnvelopeField>(dek_env_json)
            .context("stored dek_envelope for completed release")?;
    }
    manifest.validate()?;
    let signed = mv_protocol::sign_document(&manifest, &identity.signing)?;
    // §11 hash convention: manifest_hash = sha256 of the signed document with
    // the hash field still EMPTY ("declared hash"); the document is then
    // re-signed with the hash embedded and THAT hash (of the uploaded bytes)
    // is only a sanity value — the release row and manifests carry the
    // declared one.
    let manifest_hash = hex32(&mv_protocol::sha256_bytes(&signed));
    manifest.manifest_hash = manifest_hash.clone();
    // re-sign with the hash embedded (canonical bytes change ⇒ new signature)
    let signed = mv_protocol::sign_document(&manifest, &identity.signing)?;
    let _uploaded_bytes_hash = hex32(&mv_protocol::sha256_bytes(&signed));

    // v3.7 (BUG-3 fix): a completed re-run with an unchanged staged job
    // reproduces the SAME manifest_hash — return the stored document
    // idempotently (zero transport calls). A genuinely changed manifest
    // (different staged objects/config) re-publishes as before.
    if stored_pub_at.is_some() {
        let stored_hash: String = conn
            .query_row(
                "SELECT manifest_hash FROM release WHERE release_id=?1 AND status='active'",
                [p.job.release_id.as_str()],
                |r| r.get(0),
            )
            .unwrap_or_default();
        if !stored_hash.is_empty() && stored_hash == manifest_hash {
            tracing::info!(
                "release {} already published with manifest {} — skipping manifest re-upload (§9.4.2 rule 3a)",
                p.job.release_id,
                &stored_hash[..16.min(stored_hash.len())]
            );
            insert_release(conn, &manifest)?; // idempotent (same values)
            return Ok(manifest);
        }
    }

    // 8. publish manifest + catalog event to the metadata channel (§12.6 order):
    // objects uploaded → replicas verified → manifest → event → bootstrap iff changed
    let meta_invite = metadata_channel_cli(conn)?;
    let mch = transport.resolve_or_join_channel(&meta_invite).await?;
    let catalog_key = identity.derive_catalog_key()?;
    let envelope_bytes = mv_protocol::seal_envelope(
        &catalog_key,
        mv_protocol::DocType::Manifest,
        1,
        0, // manifests are not sequenced
        &signed,
    )?;
    let src = std::io::Cursor::new(envelope_bytes);
    let env_len = src.get_ref().len() as u64;
    journal.reset_for_fresh_publish("manifest", 0);
    let manifest_journal = std::sync::Arc::new(journal.for_object(&p.job.release_id, "manifest", 0));
    mv_telegram::engine::upload_engine(
        std::sync::Arc::clone(&transport),
        governor,
        mch,
        Box::new(src),
        env_len,
        &eng_cfg,
        manifest_journal.clone(),
        cancel.clone(),
    )
    .await?;
    // U17 two-phase state machine: catalog envelopes have no separate
    // verify_replica read-back (their bytes are AEAD-sealed by construction),
    // so promote the journal row on successful finalize — matching the
    // pre-30.11 single-phase behaviour for this path.
    manifest_journal.note_state("verified");

    // 9. persist the release locally
    insert_release(conn, &manifest)?;
    Ok(manifest)
}

/// `add --publish`: stage + upload + manifest in one shot (legacy path).
#[allow(clippy::too_many_arguments)]
pub async fn publish_path(
    cfg: &Config,
    db_path: &Path,
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    source: &Path,
    metadata_json: Option<&Path>,
    confirm_parsed: bool,
    cancel: CancellationToken,
) -> Result<Manifest> {
    let _ = confirm_parsed; // --yes marks parsed fields publisher_confirmed
    let data_dir = db_path.parent().unwrap_or(Path::new(".")).to_path_buf();
    // v3.8 (SRD §13.1.5): bounded stage→upload overlap. Object k's upload
    // begins as soon as object k is SEALED, while objects k+1.. continue
    // staging behind it (bounded channel of capacity 1 = backpressure; one
    // upload stream under the run's single governor; the disk staging area
    // is the pipeline's buffer, bounded by the MV-101 quota). The manifest
    // is still built only after EVERY object passed replica verification.
    // `publish.pipeline_overlap = false` restores v3.7's fully sequential
    // stage-then-upload behavior.
    let (p, object_entries) = if cfg.publish.pipeline_overlap {
        let cfg_c = cfg.clone();
        let data_dir_c = data_dir.clone();
        let source_c = source.to_path_buf();
        let meta_c = metadata_json.map(|p| p.to_path_buf());
        let mut prefix = tokio::task::spawn_blocking(move || {
            prepare_release_prefix(&cfg_c, &data_dir_c, &source_c, meta_c.as_deref())
        })
        .await
        .map_err(|e| anyhow!("prepare task join failed: {e}"))??;
        let (tx, rx) = tokio::sync::mpsc::channel::<mv_engine::ObjectInfo>(1);
        let staging = prefix.staging.clone();
        let release_id = prefix.job.release_id.clone();
        let file_size = prefix.job.file_size;
        let record_size = cfg.record_size();
        let part_cap_bytes = (cfg.publish.upload_part_bytes as u64)
            .saturating_mul(mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS);
        let effective_object_target = cfg.publish.object_target_bytes.min(part_cap_bytes);
        let dek = prefix.dek.clone();
        let rid = prefix.rid;
        let np = prefix.np;
        let source = source.to_path_buf();
        let producer = tokio::task::spawn_blocking(move || {
            mv_engine::packer::encrypt_and_pack_streaming(
                &source,
                &staging,
                file_size,
                record_size,
                effective_object_target,
                &dek,
                &np,
                &rid,
                &mut |info| {
                    // blocking_send: the uploader holds the bounded(1) channel
                    // — if it is slower, the packer backpressures on disk I/O
                    // completion instead of accumulating unbounded buffers.
                    tx.blocking_send(info.clone()).map_err(|_| {
                        mv_engine::packer::PackerError::Io(std::io::Error::other(
                            "upload channel closed (upload aborted)",
                        ))
                    })
                },
            )
        });
        let entries = match upload_objects_streaming(
            cfg,
            db_path,
            std::sync::Arc::clone(&transport),
            conn,
            &release_id,
            rx,
            cancel.clone(),
        )
        .await
        {
            Ok(e) => e,
            Err(err) => {
                mark_publish_failed(conn, &release_id, &err);
                return Err(err);
            }
        };
        let pack = producer
            .await
            .map_err(|e| anyhow!("staging task join failed: {e}"))??;
        let pack_hash = hex32(&pack.file_sha256);
        if pack_hash != prefix.job.file_hash_hex {
            let err = anyhow!(
                "source file changed while staging (pre-hash {} != packed hash {})",
                prefix.job.file_hash_hex,
                pack_hash
            );
            mark_publish_failed(conn, &release_id, &err);
            return Err(err);
        }
        prefix.job.encrypted_size = pack.encrypted_size;
        prefix.job.record_count = pack.record_count;
        prefix.objects = pack.objects;
        (prefix, entries)
    } else {
        let cfg_c = cfg.clone();
        let data_dir_c = data_dir.clone();
        let source_c = source.to_path_buf();
        let meta_c = metadata_json.map(|p| p.to_path_buf());
        let p = tokio::task::spawn_blocking(move || {
            prepare_release(&cfg_c, &data_dir_c, &source_c, meta_c.as_deref())
        })
        .await
        .map_err(|e| anyhow!("prepare task join failed: {e}"))??;
        let object_entries =
            match upload_objects(cfg, db_path, std::sync::Arc::clone(&transport), conn, &p, cancel.clone()).await {
                Ok(e) => e,
                Err(err) => {
                    mark_publish_failed(conn, &p.job.release_id, &err);
                    return Err(err);
                }
            };
        (p, object_entries)
    };
    let m = match finish_publish(cfg, db_path, identity, transport.clone(), conn, &p, object_entries, cancel.clone()).await {
        Ok(m) => m,
        Err(err) => {
            mark_publish_failed(conn, &p.job.release_id, &err);
            return Err(err);
        }
    };
    directory_after_publish(cfg, identity, transport, conn, cancel).await;
    Ok(m)
}

fn mark_publish_failed(conn: &Connection, release_id: &str, err: &anyhow::Error) {
    let msg = err.to_string();
    let _ = conn.execute(
        "UPDATE release SET status='failed' WHERE release_id=?1 AND status != 'active'",
        [release_id],
    );
    let _ = conn.execute(
        "UPDATE upload_job SET state='failed', error=?1, updated_at=?2 \
         WHERE (release_id=?3 OR object_id LIKE ?4) AND state IN ('pending','uploading')",
        rusqlite::params![msg, mv_store::now_rfc3339(), release_id, format!("{release_id}_ob_%")],
    );
}

/// Finish one or every staged release (SRD §13.1 steps 6-9). Requires a live
/// transport; the staged objects + job bundle come from `stage_path`.
/// Distinct staged release ids, oldest first (M11.4 fix: `publish` with no
/// JOB_ID used to build ONE Prepared from ALL staged rows — mixing several
/// releases' objects under the FIRST release's DEK/job bundle into a single
/// corrupt manifest. Now every staged release publishes on its own).
pub fn staged_release_ids(conn: &Connection) -> Vec<String> {
    let mut st = match conn.prepare(
        "SELECT release_id, MIN(created_at) FROM staged_object GROUP BY release_id ORDER BY 2",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    st.query_map([], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
}

pub async fn publish_staged(
    cfg: &Config,
    db_path: &Path,
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    release_id: Option<&str>,
    cancel: CancellationToken,
) -> Result<Vec<Manifest>> {
    // no JOB_ID: publish every staged release, one manifest each. Errors on
    // one release abort the run (the journal makes re-runs incremental).
    if release_id.is_none() {
        let mut out = Vec::new();
        for rid in staged_release_ids(conn) {
            let m = publish_staged_one(cfg, db_path, identity, transport.clone(), conn, &rid, cancel.clone()).await?;
            out.push(m);
        }
        if out.is_empty() {
            return Err(anyhow!("no staged objects found (run `mediavault add` first)"));
        }
        return Ok(out);
    }
    publish_staged_one(cfg, db_path, identity, transport, conn, release_id.unwrap_or(""), cancel)
        .await
        .map(|m| vec![m])
}

async fn publish_staged_one(
    cfg: &Config,
    db_path: &Path,
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    release_id: &str,
    cancel: CancellationToken,
) -> Result<Manifest> {
    let mut sel = conn.prepare(
        "SELECT object_id, staging_path, object_sha256, encrypted_size, record_first, record_count, sealed_stat \
         FROM staged_object WHERE release_id = ?1 ORDER BY object_id",
    )?;
    let rows = sel
        .query_map(rusqlite::params![release_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        return Err(anyhow!("no staged objects found (run `mediavault add` first)"));
    }
    let staging = db_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("staging")
        .join(release_id);
    let job: StagedJob = serde_json::from_str(
        &std::fs::read_to_string(staging.join("job.json"))
            .with_context(|| format!("read staged job bundle {}", staging.display()))?,
    )?;
    let mut dek = [0u8; 32];
    for (i, b) in job.dek_hex.as_bytes().chunks(2).enumerate() {
        dek[i] = u8::from_str_radix(std::str::from_utf8(b)?, 16)?;
    }
    let dek = Zeroizing::new(dek);
    let mut rid = [0u8; 12];
    for (i, b) in job.rid_hex.as_bytes().chunks(2).enumerate() {
        rid[i] = u8::from_str_radix(std::str::from_utf8(b)?, 16)?;
    }
    let np: [u8; 16] = mv_protocol::unb64(&job.np_b64)
        .ok_or_else(|| anyhow!("nonce prefix: invalid base64"))?
        .try_into()
        .map_err(|_| anyhow!("nonce prefix: expected 16 bytes"))?;
    let hex32arr = |sha: &str| -> Result<[u8; 32]> {
        let mut out = [0u8; 32];
        for (i, b) in sha.as_bytes().chunks(2).enumerate() {
            out[i] = u8::from_str_radix(std::str::from_utf8(b)?, 16)?;
        }
        Ok(out)
    };
    let mut objects: Vec<mv_engine::ObjectInfo> = Vec::new();
    for (_, path, sha, esz, rf, rc, sealed_stat) in &rows {
        objects.push(mv_engine::ObjectInfo {
            object_index: 0, // recomputed from order below
            staging_path: PathBuf::from(path),
            object_sha256: hex32arr(sha)?,
            encrypted_size: *esz as u64,
            record_first: *rf as u64,
            record_count: *rc as u64,
            sealed_stat: sealed_stat.clone(),
        });
    }
    // restore object_index from the staged order (monotonic in object_id)
    let mut objects = objects;
    for (idx, o) in objects.iter_mut().enumerate() {
        o.object_index = idx as u64;
    }
    let p = Prepared {
        job,
        dek,
        rid,
        np,
        staging,
        objects,
    };
    let _ = conn.execute(
        "UPDATE release SET status='publishing' WHERE release_id=?1 AND status != 'active'",
        [release_id],
    );
    let object_entries = match upload_objects(cfg, db_path, std::sync::Arc::clone(&transport), conn, &p, cancel.clone()).await {
        Ok(e) => e,
        Err(err) => {
            mark_publish_failed(conn, release_id, &err);
            return Err(err);
        }
    };
    let m = match finish_publish(cfg, db_path, identity, transport.clone(), conn, &p, object_entries, cancel.clone()).await {
        Ok(m) => m,
        Err(err) => {
            mark_publish_failed(conn, release_id, &err);
            return Err(err);
        }
    };
    // M11.4 live-test fix (found live): the staged `publish` CLI path used to
    // end at the manifest + directory/nostr records and NEVER published the
    // catalog snapshot/event — consumers cached the manifest but their
    // catalog_entry rows (what search and streams are built from) never
    // appeared, so the release was undiscoverable. Publish the snapshot now,
    // exactly like `add --publish` does (§13.1 steps 8-9).
    if let Err(err) = publish_snapshot(identity, db_path, transport.clone(), conn, cancel.clone()).await {
        mark_publish_failed(conn, release_id, &err);
        return Err(err);
    }
    directory_after_publish(cfg, identity, transport, conn, cancel).await;
    Ok(m)
}

/// v3.2 §8.6.4: after a successful release publish, bump registry_sequence and
/// post the signed bootstrap to the DIRECTORY channel (primary discovery).
/// A failed publish is a RETRIABLE state — logged, never fatal (§18.2).
async fn directory_after_publish(
    cfg: &Config,
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) {
    if cfg.directory.enabled && cfg.directory.publish_on_release {
        match publish_directory_record(identity, transport, conn, cancel.clone()).await {
            Ok(seq) => println!("directory record published (registry_sequence {seq})"),
            Err(e) => tracing::warn!("directory publish failed (retriable, never fatal): {e}"),
        }
    }
    nostr_after_publish(cfg, identity, conn, cancel).await;
}

/// M11.1 (SRD v3.5 §8.7.5 rule 4): a channel-topology change (add / remove /
/// verify of a metadata, storage or directory channel) IS a registry update.
/// Called after every `channel …` mutation: if the channel table changed
/// since the last publish, bump registry_sequence and re-publish the
/// re-signed bootstrap envelope to BOTH registries — without waiting for the
/// next release publish. No-op when the set is unchanged. The hash is stored
/// BEFORE the publishes: a failed publish keeps the new hash (the change is
/// real; the publish is a retriable §18.2 state, redone by the next
/// `directory publish` / `nostr publish` / release).
pub async fn auto_registry_update(
    cfg: &Config,
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) -> Result<Option<(u64, usize, usize)>> {
    let rows: Vec<(String, String, Option<String>, Option<i64>, i64)> = {
        let mut st = conn.prepare(
            "SELECT label, kind, invite_hash, tg_channel_id, verified FROM channel ORDER BY label",
        )?;
        let mapped = st.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        mapped.filter_map(|r| r.ok()).collect()
    };
    let mut fp = Sha256::new();
    for r in &rows {
        fp.update(r.0.as_bytes());
        fp.update([1]);
        fp.update(r.1.as_bytes());
        fp.update([2]);
        fp.update(r.2.as_deref().unwrap_or("").as_bytes());
        fp.update([3]);
        fp.update(r.3.map(|v| v.to_le_bytes()).unwrap_or([0u8; 8]).as_slice());
        fp.update([4]);
        fp.update(r.4.to_le_bytes().as_slice());
    }
    let digest = hex::encode(fp.finalize());
    let prev = mv_store::get_setting(conn, "channels_hash")?;
    if prev.as_deref() == Some(digest.as_str()) {
        return Ok(None);
    }
    mv_store::set_setting(conn, "channels_hash", &digest)?;
    let seq = publish_directory_record(identity, transport, conn, cancel.clone()).await?;
    let rep = publish_fabric_record(cfg, identity, conn, cancel).await?;
    let acks = |w: &Vec<mv_nostr::RelayWrite>| w.iter().filter(|x| x.ok).count();
    Ok(Some((seq, acks(&rep.shard_writes), acks(&rep.root_writes))))
}

/// v3.4 §8.7.5: publish the SAME signed bootstrap envelope to the Nostr
/// discovery fabric (shard + root tiers, quorum-checked, failover copies).
/// Runs after EVERY release publish when `[nostr] enabled` (default) — with
/// no directory channel configured this is the ONLY automatic registry.
/// Failures are retriable §18.2 states, never fatal.
async fn nostr_after_publish(
    cfg: &Config,
    identity: &PublisherIdentity,
    conn: &Connection,
    cancel: CancellationToken,
) {
    if !cfg.nostr.enabled {
        return;
    }
    match publish_fabric_record(cfg, identity, conn, cancel).await {
        Ok(report) => {
            let shard_acks = report.shard_writes.iter().filter(|w| w.ok).count();
            let root_acks = report.root_writes.iter().filter(|w| w.ok).count();
            println!(
                "nostr fabric publish: {} shard ack(s), {} root ack(s){}",
                shard_acks,
                root_acks,
                if report.all_ok() { "" } else { " (partial — retriable)" }
            );
        }
        Err(e) => tracing::warn!("nostr fabric publish failed (retriable, never fatal): {e}"),
    }
}

/// Build the current bootstrap, sign it, and push it to both fabric tiers.
pub async fn publish_fabric_record(
    cfg: &Config,
    identity: &PublisherIdentity,
    conn: &Connection,
    cancel: CancellationToken,
) -> Result<mv_nostr::PublishReport> {
    let meta_invite = metadata_channel_cli(conn)?;
    let seq: u64 = mv_store::get_setting(conn, "directory_seq")?
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let prev_hash = mv_store::get_setting(conn, "directory_prev_hash")?;
    let doc = crate::publishers::build_bootstrap(
        identity,
        &meta_invite,
        "MediaVault Shelf",
        seq.max(1),
        prev_hash,
        directory_channel_ref(conn)?,
    );
    let signed = mv_protocol::sign_document(&doc, &identity.signing)?;
    let seed = identity.nostr_seed();
    let npub = mv_nostr::keys::nostr_pubkey_hex_from_seed(&seed)?;
    // SRD §8.3.1: mock:// relay names run on the in-process mock fabric;
    // wss:// targets use the real client under `live-nostr`.
    let mut all_relays = cfg.nostr.relay_pool.clone();
    all_relays.extend(cfg.nostr.root_relays.iter().cloned());
    let transport: std::sync::Arc<dyn mv_nostr::NostrTransport> =
        mv_nostr::transport_for(&all_relays).map_err(|e| anyhow!("{e}"))?;
    let report = mv_nostr::publish_fabric(
        transport.as_ref(),
        &signed,
        &identity.publisher_id(),
        &seed,
        &npub,
        &cfg.nostr.relay_pool,
        &cfg.nostr.root_relays,
        cfg.nostr.shard_count,
        cfg.nostr.relays_per_shard,
        cfg.nostr.write_quorum_shard,
        cfg.nostr.write_quorum_root,
        std::time::Duration::from_secs(cfg.nostr.publish_timeout_seconds),
        cancel,
    )
    .await?;
    for w in report.shard_writes.iter().chain(report.root_writes.iter()) {
        mv_store::nostr_relay_note(conn, &w.relay, "publish", w.ok, &w.detail);
    }
    Ok(report)
}

/// v3.4: the directory-channel pointer for bootstrap records (§8.6.2).
fn directory_channel_ref(conn: &Connection) -> Result<Option<mv_protocol::MetadataChannelRef>> {
    let dir_ref: Option<String> = conn
        .query_row(
            "SELECT CASE WHEN invite_hash IS NULL OR invite_hash='' THEN '#' || tg_channel_id ELSE invite_hash END
             FROM channel WHERE kind='directory' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    Ok(dir_ref.map(|invite_hash| mv_protocol::MetadataChannelRef {
        provider: "telegram".into(),
        invite_hash,
        channel_id_hint: None,
    }))
}

/// Build + sign + post the directory record (mvd-<publisher_id>-<seq>.json).
pub async fn publish_directory_record(
    identity: &PublisherIdentity,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) -> Result<u64> {
    let dir_ref = directory_channel_ref(conn)?
        .ok_or_else(|| anyhow!("no directory channel configured (channel add --kind directory)"))?;
    let meta_invite = metadata_channel_cli(conn)?;
    let seq: u64 = mv_store::get_setting(conn, "directory_seq")?
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    let prev_hash = mv_store::get_setting(conn, "directory_prev_hash")?;
    let doc = crate::publishers::build_bootstrap(
        identity,
        &meta_invite,
        "MediaVault Shelf",
        seq,
        prev_hash,
        Some(dir_ref.clone()),
    );
    let signed = mv_protocol::sign_document(&doc, &identity.signing)?;
    let name = format!("mvd-{}-{}.json", identity.publisher_id(), seq);
    let ch = transport
        .resolve_or_join_channel(&dir_ref.invite_hash)
        .await
        .map_err(|e| anyhow!("resolve/join directory channel: {e}"))?;
    let uploaded = transport
        .send_document_named(&ch, &name, signed.clone(), cancel)
        .await
        .map_err(|e| anyhow!("directory publish: {e}"))?;
    let hash = hex32(&Sha256::digest(&signed).into());
    mv_store::set_setting(conn, "directory_seq", &seq.to_string())?;
    mv_store::set_setting(conn, "directory_prev_hash", &hash)?;
    println!(
        "directory record {name} posted (channel {}, message {})",
        ch.channel_id, uploaded.message_id
    );
    Ok(seq)
}


pub fn ai_extract_cached(
    cfg: &Config,
    data_dir: &Path,
    name: &str,
    folder: &str,
    hints: &str,
) -> Result<Option<mv_meta::ai::AiMeta>> {
    // audit §2.6: effective-request cache key (provider/route/context/folder
    // only when transmitted)
    let key = mv_meta::ai::cache_key(
        name,
        folder,
        &cfg.ai.model,
        hints,
        &cfg.ai.provider,
        &cfg.ai.base_url,
        &cfg.ai.extra_context,
        cfg.ai.send_folder_name,
    );
    let conn = mv_store::open(&data_dir.join("mediavault.db"))?;
    if cfg.ai.cache_days > 0 {
        if let Ok(json) = conn.query_row(
            "SELECT response_json FROM ai_cache WHERE cache_key=?1 AND expires_at > ?2",
            rusqlite::params![key, mv_store::now_rfc3339()],
            |r| r.get::<_, String>(0),
        ) {
            if let Ok(m) = serde_json::from_str(&json) {
                return Ok(Some(m));
            }
        }
    }
    let fut = mv_meta::ai::extract(
        &cfg.ai,
        name,
        if cfg.ai.send_folder_name { Some(folder) } else { None },
        hints,
    );
    let res = tokio::task::block_in_place(|| match tokio::runtime::Handle::try_current() {
        Ok(h) => h.block_on(fut),
        Err(_) => {
            let rt = tokio::runtime::Runtime::new().expect("runtime");
            rt.block_on(fut)
        }
    });
    match res {
        Ok(Some(m)) => {
            let expires_at = {
                let days = cfg.ai.cache_days.max(1);
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
                    + days * 86400;
                mv_store::now_rfc3339_from_secs(secs)
            };
            let json = serde_json::to_string(&m)?;
            conn.execute(
                "INSERT OR REPLACE INTO ai_cache(cache_key, model, prompt_version, response_json, created_at, expires_at)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                rusqlite::params![
                    key,
                    cfg.ai.model,
                    mv_meta::ai::PROMPT_VERSION as i64,
                    json,
                    mv_store::now_rfc3339(),
                    expires_at
                ],
            )?;
            Ok(Some(m))
        }
        Ok(None) => Ok(None),
        Err(e) => Err(anyhow!(e)),
    }
}

/// Publish a catalog SNAPSHOT covering every active release (§12.3).
pub async fn publish_snapshot(
    identity: &PublisherIdentity,
    db_path: &Path,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    cancel: CancellationToken,
) -> Result<()> {
    let governor = std::sync::Arc::new(mv_telegram::TelegramGovernor::default());
    let entries: Vec<mv_protocol::SnapshotEntry> = {
        let mut st = conn.prepare(
            "SELECT r.release_id, r.title_id, r.manifest_hash, t.kind, t.primary_title, t.year,
                    t.external_ids, r.video, r.audio_tracks, r.subtitle_tracks, r.file_size,
                    r.original_filename, r.status
             FROM release r JOIN title t ON t.title_id = r.title_id WHERE r.status='active'",
        )?;
        let rows = st
            .query_map([], |r| {
                let year: Option<i64> = r.get(5)?;
                let ids_json: Option<String> = r.get(6)?;
                let video_json: Option<String> = r.get(7)?;
                let audio_json: Option<String> = r.get(8)?;
                let subs_json: Option<String> = r.get(9)?;
                let primary_title: String = r.get(4)?;
                let fname: Option<String> = r.get(11)?;
                let external_ids: Vec<mv_protocol::ExternalId> = ids_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok())
                    .unwrap_or_default();
                let video: Option<mv_protocol::VideoInfo> =
                    video_json.as_deref().and_then(|j| serde_json::from_str(j).ok());
                let audio: Vec<mv_protocol::AudioTrack> = audio_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok())
                    .unwrap_or_default();
                let subs: Vec<mv_protocol::SubtitleTrack> = subs_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok())
                    .unwrap_or_default();
                let audio_langs: Vec<String> =
                    audio.iter().filter_map(|a| a.lang_bcp47.clone()).collect();
                let sub_langs: Vec<String> =
                    subs.iter().filter_map(|sl| sl.lang_bcp47.clone()).collect();
                // search_blob = title + external ids + filename (§12.3)
                let mut blob = primary_title.to_lowercase();
                for e in &external_ids {
                    blob.push(' ');
                    blob.push_str(&e.id.to_lowercase());
                }
                if let Some(f) = &fname {
                    blob.push(' ');
                    blob.push_str(&f.to_lowercase());
                }
                Ok(mv_protocol::SnapshotEntry {
                    title_id: r.get(1)?,
                    release_id: r.get(0)?,
                    manifest_hash: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    kind: r.get(3)?,
                    primary_title,
                    year,
                    external_ids,
                    search_blob: blob,
                    quality: mv_protocol::SnapshotQuality {
                        resolution: video.as_ref().and_then(|v| v.resolution.clone()),
                        codec: video.as_ref().and_then(|v| v.codec.clone()),
                        hdr: video.as_ref().and_then(|v| v.hdr.clone()),
                        size: r.get::<_, i64>(10)? as u64,
                        audio_langs: Some(audio_langs),
                        subtitle_langs: Some(sub_langs),
                    },
                    series: None,
                    status: r.get(12)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    // v3.7 (BUG-3 fix, SRD §9.4.2 rule 3a extended to the aux document): a
    // re-run of an already-completed publish must not churn a new snapshot
    // document into the metadata channel. The catalog STATE (entries, seq
    // excluded) is fingerprinted; if the fingerprint matches the last
    // SUCCESSFUL snapshot publish and its upload_job row is still `verified`,
    // the sealed snapshot on the metadata channel already reflects exactly
    // this state — skip (zero transport calls). Any catalog change (new
    // release, withdraw, edit) changes the fingerprint and re-publishes.
    // NOTE: this must run BEFORE next_seq(), which persists the increment.
    let snapshot_state_hash: String = {
        let mut h = Sha256::new();
        h.update(&serde_json::to_vec(&entries).context("fingerprint snapshot entries")?);
        hex::encode(h.finalize())
    };
    let snapshot_verified: bool = conn
        .query_row(
            "SELECT state FROM upload_job WHERE object_id='snapshot' AND replica_index=0",
            [],
            |r| r.get::<_, String>(0),
        )
        .map(|st| st == "verified")
        .unwrap_or(false);
    // The fingerprint is bound to the CURRENT metadata-channel invite: a
    // channel migration (§8.7.5 rule 4 / MIGRATION RULE §12.7) must re-publish
    // the snapshot to the NEW channel even though the catalog is unchanged.
    let meta_invite_for_fp = metadata_channel_cli(conn)?;
    let fingerprint = format!("{meta_invite_for_fp}:{snapshot_state_hash}");
    if snapshot_verified
        && mv_store::get_setting(conn, "snapshot_state_hash")?.as_deref() == Some(fingerprint.as_str())
    {
        tracing::info!("catalog unchanged since the last published snapshot — skipping re-upload (§9.4.2 rule 3a)");
        return Ok(());
    }
    let snap = mv_protocol::Snapshot {
        schema: "mv.snapshot".into(),
        major: 1,
        minor: 0,
        publisher_id: identity.publisher_id(),
        seq: next_seq(conn),
        entries,
        issued_at: mv_store::now_rfc3339(),
        signature: None,
    };
    snap.validate()?;
    let signed = mv_protocol::sign_document(&snap, &identity.signing)?;
    let catalog_key = identity.derive_catalog_key()?;
    let env = mv_protocol::seal_envelope(&catalog_key, mv_protocol::DocType::Snapshot, 1, snap.seq, &signed)?;
    let meta_invite = metadata_channel_cli(conn)?;
    let mch = transport.resolve_or_join_channel(&meta_invite).await?;
    let eng_cfg = mv_telegram::engine::UploadEngineConfig::default();
    let journal = SqliteJournal::open(db_path)?;
    journal.reset_for_fresh_publish("snapshot", 0);
    let src = std::io::Cursor::new(env);
    let env_len = src.get_ref().len() as u64;
    let snapshot_journal = std::sync::Arc::new(journal.for_object("", "snapshot", 0));
    mv_telegram::engine::upload_engine(
        std::sync::Arc::clone(&transport),
        governor,
        mch,
        Box::new(src),
        env_len,
        &eng_cfg,
        snapshot_journal.clone(),
        cancel,
    )
    .await?;
    // U17 two-phase state machine: promote the snapshot journal row on
    // successful finalize (no separate verify_replica read-back for the
    // AEAD-sealed catalog envelope — pre-30.11 behaviour).
    snapshot_journal.note_state("verified");
    // v3.7 (BUG-3 fix): remember the fingerprint ONLY after a successful
    // upload — a failed publish stays a retriable §18.2 state.
    mv_store::set_setting(conn, "snapshot_state_hash", &fingerprint)?;
    Ok(())
}

/// Withdraw a release: tombstone event + local status (§12.5, §13.4).
pub async fn withdraw(
    identity: &PublisherIdentity,
    db_path: &Path,
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    conn: &Connection,
    release_id: &str,
    cancel: CancellationToken,
) -> Result<()> {
    conn.execute(
        "UPDATE release SET status='withdrawn' WHERE release_id=?1",
        [release_id],
    )?;
    let governor = std::sync::Arc::new(mv_telegram::TelegramGovernor::default());
    let entry = mv_protocol::SnapshotEntry {
        title_id: conn
            .query_row(
                "SELECT title_id FROM release WHERE release_id=?1",
                [release_id],
                |r| r.get(0),
            )
            .unwrap_or_default(),
        release_id: release_id.to_string(),
        manifest_hash: String::new(),
        kind: "movie".into(),
        primary_title: String::new(),
        year: None,
        external_ids: vec![],
        search_blob: String::new(),
        quality: mv_protocol::SnapshotQuality {
            resolution: None,
            codec: None,
            hdr: None,
            size: 0,
            audio_langs: None,
            subtitle_langs: None,
        },
        series: None,
        status: "withdrawn".into(),
    };
    let ev = mv_protocol::Event {
        schema: "mv.event".into(),
        major: 1,
        minor: 0,
        publisher_id: identity.publisher_id(),
        seq: next_seq(conn),
        prev_event_hash: None,
        event: "release_withdrawn".into(),
        payload: entry,
        issued_at: mv_store::now_rfc3339(),
        signature: None,
    };
    ev.validate()?;
    let signed = mv_protocol::sign_document(&ev, &identity.signing)?;
    let catalog_key = identity.derive_catalog_key()?;
    let env = mv_protocol::seal_envelope(&catalog_key, mv_protocol::DocType::Event, 1, ev.seq, &signed)?;
    let meta_invite = metadata_channel_cli(conn)?;
    let mch = transport.resolve_or_join_channel(&meta_invite).await?;
    let eng_cfg = mv_telegram::engine::UploadEngineConfig::default();
    let journal = SqliteJournal::open(db_path)?;
    journal.reset_for_fresh_publish("withdraw", 0);
    let src = std::io::Cursor::new(env);
    let env_len = src.get_ref().len() as u64;
    mv_telegram::engine::upload_engine(
        std::sync::Arc::clone(&transport),
        governor,
        mch,
        Box::new(src),
        env_len,
        &eng_cfg,
        std::sync::Arc::new(journal.for_object(release_id, "withdraw", 0)),
        cancel,
    )
    .await?;
    Ok(())
}

fn apply_manual(meta: &mut mv_meta::ExtractedMeta, manual: mv_meta::ExtractedMeta) {
    use mv_meta::Provenance;
    let pc = Provenance::PublisherConfirmed;
    macro_rules! take {
        ($f:ident) => {
            if let Some(v) = manual.$f.value {
                meta.$f = mv_meta::Field::some(v, pc);
            }
        };
    }
    take!(primary_title);
    take!(year);
    take!(season);
    take!(episode);
    take!(episode_title);
    take!(resolution);
    take!(codec);
    take!(hdr);
    take!(source);
    take!(edition);
    take!(release_group);
    take!(imdb_id);
    if let Some(v) = manual.audio_langs.value {
        meta.audio_langs = mv_meta::Field::some(v, pc);
    }
    if let Some(v) = manual.subtitle_langs.value {
        meta.subtitle_langs = mv_meta::Field::some(v, pc);
    }
}

fn label_of(meta: &mv_meta::ExtractedMeta) -> String {
    let mut parts = Vec::new();
    if let Some(v) = &meta.resolution.value { parts.push(v.clone()); }
    if let Some(v) = &meta.codec.value { parts.push(v.clone()); }
    if let Some(v) = &meta.hdr.value { parts.push(v.clone()); }
    if let Some(v) = &meta.source.value { parts.push(v.clone()); }
    if parts.is_empty() { "release".into() } else { parts.join(".") }
}

fn entity_of(kind: &str) -> String {
    match kind { "episode" => "series".into(), _ => "movie".into() }
}

fn hex32(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn metadata_channel_cli(conn: &Connection) -> Result<String> {
    conn.query_row(
        "SELECT CASE WHEN invite_hash IS NULL OR invite_hash='' \
         THEN '#' || tg_channel_id ELSE invite_hash END \
         FROM channel WHERE kind='metadata' LIMIT 1",
        [],
        |r| r.get(0),
    )
    .map_err(|_| anyhow!("no metadata channel configured"))
}

fn next_seq(conn: &Connection) -> u64 {
    // NOTE: the expression yields an INTEGER — get::<i64>. A String get fails
    // with InvalidColumnType and silently degraded every seq to 1 (found live).
    let next: u64 = conn
        .query_row(
            "SELECT COALESCE(MAX(CAST(value AS INTEGER)),0)+1 FROM setting WHERE key='catalog_seq'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v.max(1) as u64)
        .unwrap_or(1);
    // persist so the NEXT call returns this+1 (§12.4 strictly increasing seq;
    // a snapshot/event seq must never repeat)
    let _ = mv_store::set_setting(conn, "catalog_seq", &next.to_string());
    next
}

fn insert_release(conn: &Connection, m: &Manifest) -> Result<()> {
    conn.execute(
        "INSERT INTO title(title_id, kind, primary_title, year, external_ids) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(title_id) DO UPDATE SET kind=excluded.kind, primary_title=excluded.primary_title,
           year=excluded.year, external_ids=excluded.external_ids",
        rusqlite::params![
            m.title_id,
            m.title.kind,
            m.title.primary_title,
            m.title.year,
            serde_json::to_string(&m.title.external_ids)?,
        ],
    )?;
    conn.execute(
        "INSERT INTO release(release_id, title_id, label, original_filename, file_size, file_sha256,
            record_size, record_count, encrypted_size, nonce_prefix, dek_envelope, video, audio_tracks, subtitle_tracks, provenance, status, manifest_hash, published_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,'active',?16,?17)
         ON CONFLICT(release_id) DO UPDATE SET status='active', manifest_hash=excluded.manifest_hash",
        rusqlite::params![
            m.release_id,
            m.title_id,
            m.release.label,
            m.release.original_filename,
            m.release.file_size as i64,
            m.release.file_sha256,
            m.encryption.record_size as i64,
            m.encryption.record_count as i64,
            m.encryption.encrypted_size as i64,
            m.encryption.nonce_prefix.as_bytes(),
            serde_json::to_string(&m.encryption.dek_envelope)?,
            serde_json::to_string(&m.release.video)?,
            serde_json::to_string(&m.release.audio_tracks)?,
            serde_json::to_string(&m.release.subtitle_tracks)?,
            serde_json::to_string(&m.provenance)?,
            m.manifest_hash,
            m.published_at,
        ],
    )?;
    Ok(())
}

/// Verify an uploaded replica per §9.4: document size matches + first/last
/// part hash matches the staged object (cheap end-to-end proof).
async fn verify_replica(
    transport: &dyn mv_telegram::TelegramTransport,
    governor: &mv_telegram::TelegramGovernor,
    dr: &mv_telegram::DocumentRef,
    obj: &mv_engine::ObjectInfo,
    full_hash: bool,
    cancel: CancellationToken,
) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
    let cfg = mv_telegram::engine::DownloadEngineConfig::default();
    let part = 262144u64;
    // v3.8 (SRD §R, bounded memory): compare only the needed slices. The old
    // code read the ENTIRE staged artifact into RAM just to compare two
    // 256 KiB slices — a 1.8 GB allocation per object per replica.
    let read_staged = async |offset: u64, len: u64| -> Result<Vec<u8>> {
        let mut f = tokio::fs::File::open(&obj.staging_path).await?;
        f.seek(SeekFrom::Start(offset)).await?;
        let mut buf = vec![0u8; len as usize];
        f.read_exact(&mut buf).await?;
        Ok(buf)
    };
    // v3.6 (MV-103): `publish.verify_full_hash = true` upgrades the
    // head/tail spot check to a full byte comparison of the replica —
    // streamed in bounded 4 MiB chunks (never two whole-object buffers).
    if full_hash {
        let chunk = 4 * 1024 * 1024u64;
        let mut pos = 0u64;
        while pos < obj.encrypted_size {
            if cancel.is_cancelled() {
                return Err(anyhow!(mv_telegram::TelegramError::Cancelled));
            }
            let len = chunk.min(obj.encrypted_size - pos);
            let remote = mv_telegram::engine::download_range_with_retry(
                transport, governor, dr, pos, len, &cfg, cancel.clone(),
            ).await?;
            let staged = read_staged(pos, len).await?;
            if remote[..] != staged[..] {
                return Err(anyhow!("replica full hash mismatch at offset {pos}"));
            }
            pos += len;
        }
        return Ok(());
    }
    let head_len = part.min(obj.encrypted_size);
    let head = mv_telegram::engine::download_range_with_retry(transport, governor, dr, 0, head_len, &cfg, cancel.clone()).await?;
    if head.len() as u64 != head_len {
        return Err(anyhow!("replica head size mismatch"));
    }
    let staged_head = read_staged(0, head_len).await?;
    if head[..] != staged_head[..] {
        return Err(anyhow!("replica head hash mismatch"));
    }
    let tail_off = obj.encrypted_size.saturating_sub(part);
    let tail_len = obj.encrypted_size - tail_off;
    let tail = mv_telegram::engine::download_range_with_retry(transport, governor, dr, tail_off, tail_len, &cfg, cancel).await?;
    let staged_tail = read_staged(tail_off, tail_len).await?;
    if tail[..] != staged_tail[..] {
        return Err(anyhow!("replica tail hash mismatch"));
    }
    Ok(())
}

/// v3.6 (MV-110) + P0-6/U5: streaming per-record ciphertext digests over the
/// staged objects, in release record order, then the Merkle root.
fn compute_record_merkle_root(
    objects: &[mv_engine::ObjectInfo],
    file_size: u64,
    record_size: u64,
) -> Result<[u8; 32]> {
    use std::io::Read;
    let mut leaves: Vec<[u8; 32]> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    for obj in objects {
        let f = std::fs::File::open(&obj.staging_path)?;
        let mut reader = std::io::BufReader::with_capacity(1024 * 1024, f);
        for k in 0..obj.record_count {
            let idx = obj.record_first + k;
            let wire_len =
                mv_engine::layout::record_wire_size(idx, file_size, record_size) as usize;
            if buf.len() < wire_len {
                buf.resize(wire_len, 0u8);
            }
            reader.read_exact(&mut buf[..wire_len]).map_err(|e| {
                anyhow!(
                    "staged object {} truncated at record {idx}: {e}",
                    obj.staging_path.display()
                )
            })?;
            leaves.push(mv_protocol::sha256_bytes(&buf[..wire_len]));
        }
    }
    Ok(mv_protocol::merkle::root(&leaves))
}

/// Upload one replica of one staged object through the parallel adaptive
/// engine (v3.6 §9.4.1) with journal-backed resume.
#[allow(clippy::too_many_arguments)]
async fn upload_replica(
    transport: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    governor: &std::sync::Arc<mv_telegram::TelegramGovernor>,
    ch: &mv_telegram::ChannelRef,
    label: &str,
    invite: &str,
    obj: &mv_engine::ObjectInfo,
    eng_cfg: &mv_telegram::engine::UploadEngineConfig,
    journal: std::sync::Arc<ObjectJournal>,
    src: tokio::fs::File,
    cancel: CancellationToken,
) -> Result<mv_telegram::UploadedDocument> {
    let job = mv_telegram::engine::upload_engine(
        transport,
        std::sync::Arc::clone(governor),
        mv_telegram::ChannelRef {
            channel_id: ch.channel_id,
            invite_hash: invite.to_string(),
            label: Some(label.to_string()),
        },
        Box::new(src),
        obj.encrypted_size,
        eng_cfg,
        journal as std::sync::Arc<dyn mv_telegram::UploadJournalSink>,
        cancel,
    )
    .await?;
    Ok(job.uploaded)
}

/// SQLite-backed upload journal sink (§13.2): per (object, replica) part acks,
/// resume state, error text. Shares a single pooled WAL connection across all
/// objects in a publish run (U15).
pub struct SqliteJournal {
    conn: std::sync::Arc<std::sync::Mutex<Connection>>,
}

pub struct ObjectJournal {
    conn: std::sync::Arc<std::sync::Mutex<Connection>>,
    object_id: String,
    replica_index: usize,
    file_id: std::sync::Mutex<Option<i64>>,
}

impl SqliteJournal {
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = mv_store::open(db_path)?;
        Ok(Self {
            conn: std::sync::Arc::new(std::sync::Mutex::new(conn)),
        })
    }
    fn random_id_key(object_id: &str, replica_index: usize) -> String {
        format!("upload_random_id:{object_id}:{replica_index}")
    }
    /// Reset one metadata-document journal row (manifest/snapshot/withdraw use
    /// STATIC object ids, so a fresh publish must not inherit the previous
    /// publish's completed state — SRD §9.4: stale next_part/file_id are only
    /// valid for resuming THE SAME object, never the next one). Release object
    /// rows (ob_<n>) are NOT reset: their resume state is authoritative.
    pub fn reset_for_fresh_publish(&self, object_id: &str, replica_index: usize) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "UPDATE upload_job SET file_id=NULL, next_part=0, part_acks=NULL, uploaded_doc=NULL,
             state='pending', updated_at=?1
             WHERE object_id=?2 AND replica_index=?3",
            rusqlite::params![mv_store::now_rfc3339(), object_id, replica_index as i64],
        );
        let _ = conn.execute(
            "DELETE FROM setting WHERE key=?1",
            [Self::random_id_key(object_id, replica_index)],
        );
    }
    pub fn for_object(&self, release_id: &str, object_id: &str, replica_index: usize) -> ObjectJournal {
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = conn.execute(
                "INSERT OR IGNORE INTO upload_job(release_id, object_id, replica_index, channel_label, state, next_part, updated_at)
                 VALUES (?1, ?2, ?3, '', 'pending', 0, ?4)",
                rusqlite::params![release_id, object_id, replica_index as i64, mv_store::now_rfc3339()],
            );
            if !release_id.is_empty() {
                let _ = conn.execute(
                    "UPDATE upload_job SET release_id=?1 WHERE object_id=?2 AND replica_index=?3 AND (release_id IS NULL OR release_id='')",
                    rusqlite::params![release_id, object_id, replica_index as i64],
                );
            }
        }
        ObjectJournal {
            conn: std::sync::Arc::clone(&self.conn),
            object_id: object_id.to_string(),
            replica_index,
            file_id: std::sync::Mutex::new(None),
        }
    }
}

impl mv_telegram::UploadJournalSink for ObjectJournal {
    fn ack_part(&self, file_id: i64, part: u32) {
        *self.file_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(file_id);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        // v3.6 §9.4.1: parts are acked out of order by the parallel pipeline —
        // the durable `part_acks` BITMAP is authoritative, `next_part` keeps
        // the contiguous-prefix view for CLI diagnostics.
        let (mut bitmap, next_part) = self.read_acks_locked(&conn);
        let byte = part as usize / 8;
        if bitmap.len() <= byte {
            bitmap.resize(byte + 1, 0u8);
        }
        bitmap[byte] |= 1 << (part % 8);
        let next = next_part.max(part + 1);
        let _ = conn.execute(
            "UPDATE upload_job SET file_id=?1, next_part=?2, part_acks=?3, state='uploading', updated_at=?4
             WHERE object_id=?5 AND replica_index=?6",
            rusqlite::params![
                file_id,
                next as i64,
                bitmap,
                mv_store::now_rfc3339(),
                self.object_id,
                self.replica_index as i64
            ],
        );
    }
    fn note_state(&self, state: &str) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "UPDATE upload_job SET state=?1, updated_at=?2 WHERE object_id=?3 AND replica_index=?4",
            rusqlite::params![state, mv_store::now_rfc3339(), self.object_id, self.replica_index as i64],
        );
    }
    fn note_uploaded(&self, doc: &mv_telegram::UploadedDocument) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        // U17: preserve the upload file_id and mark state='posted' until
        // verify_replica confirms the remote bytes and promotes it to 'verified'.
        let doc_json = serde_json::to_string(doc).ok();
        let _ = conn.execute(
            "UPDATE upload_job SET state='posted', uploaded_doc=?1, updated_at=?2 WHERE object_id=?3 AND replica_index=?4",
            rusqlite::params![
                doc_json,
                mv_store::now_rfc3339(),
                self.object_id,
                self.replica_index as i64
            ],
        );
    }
    fn reset_session(&self) {
        *self.file_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "UPDATE upload_job SET file_id=NULL, next_part=0, part_acks=NULL, state='pending', updated_at=?1
             WHERE object_id=?2 AND replica_index=?3",
            rusqlite::params![mv_store::now_rfc3339(), self.object_id, self.replica_index as i64],
        );
        let _ = conn.execute(
            "DELETE FROM setting WHERE key=?1",
            [SqliteJournal::random_id_key(&self.object_id, self.replica_index)],
        );
    }
    fn note_random_id(&self, random_id: i64) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = mv_store::set_setting(
            &conn,
            &SqliteJournal::random_id_key(&self.object_id, self.replica_index),
            &random_id.to_string(),
        );
    }
    fn resume_random_id(&self) -> Option<i64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        mv_store::get_setting(
            &conn,
            &SqliteJournal::random_id_key(&self.object_id, self.replica_index),
        )
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok())
    }
    fn resume_file_id(&self) -> Option<i64> {
        if let Some(fid) = *self.file_id.lock().unwrap_or_else(|e| e.into_inner()) {
            return Some(fid);
        }
        // v3.6: crash resume is CROSS-PROCESS — the persisted file_id is the
        // authoritative session handle (the in-memory field is just a cache
        // for repeated calls within one process).
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT file_id FROM upload_job WHERE object_id=?1 AND replica_index=?2",
            rusqlite::params![self.object_id, self.replica_index as i64],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
    }
    fn resume_next_part(&self) -> u32 {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        self.read_acks_locked(&conn).1
    }
    fn resume_missing_parts(&self, total_parts: u32) -> Vec<u32> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let (bitmap, _) = self.read_acks_locked(&conn);
        (0..total_parts)
            .filter(|p| {
                let b = *p as usize / 8;
                bitmap.get(b).map(|v| v & (1 << (p % 8)) == 0).unwrap_or(true)
            })
            .collect()
    }
    fn resume_uploaded(&self) -> Option<mv_telegram::UploadedDocument> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row = conn
            .query_row(
                "SELECT state, uploaded_doc FROM upload_job WHERE object_id=?1 AND replica_index=?2",
                rusqlite::params![self.object_id, self.replica_index as i64],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .ok()?;
        let (state, doc_json) = row;
        if state != "verified" && state != "posted" {
            return None;
        }
        doc_json.and_then(|j| serde_json::from_str(&j).ok())
    }
}

impl ObjectJournal {
    /// Read the ack bitmap + contiguous prefix. `conn` must already be locked.
    fn read_acks_locked(&self, conn: &Connection) -> (Vec<u8>, u32) {
        let row: Option<(Option<Vec<u8>>, i64)> = conn
            .query_row(
                "SELECT part_acks, next_part FROM upload_job WHERE object_id=?1 AND replica_index=?2",
                rusqlite::params![self.object_id, self.replica_index as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        match row {
            Some((Some(b), next)) => (b, next as u32),
            _ => (Vec::new(), 0),
        }
    }

    /// v3.6 (MV-102): clear a stale finalized-document marker (e.g. the stored
    /// replica no longer verifies) so the next publish re-uploads.
    pub fn reset_uploaded(&self) {
        *self.file_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "UPDATE upload_job SET file_id=NULL, uploaded_doc=NULL, state='pending', next_part=0, part_acks=NULL, updated_at=?1
             WHERE object_id=?2 AND replica_index=?3",
            rusqlite::params![mv_store::now_rfc3339(), self.object_id, self.replica_index as i64],
        );
        let _ = conn.execute(
            "DELETE FROM setting WHERE key=?1",
            [SqliteJournal::random_id_key(&self.object_id, self.replica_index)],
        );
    }
}

/// CLI-facing AI extraction with cache (`mediavault ai extract`).
pub fn ai_extract_cached_pub(
    cfg: &Config,
    data_dir: &Path,
    name: &str,
    folder: &str,
    hints: &str,
) -> Result<Option<mv_meta::ai::AiMeta>> {
    ai_extract_cached(cfg, data_dir, name, folder, hints)
}

#[cfg(test)]
mod staging_tests {
    use super::*;

    #[test]
    fn v36_staging_clean_reclaims_expired_and_orphaned() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let conn = mv_store::open_in_memory().unwrap();
        mv_store::migrate(&conn, "mediavault").unwrap();
        // two staged dirs: one expired (days=0 cutoff), one orphaned (no job.json)
        let a = data_dir.join("staging").join("rl_aaaa");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("job.json"), "{}").unwrap();
        std::fs::write(a.join("ob_0000.mvo"), vec![0u8; 1024]).unwrap();
        let b = data_dir.join("staging").join("rl_bbbb");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("ob_0000.mvo"), vec![0u8; 512]).unwrap();
        // dry run: nothing removed, both listed
        let total = dir_size(data_dir.join("staging").as_path());
        let (listed, reclaimable) = staging_clean(&data_dir, &conn, 0, true).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(reclaimable, total, "dry run accounts every byte");
        assert!(a.exists() && b.exists(), "dry run must not delete");
        // real run: both gone, space accounted
        let (removed, freed) = staging_clean(&data_dir, &conn, 0, false).unwrap();
        assert_eq!(removed.len(), 2);
        assert_eq!(freed, total);
        assert!(!a.exists() && !b.exists());
    }

    #[test]
    fn v36_staging_clean_keeps_fresh_unpublished() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let conn = mv_store::open_in_memory().unwrap();
        mv_store::migrate(&conn, "mediavault").unwrap();
        let a = data_dir.join("staging").join("rl_fresh");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("job.json"), "{}").unwrap();
        // default 7-day window: fresh job.json is NOT reclaimable
        let (removed, _) = staging_clean(&data_dir, &conn, 7, false).unwrap();
        assert_eq!(removed.len(), 0, "fresh unpublished staging must be kept");
        assert!(a.exists());
    }

    #[test]
    fn v36_dir_size_recursive() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(tmp.path().join("f1"), vec![0u8; 100]).unwrap();
        std::fs::write(sub.join("f2"), vec![0u8; 30]).unwrap();
        assert_eq!(dir_size(tmp.path()), 130);
        assert_eq!(dir_size(&tmp.path().join("missing")), 0);
    }

    #[test]
    fn u5_streaming_merkle_root_matches_reference() {
        let tmp = tempfile::tempdir().unwrap();
        let rec_size = 1024u64;
        let file_size = 1024u64 * 2 + 123;
        let w0 = mv_engine::layout::record_wire_size(0, file_size, rec_size) as usize;
        let w1 = mv_engine::layout::record_wire_size(1, file_size, rec_size) as usize;
        let w2 = mv_engine::layout::record_wire_size(2, file_size, rec_size) as usize;
        let b0 = vec![0x11u8; w0];
        let b1 = vec![0x22u8; w1];
        let b2 = vec![0x33u8; w2];
        let p0 = tmp.path().join("ob_0000.mvo");
        let p1 = tmp.path().join("ob_0001.mvo");
        let mut obj0_bytes = b0.clone();
        obj0_bytes.extend_from_slice(&b1);
        std::fs::write(&p0, &obj0_bytes).unwrap();
        std::fs::write(&p1, &b2).unwrap();
        let objs = vec![
            mv_engine::ObjectInfo {
                object_index: 0,
                staging_path: p0,
                object_sha256: [0u8; 32],
                encrypted_size: obj0_bytes.len() as u64,
                record_first: 0,
                record_count: 2,
                sealed_stat: None,
            },
            mv_engine::ObjectInfo {
                object_index: 1,
                staging_path: p1,
                object_sha256: [0u8; 32],
                encrypted_size: b2.len() as u64,
                record_first: 2,
                record_count: 1,
                sealed_stat: None,
            },
        ];
        let expected = mv_protocol::merkle::root(&[
            mv_protocol::sha256_bytes(&b0),
            mv_protocol::sha256_bytes(&b1),
            mv_protocol::sha256_bytes(&b2),
        ]);
        let got = compute_record_merkle_root(&objs, file_size, rec_size).unwrap();
        assert_eq!(got, expected);
    }
}
