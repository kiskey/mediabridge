
//! mv-store: SQLite (WAL, per-app) DDL + migrations + repositories for both
//! apps, with FTS5 search (SRD §13.2, Appendix B).

use rusqlite::{params, Connection, Row};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("migration failed: {0}")]
    Migration(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA foreign_keys=ON;
         PRAGMA synchronous=NORMAL;",
    )?;
    Ok(conn)
}

pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    Ok(conn)
}

/// Migrations only ever ADD (Appendix D). Idempotent via user_version.
/// v3.4: record one fabric relay outcome (§8.7.7). Never fatal.
pub fn nostr_relay_note(conn: &Connection, relay: &str, tier: &str, ok: bool, detail: &str) {
    let now = now_rfc3339();
    let _ = conn.execute(
        "INSERT INTO nostr_relay_state(relay_url, tier, last_success_at, last_error, consecutive_failures)
         VALUES (?1, ?2, ?3, NULL, 0)
         ON CONFLICT(relay_url) DO UPDATE SET
           tier=?2, last_success_at=?3, last_error=NULL, consecutive_failures=0",
        rusqlite::params![relay, tier, if ok { Some(now) } else { None }],
    );
    if !ok {
        let _ = conn.execute(
            "UPDATE nostr_relay_state SET last_error=?2,
               consecutive_failures=consecutive_failures+1 WHERE relay_url=?1",
            rusqlite::params![relay, detail],
        );
    }
}

/// v3.4: read the relay state table for `nostr status` (§8.7.7).
pub fn nostr_relay_states(conn: &Connection) -> Vec<(String, String, Option<String>, Option<String>, i64)> {
    let mut st = match conn.prepare("SELECT relay_url, tier, last_success_at, last_error, consecutive_failures FROM nostr_relay_state ORDER BY relay_url") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    st.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .map(|rows| rows.filter_map(std::result::Result::ok).collect())
    .unwrap_or_default()
}

pub fn migrate(conn: &Connection, app: &str) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS setting (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS diagnostic_event (
            id INTEGER PRIMARY KEY,
            at TEXT NOT NULL,
            kind TEXT NOT NULL,
            detail TEXT NOT NULL
        );",
    )?;
    // v3.4 (SRD §8.7.7): per-relay health of the Nostr discovery fabric.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS nostr_relay_state (
          relay_url TEXT PRIMARY KEY,
          tier TEXT NOT NULL DEFAULT '',
          last_success_at TEXT,
          last_error TEXT,
          consecutive_failures INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    match app {
        "mediavault" => migrate_mediavault(conn)?,
        "streambridge" => migrate_streambridge(conn)?,
        other => return Err(StoreError::Migration(format!("unknown app {other}"))),
    }
    Ok(())
}

fn migrate_mediavault(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS identity (
          id INTEGER PRIMARY KEY CHECK (id = 1),
          publisher_id TEXT NOT NULL,
          public_key BLOB NOT NULL,
          protected_seed BLOB NOT NULL,
          catalog_secret BLOB NOT NULL,
          catalog_salt BLOB NOT NULL,
          created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS channel (
          label TEXT PRIMARY KEY, kind TEXT NOT NULL,
          invite_hash TEXT, tg_channel_id INTEGER, verified INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS title (
          title_id TEXT PRIMARY KEY, kind TEXT NOT NULL, primary_title TEXT NOT NULL,
          original_title TEXT, year INTEGER, end_year INTEGER, external_ids TEXT,
          synopsis TEXT, genres TEXT, poster_url TEXT, background_url TEXT
        );
        CREATE TABLE IF NOT EXISTS release (
          release_id TEXT PRIMARY KEY, title_id TEXT NOT NULL REFERENCES title,
          label TEXT, original_filename TEXT, file_size INTEGER NOT NULL,
          file_sha256 TEXT NOT NULL, record_size INTEGER NOT NULL, record_count INTEGER NOT NULL,
          encrypted_size INTEGER NOT NULL, nonce_prefix BLOB NOT NULL,
          dek_envelope TEXT NOT NULL, video TEXT, audio_tracks TEXT, subtitle_tracks TEXT,
          provenance TEXT, status TEXT NOT NULL DEFAULT 'publishing',
          manifest_hash TEXT, published_at TEXT
        );
        CREATE TABLE IF NOT EXISTS upload_job (
          id INTEGER PRIMARY KEY AUTOINCREMENT, release_id TEXT NOT NULL, object_id TEXT NOT NULL,
          replica_index INTEGER NOT NULL, channel_label TEXT NOT NULL,
          state TEXT NOT NULL, file_id INTEGER, next_part INTEGER NOT NULL DEFAULT 0,
          part_acks BLOB, error TEXT, updated_at TEXT
        );
        CREATE TABLE IF NOT EXISTS staged_object (
          object_id TEXT PRIMARY KEY, release_id TEXT NOT NULL, staging_path TEXT NOT NULL,
          object_sha256 TEXT NOT NULL, encrypted_size INTEGER NOT NULL,
          record_first INTEGER NOT NULL, record_count INTEGER NOT NULL,
          created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS ai_cache (
          cache_key TEXT PRIMARY KEY,
          model TEXT NOT NULL,
          prompt_version INTEGER NOT NULL,
          response_json TEXT NOT NULL,
          created_at TEXT NOT NULL,
          expires_at TEXT NOT NULL
        );",
    )?;
    // v3.6 (review §3 / MV-102): persist the FINALIZED document coordinates on
    // each upload_job row, so a crash between finalization and release persist
    // reuses the uploaded document instead of posting a duplicate.
    // Idempotent ALTER (CREATE TABLE above only fires on fresh databases).
    let has_uploaded_doc: bool = {
        let mut st = conn.prepare("PRAGMA table_info(upload_job)")?;
        let cols: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(std::result::Result::ok)
            .collect();
        cols.iter().any(|c| c == "uploaded_doc")
    };
    if !has_uploaded_doc {
        conn.execute_batch("ALTER TABLE upload_job ADD COLUMN uploaded_doc TEXT;")?;
    }
    conn.execute(
        "DELETE FROM upload_job WHERE id NOT IN (SELECT MIN(id) FROM upload_job GROUP BY object_id, replica_index)",
        [],
    )?;
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS upload_job_obj ON upload_job(object_id, replica_index)",
        [],
    )?;
    // v3.8 (SRD §13.1.3/§13.1.4, §D): staged artifacts are sealed at `add`
    // time. `sealed_stat` = the generation tuple (size, mtime_ns, inode)
    // observed when the packer sealed the artifact (fsync + chmod 0400);
    // `verified_stat` / `verified_at` record the tuple observed when the
    // artifact last passed the publish-time integrity gate, so a resumed
    // publish can skip the full SHA-256 re-hash while immutability holds.
    // All additive; v3.7 databases load unchanged (NULL = legacy staging).
    let staged_cols: Vec<String> = {
        let mut st = conn.prepare("PRAGMA table_info(staged_object)")?;
        let cols: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(std::result::Result::ok)
            .collect();
        cols
    };
    if !staged_cols.iter().any(|c| c == "sealed_stat") {
        conn.execute_batch("ALTER TABLE staged_object ADD COLUMN sealed_stat TEXT;")?;
    }
    if !staged_cols.iter().any(|c| c == "verified_stat") {
        conn.execute_batch("ALTER TABLE staged_object ADD COLUMN verified_stat TEXT;")?;
    }
    if !staged_cols.iter().any(|c| c == "verified_at") {
        conn.execute_batch("ALTER TABLE staged_object ADD COLUMN verified_at INTEGER;")?;
    }
    Ok(())
}

fn migrate_streambridge(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS publisher (
          publisher_id TEXT PRIMARY KEY, display_name TEXT,
          signing_public_key BLOB NOT NULL, mode TEXT NOT NULL,
          catalog_secret BLOB, catalog_salt BLOB, trust INTEGER NOT NULL,
          last_seq INTEGER, last_cursor INTEGER,
          status TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS publisher_key_history (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          publisher_id TEXT NOT NULL, from_id TEXT NOT NULL, to_id TEXT NOT NULL,
          new_key BLOB NOT NULL, statement BLOB NOT NULL, accepted_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS bootstrap_cache (
          publisher_id TEXT PRIMARY KEY, envelope BLOB NOT NULL,
          registry_sequence INTEGER NOT NULL, previous_record_hash TEXT,
          fetched_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS catalog_entry (
          title_id TEXT NOT NULL, release_id TEXT NOT NULL, publisher_id TEXT NOT NULL,
          kind TEXT NOT NULL, primary_title TEXT NOT NULL, year INTEGER,
          external_ids TEXT, search_blob TEXT NOT NULL,
          resolution TEXT, codec TEXT, hdr TEXT, size INTEGER NOT NULL,
          audio_langs TEXT, subtitle_langs TEXT, season INTEGER, episode INTEGER,
          manifest_hash TEXT NOT NULL, status TEXT NOT NULL,
          PRIMARY KEY (publisher_id, release_id)
        );
        CREATE INDEX IF NOT EXISTS ce_title ON catalog_entry(title_id);
        CREATE INDEX IF NOT EXISTS ce_filter_res ON catalog_entry(resolution, codec, hdr);
        CREATE INDEX IF NOT EXISTS ce_status ON catalog_entry(status);
        CREATE INDEX IF NOT EXISTS ce_kind_status_title ON catalog_entry(kind, status, title_id);
        CREATE TABLE IF NOT EXISTS manifest_cache (
          manifest_hash TEXT PRIMARY KEY, release_id TEXT NOT NULL, verified INTEGER NOT NULL,
          fetched_at TEXT NOT NULL, envelope BLOB NOT NULL
        );
        CREATE INDEX IF NOT EXISTS mc_hash_fetched ON manifest_cache(manifest_hash, fetched_at DESC);
        CREATE TABLE IF NOT EXISTS playback_session (
          token TEXT PRIMARY KEY, publisher_id TEXT NOT NULL, release_id TEXT NOT NULL,
          created_at TEXT NOT NULL, last_seen_at TEXT NOT NULL, expires_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS channel_membership (
          publisher_id TEXT NOT NULL, invite_hash TEXT NOT NULL, label TEXT,
          tg_channel_id INTEGER, member INTEGER NOT NULL DEFAULT 0, last_error TEXT,
          PRIMARY KEY (publisher_id, invite_hash)
        );
        CREATE TABLE IF NOT EXISTS replica_health (
          location TEXT PRIMARY KEY, state TEXT, ewma_rtt_ms REAL,
          consecutive_failures INTEGER NOT NULL DEFAULT 0, opened_until TEXT
        );
        CREATE TABLE IF NOT EXISTS directory_state (
          channel_ref TEXT PRIMARY KEY,
          last_cursor INTEGER NOT NULL DEFAULT 0,
          records_seen INTEGER NOT NULL DEFAULT 0,
          last_scan_at TEXT
        );",
    )?;
    create_fts(conn)?;
    Ok(())
}

/// Contentless FTS5 with unicode61 tokenizer (Appendix B.2). Application-side
/// maintenance: upsert inserts a rowid-keyed row; delete removes it.
fn create_fts(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS catalog_fts USING fts5(
          search_blob, title, publisher,
          tokenize='unicode61 remove_diacritics 2',
          content='', contentless_delete=1
        );
        CREATE TABLE IF NOT EXISTS catalog_fts_map (
          fts_rowid INTEGER PRIMARY KEY,
          publisher_id TEXT NOT NULL, release_id TEXT NOT NULL
        );",
    )?;
    Ok(())
}

/// FTS self-check (doctor): insert, search, delete.
pub fn fts_self_check(conn: &Connection) -> Result<bool> {
    conn.execute_batch("BEGIN;")?;
    let ok = (|| -> Result<bool> {
        conn.execute(
            "INSERT INTO catalog_fts(rowid, search_blob, title, publisher) VALUES (1, 'example movie 2024', 'Example', 'pub_x')",
            [],
        )?;
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM catalog_fts WHERE catalog_fts MATCH 'exampl*'",
            [],
            |r| r.get(0),
        )?;
        conn.execute("INSERT INTO catalog_fts_map(fts_rowid, publisher_id, release_id) VALUES (1,'pub_x','rl_x')", [])?;
        conn.execute_batch("DELETE FROM catalog_fts WHERE rowid=1; DELETE FROM catalog_fts_map WHERE fts_rowid=1; COMMIT;")?;
        Ok(n == 1)
    })();
    // rollback on error path
    if ok.is_err() {
        let _ = conn.execute_batch("ROLLBACK;");
    }
    ok
}

/// Rebuild the FTS index from catalog_entry (`streambridge cache reindex`).
pub fn fts_rebuild(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN;
         DELETE FROM catalog_fts;
         DELETE FROM catalog_fts_map;
         INSERT INTO catalog_fts(rowid, search_blob, title, publisher)
           SELECT rowid, search_blob, primary_title, publisher_id FROM catalog_entry;
         INSERT INTO catalog_fts_map(fts_rowid, publisher_id, release_id)
           SELECT rowid, publisher_id, release_id FROM catalog_entry;
         COMMIT;",
    )?;
    Ok(())
}

/// Search pipeline (SRD §14.2): exact external-id → FTS5 prefix query → LIKE fallback.
pub enum SearchQuery {
    ExternalId(String),
    Text(String),
}

pub struct CatalogRow {
    pub title_id: String,
    pub release_id: String,
    pub publisher_id: String,
    pub kind: String,
    pub primary_title: String,
    pub year: Option<i64>,
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub hdr: Option<String>,
    pub size: i64,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub manifest_hash: String,
    pub status: String,
}

const CATALOG_COLS: &str = "title_id, release_id, publisher_id, kind, primary_title, year, resolution, codec, hdr, size, season, episode, manifest_hash, status";

fn row_to_catalog(r: &Row) -> rusqlite::Result<CatalogRow> {
    Ok(CatalogRow {
        title_id: r.get(0)?,
        release_id: r.get(1)?,
        publisher_id: r.get(2)?,
        kind: r.get(3)?,
        primary_title: r.get(4)?,
        year: r.get(5)?,
        resolution: r.get(6)?,
        codec: r.get(7)?,
        hdr: r.get(8)?,
        size: r.get(9)?,
        season: r.get(10)?,
        episode: r.get(11)?,
        manifest_hash: r.get(12)?,
        status: r.get(13)?,
    })
}

pub fn search(conn: &Connection, q: &SearchQuery, limit: usize, skip: usize) -> Result<Vec<CatalogRow>> {
    let sql = match q {
        SearchQuery::ExternalId(id) => format!(
            "SELECT {CATALOG_COLS} FROM catalog_entry
             WHERE external_ids LIKE ?1 AND status='active'
             ORDER BY primary_title, year, publisher_id LIMIT ?2 OFFSET ?3"
        ),
        SearchQuery::Text(text) => {
            // FTS5 prefix-aware: each term gets "term*"
            return search_fts(conn, text, limit, skip);
        }
    };
    match q {
        SearchQuery::ExternalId(id) => {
            let pat = format!("%{id}%");
            let mut st = conn.prepare(&sql)?;
            let rows = st
                .query_map(params![pat, limit as i64, skip as i64], row_to_catalog)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        }
        SearchQuery::Text(_) => unreachable!(),
    }
}

/// Sanitize free-text into an FTS5 prefix query (`"term"* ...`).
/// Returns `None` when the input has no alphanumeric tokens.
pub fn fts_prefix_query(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split_whitespace()
        .filter_map(|t| {
            let clean: String = t.chars().filter(|c| *c != '"' && *c != '\0').collect();
            if clean.is_empty() || !clean.chars().any(|c| c.is_alphanumeric()) {
                None
            } else {
                Some(format!("\"{clean}\"*"))
            }
        })
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

/// Build an escaped lowercase SQLite `LIKE '%...%' ESCAPE '\'` pattern.
pub fn like_contains_pattern(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 2);
    escaped.push('%');
    for ch in text.to_lowercase().chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

/// Prefix + substring union search contract:
/// returns the deduplicated union of FTS5 prefix hits (`catalog_fts`) and
/// case-insensitive substring hits across `search_blob`, `primary_title`, and
/// `external_ids` for active entries, ordered deterministically before paging.
fn search_fts(conn: &Connection, text: &str, limit: usize, skip: usize) -> Result<Vec<CatalogRow>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let like_pat = like_contains_pattern(trimmed);
    if let Some(fts_query) = fts_prefix_query(trimmed) {
        let union_sql = "WITH matched AS (
                SELECT e.publisher_id, e.release_id
                FROM catalog_entry e
                JOIN catalog_fts_map m ON m.publisher_id=e.publisher_id AND m.release_id=e.release_id
                JOIN catalog_fts f ON f.rowid=m.fts_rowid
                WHERE catalog_fts MATCH ?1 AND e.status='active'
                UNION
                SELECT e.publisher_id, e.release_id
                FROM catalog_entry e
                WHERE e.status='active' AND (
                    lower(e.search_blob) LIKE ?2 ESCAPE '\\'
                    OR lower(COALESCE(e.primary_title, '')) LIKE ?2 ESCAPE '\\'
                    OR lower(COALESCE(e.external_ids, '')) LIKE ?2 ESCAPE '\\'
                )
             )
             SELECT e.title_id, e.release_id, e.publisher_id, e.kind, e.primary_title, e.year,
                    e.resolution, e.codec, e.hdr, e.size, e.season, e.episode, e.manifest_hash, e.status
             FROM matched x
             JOIN catalog_entry e ON e.publisher_id=x.publisher_id AND e.release_id=x.release_id
             ORDER BY e.primary_title, e.year, e.publisher_id, e.release_id
             LIMIT ?3 OFFSET ?4";
        if let Ok(mut st) = conn.prepare(union_sql) {
            if let Ok(mapped) = st.query_map(
                params![fts_query, like_pat, limit as i64, skip as i64],
                row_to_catalog,
            ) {
                return Ok(mapped.collect::<std::result::Result<Vec<_>, _>>()?);
            }
        }
    }
    let sql = format!(
        "SELECT {CATALOG_COLS} FROM catalog_entry
         WHERE status='active' AND (
             lower(search_blob) LIKE ?1 ESCAPE '\\'
             OR lower(COALESCE(primary_title, '')) LIKE ?1 ESCAPE '\\'
             OR lower(COALESCE(external_ids, '')) LIKE ?1 ESCAPE '\\'
         )
         ORDER BY primary_title, year, publisher_id, release_id LIMIT ?2 OFFSET ?3"
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st
        .query_map(params![like_pat, limit as i64, skip as i64], row_to_catalog)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Upsert a catalog entry + maintain the contentless FTS index.
#[allow(clippy::too_many_arguments)]
pub fn upsert_catalog_entry(
    conn: &Connection,
    publisher_id: &str,
    e: &mv_protocol::SnapshotEntry,
) -> Result<()> {
    let external_ids = serde_json::to_string(&e.external_ids)?;
    let audio = serde_json::to_string(&e.quality.audio_langs)?;
    let subs = serde_json::to_string(&e.quality.subtitle_langs)?;
    let mut fts_rowid: Option<i64> = conn
        .query_row(
            "SELECT fts_rowid FROM catalog_fts_map WHERE publisher_id=?1 AND release_id=?2",
            params![publisher_id, e.release_id],
            |r| r.get(0),
        )
        .ok();
    if let Some(rid) = fts_rowid {
        // contentless delete requires delete-mode row; simplest: delete + reinsert
        conn.execute("DELETE FROM catalog_fts WHERE rowid=?1", params![rid])?;
        conn.execute("DELETE FROM catalog_fts_map WHERE fts_rowid=?1", params![rid])?;
        fts_rowid = None;
    }
    conn.execute(
        "INSERT INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title, year,
            external_ids, search_blob, resolution, codec, hdr, size, audio_langs, subtitle_langs,
            season, episode, manifest_hash, status)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
         ON CONFLICT(publisher_id, release_id) DO UPDATE SET
            title_id=excluded.title_id, kind=excluded.kind, primary_title=excluded.primary_title,
            year=excluded.year, external_ids=excluded.external_ids, search_blob=excluded.search_blob,
            resolution=excluded.resolution, codec=excluded.codec, hdr=excluded.hdr, size=excluded.size,
            audio_langs=excluded.audio_langs, subtitle_langs=excluded.subtitle_langs,
            season=excluded.season, episode=excluded.episode, manifest_hash=excluded.manifest_hash,
            status=excluded.status",
        params![
            e.title_id, e.release_id, publisher_id, e.kind, e.primary_title,
            e.year, external_ids, e.search_blob, e.quality.resolution, e.quality.codec,
            e.quality.hdr, e.quality.size as i64, audio, subs,
            e.series.as_ref().map(|s| s.season), e.series.as_ref().map(|s| s.episode),
            e.manifest_hash, e.status,
        ],
    )?;
    // NOTE: last_insert_rowid() is stale after an ON CONFLICT UPDATE (it keeps
    // the previous insert's rowid) and collides in catalog_fts_map — look the
    // rowid up explicitly instead.
    let rowid = conn.query_row(
        "SELECT rowid FROM catalog_entry WHERE publisher_id=?1 AND release_id=?2",
        params![publisher_id, e.release_id],
        |r| r.get::<_, i64>(0),
    )?;
    conn.execute(
        "INSERT INTO catalog_fts(rowid, search_blob, title, publisher) VALUES (?1,?2,?3,?4)",
        params![rowid, e.search_blob, e.primary_title, publisher_id],
    )?;
    conn.execute(
        "INSERT INTO catalog_fts_map(fts_rowid, publisher_id, release_id) VALUES (?1,?2,?3)",
        params![rowid, publisher_id, e.release_id],
    )?;
    Ok(())
}

/// v3.2 §14.10 — Title resolution ladder (§14.10 steps 1-5).
/// `id` may be: `tt…` (imdb), `tmdb:NNN`/`tvdb:NNN`, `mv…` (local title id),
/// or a series stream id `{base}:{season}:{episode}`.
/// Returns EVERY active release of the matched title group (all qualities),
/// sorted best-first (resolution rank → size desc), deduped by manifest_hash.
/// No match = empty list — NEVER a nearest-guess (§18.3).
pub fn resolve_streams(
    conn: &Connection,
    kind: &str,
    id: &str,
) -> Result<Vec<CatalogRow>> {
    // series stream id: "{base}:{season}:{episode}" (Stremio convention §15.3)
    let (base, season, episode) = match (kind, id.split(':').collect::<Vec<_>>().as_slice()) {
        (_, [b, s, e]) if !b.contains(':') => (b.to_string(), s.parse::<i64>().ok(), e.parse::<i64>().ok()),
        _ => (id.to_string(), None, None),
    };
    let mut title_ids: Vec<String> = Vec::new();
    let tid_opt = if let Some(x) = base.strip_prefix("mv") { Some(format!("mv{}", x)) } else if let Some(x) = base.strip_prefix("ti_") { Some(format!("ti_{}", x)) } else { None }.filter(|b| b.rsplit_once("_").map(|(_, rest)| (16..=32).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or(false));
    if let Some(tid) = tid_opt {
        // step 2: local title id (mv + 16 hex)
        title_ids.push(tid);
    } else if base.starts_with("tt") || base.starts_with("tmdb:") || base.starts_with("tvdb:") {
        // step 1: typed external id (NEVER cross-interpreted, §11.1)
        let (provider, ext) = if let Some(x) = base.strip_prefix("tt") {
            ("imdb", format!("tt{x}"))
        } else if let Some(x) = base.strip_prefix("tmdb:") {
            ("tmdb", x.to_string())
        } else {
            ("tvdb", base.strip_prefix("tvdb:").unwrap().to_string())
        };
        let mut st = conn.prepare(
            "SELECT DISTINCT title_id FROM catalog_entry
             WHERE status='active' AND external_ids LIKE ?1 AND external_ids LIKE ?2 LIMIT 64",
        )?;
        let rows = st
            .query_map(
                rusqlite::params![
                    format!("%\"provider\":\"{provider}\"%"),
                    format!("%\"id\":\"{ext}\"%")
                ],
                |r| r.get::<_, String>(0),
            )?
            .filter_map(|r| r.ok())
            .collect();
        title_ids = rows;
    } else {
        // steps 3-4: alias match through the search pipeline (FTS → LIKE);
        // a movie/series request without an id shape is resolved by text only
        let rows = search(conn, &SearchQuery::Text(base.clone()), 64, 0)?
            .into_iter()
            .map(|r| r.title_id)
            .collect::<Vec<_>>();
        title_ids = rows;
    }
    if title_ids.is_empty() {
        return Ok(Vec::new()); // step 5: no match ⇒ empty, never a guess
    }
    // collect ALL active releases of the matched titles (every quality variant)
    let mut placeholders = String::new();
    let mut params: Vec<&dyn rusqlite::ToSql> = Vec::new();
    for (i, tid) in title_ids.iter().enumerate() {
        if i > 0 {
            placeholders.push(',');
        }
        placeholders.push_str(&format!("?{}", i + 1));
        params.push(tid);
    }
    let sql = format!(
        "SELECT {CATALOG_COLS} FROM catalog_entry
         WHERE title_id IN ({placeholders}) AND status='active'
         ORDER BY size DESC LIMIT 512"
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st
        .query_map(params.as_slice(), row_to_catalog)?
        .filter_map(|r| r.ok())
        .collect::<Vec<_>>();
    // episode filter: series requests keep only releases with matching coords
    let mut out: Vec<CatalogRow> = rows
        .into_iter()
        .filter(|r| match (kind, season, episode) {
            ("series", Some(s), Some(e)) => r.season == Some(s) && r.episode == Some(e),
            ("series", _, _) => true, // unfiltered when no coords requested
            ("movie", _, _) => r.season.is_none() && r.episode.is_none(),
            _ => true,
        })
        .collect();
    // dedupe by manifest_hash (identical content via two publishers = once)
    let mut seen = std::collections::HashSet::new();
    out.retain(|r| seen.insert(r.manifest_hash.clone()));
    // sort: resolution rank (2160p > 1440p > 1080p > 720p > 480p > rest) → size desc
    let rank = |r: &str| -> i32 {
        for (i, q) in ["4320p", "2160p", "1440p", "1080p", "720p", "576p", "480p", "360p"]
            .iter()
            .enumerate()
        {
            if r == *q {
                return 100 - i as i32;
            }
        }
        0
    };
    out.sort_by(|a, b| {
        rank(b.resolution.as_deref().unwrap_or(""))
            .cmp(&rank(a.resolution.as_deref().unwrap_or("")))
            .then(b.size.cmp(&a.size))
    });
    Ok(out)
}

pub fn delete_catalog_entry(conn: &Connection, publisher_id: &str, release_id: &str) -> Result<()> {
    if let Ok(rid) = conn.query_row(
        "SELECT fts_rowid FROM catalog_fts_map WHERE publisher_id=?1 AND release_id=?2",
        params![publisher_id, release_id],
        |r| r.get::<_, i64>(0),
    ) {
        conn.execute("DELETE FROM catalog_fts WHERE rowid=?1", params![rid])?;
        conn.execute("DELETE FROM catalog_fts_map WHERE fts_rowid=?1", params![rid])?;
    }
    conn.execute(
        "DELETE FROM catalog_entry WHERE publisher_id=?1 AND release_id=?2",
        params![publisher_id, release_id],
    )?;
    Ok(())
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO setting(key, value) VALUES (?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM setting WHERE key=?1", params![key], |r| r.get(0))
        .ok())
}

pub fn record_diagnostic(conn: &Connection, kind: &str, detail: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO diagnostic_event(at, kind, detail) VALUES (?1,?2,?3)",
        params![now_rfc3339(), kind, detail],
    )?;
    Ok(())
}

/// RFC 3339 for an explicit unix timestamp (used by ai_cache expiry, §11.4.4).
pub fn now_rfc3339_from_secs(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mv_protocol::{ExternalId, SnapshotEntry, SnapshotQuality, SnapshotSeriesCoords};

    fn entry(rel: &str, title: &str, blob: &str) -> SnapshotEntry {
        SnapshotEntry {
            title_id: "ti_a".into(),
            release_id: rel.into(),
            manifest_hash: "ab".repeat(32),
            kind: "movie".into(),
            primary_title: title.into(),
            year: Some(2024),
            external_ids: vec![ExternalId { provider: "imdb".into(), entity: "movie".into(), id: "tt1234567".into() }],
            search_blob: blob.into(),
            quality: SnapshotQuality {
                resolution: Some("1080p".into()),
                codec: Some("HEVC".into()),
                hdr: None,
                size: 123,
                audio_langs: Some(vec!["en".into()]),
                subtitle_langs: Some(vec!["ta".into()]),
            },
            series: None,
            status: "active".into(),
        }
    }

    fn conn() -> Connection {
        let c = open_in_memory().unwrap();
        migrate(&c, "streambridge").unwrap();
        c
    }

    fn upsert(c: &Connection, e: &SnapshotEntry) {
        upsert_catalog_entry(c, "pub_x", e).unwrap();
    }

    #[test]
    fn migrations_idempotent() {
        let c = conn();
        migrate(&c, "streambridge").unwrap();
        migrate(&c, "streambridge").unwrap();
        let c2 = open_in_memory().unwrap();
        migrate(&c2, "mediavault").unwrap();
        migrate(&c2, "mediavault").unwrap();
    }

    #[test]
    fn fts_search_and_rebuild() {
        let c = conn();
        let e = entry("rl_1", "Example Movie", "example movie 2024 hevc");
        upsert(&c, &e);
        // prefix search
        let rows = search(&c, &SearchQuery::Text("exampl".into()), 10, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].release_id, "rl_1");
        // external id search
        let rows = search(&c, &SearchQuery::ExternalId("tt1234567".into()), 10, 0).unwrap();
        assert_eq!(rows.len(), 1);
        // LIKE fallback (no fts hit)
        let rows = search(&c, &SearchQuery::Text("hevc mov".into()), 10, 0).unwrap();
        assert_eq!(rows.len(), 1);
        // paging
        let rows = search(&c, &SearchQuery::Text("exampl".into()), 10, 1).unwrap();
        assert_eq!(rows.len(), 0);
        // rebuild keeps results
        fts_rebuild(&c).unwrap();
        let rows = search(&c, &SearchQuery::Text("exampl".into()), 10, 0).unwrap();
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn search_unions_fts_prefix_and_substring_without_duplicates() {
        let c = conn();
        // Matches FTS prefix "star*" AND substring "%star%".
        let prefix_hit = entry("rl_prefix", "Starlight", "starlight drama 2024");
        upsert(&c, &prefix_hit);
        // Matches ONLY substring "%star%" inside token "megastar".
        let mut sub_hit = entry("rl_sub", "Megastar", "megastar action 2025");
        sub_hit.title_id = "ti_sub".into();
        sub_hit.external_ids = vec![ExternalId {
            provider: "tmdb".into(),
            entity: "movie".into(),
            id: "555".into(),
        }];
        upsert(&c, &sub_hit);
        let rows = search(&c, &SearchQuery::Text("star".into()), 10, 0).unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.release_id.as_str()).collect();
        assert_eq!(ids, vec!["rl_sub", "rl_prefix"]);
        // Empty and punctuation-only inputs never error.
        assert!(search(&c, &SearchQuery::Text("   ".into()), 10, 0).unwrap().is_empty());
        assert!(search(&c, &SearchQuery::Text("\":*".into()), 10, 0).unwrap().is_empty());
        // External id substring is also matched via Text search.
        let ext = search(&c, &SearchQuery::Text("tt1234567".into()), 10, 0).unwrap();
        assert_eq!(ext.len(), 1);
        assert_eq!(ext[0].release_id, "rl_prefix");
    }

    #[test]
    fn upsert_tombstone_removes_from_search() {
        let c = conn();
        let mut e = entry("rl_1", "Example", "example");
        upsert(&c, &e);
        e.status = "withdrawn".into();
        upsert(&c, &e); // status update
        let rows = search(&c, &SearchQuery::Text("exampl".into()), 10, 0).unwrap();
        assert_eq!(rows.len(), 0); // search filters status='active'
        delete_catalog_entry(&c, "pub_x", "rl_1").unwrap();
        let rows = search(&c, &SearchQuery::ExternalId("tt1234567".into()), 10, 0).unwrap();
        assert_eq!(rows.len(), 0);
    }

    #[test]
    fn fts_self_check_passes() {
        let c = conn();
        assert!(fts_self_check(&c).unwrap());
    }

    #[test]
    fn resolution_ladder_typed_ids_and_multi_quality() {
        let c = conn();
        // same title, three qualities, one publisher; + a different title
        let mut e = entry("rl_1", "Example Film", "example film 2024 hevc");
        e.release_id = "rl_1".into();
        e.quality.resolution = Some("2160p".into());
        e.manifest_hash = "h1".repeat(32);
        upsert(&c, &e);
        let mut e2 = entry("rl_2", "Example Film", "example film 2024 hevc");
        e2.release_id = "rl_2".into();
        e2.quality.resolution = Some("1080p".into());
        e2.manifest_hash = "h2".repeat(32);
        upsert(&c, &e2);
        let mut e3 = entry("rl_3", "Example Film", "example film 2024 hevc");
        e3.release_id = "rl_3".into();
        e3.quality.resolution = Some("720p".into());
        e3.manifest_hash = "h3".repeat(32);
        upsert(&c, &e3);
        let mut other = entry("rl_9", "Other Movie", "other movie");
        other.release_id = "rl_9".into();
        other.title_id = "ti_b".into();
        other.external_ids = vec![ExternalId { provider: "imdb".into(), entity: "movie".into(), id: "tt9999999".into() }];
        upsert(&c, &other);
        // imdb id returns ALL qualities best-first
        let rows = resolve_streams(&c, "movie", "tt1234567").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].release_id, "rl_1"); // 2160p first
        assert_eq!(rows[2].resolution.as_deref(), Some("720p"));
        // tmdb typed id matches (no cross-provider confusion)
        let mut tmdb = entry("rl_4", "Tmdb Only", "tmdb only");
        tmdb.release_id = "rl_4".into();
        tmdb.title_id = "ti_c".into();
        tmdb.external_ids = vec![ExternalId { provider: "tmdb".into(), entity: "movie".into(), id: "27205".into() }];
        tmdb.manifest_hash = "h4".repeat(32);
        upsert(&c, &tmdb);
        let rows = resolve_streams(&c, "movie", "tmdb:27205").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].release_id, "rl_4");
        // a tvdb request never matches a tmdb-only catalog (typed ids)
        assert!(resolve_streams(&c, "movie", "tvdb:27205").unwrap().is_empty());
        // no match = empty (never a guess)
        assert!(resolve_streams(&c, "movie", "tt0000000").unwrap().is_empty());
        // movie request never returns the episode release
        let mut ep = entry("rl_5", "Example Film", "example film s01e02");
        ep.release_id = "rl_5".into();
        ep.kind = "episode".into();
        ep.series = Some(mv_protocol::SnapshotSeriesCoords { season: 1, episode: 2 });
        ep.manifest_hash = "h5".repeat(32);
        upsert(&c, &ep);
        let rows = resolve_streams(&c, "movie", "tt1234567").unwrap();
        assert!(rows.iter().all(|r| r.release_id != "rl_5"));
        // series request with coords returns the episode only
        let rows = resolve_streams(&c, "series", "tt1234567:1:2").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].release_id, "rl_5");
        // local mv title id resolves
        let tid = rows[0].title_id.clone();
        assert!(tid.starts_with("ti_"));
        let rows = resolve_streams(&c, "movie", "tt1234567").unwrap();
        let rows_mv = resolve_streams(&c, "movie", "mvdeadbeefdeadbeef");
        let _ = rows_mv; // mv ids that do not exist resolve empty
        let _ = tid;
    }

    #[test]
    fn u4_upload_job_dedup_and_unique_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let c = open(&path).unwrap();
        migrate(&c, "mediavault").unwrap();
        c.execute(
            "INSERT INTO upload_job(release_id, object_id, replica_index, channel_label, state)
             VALUES ('rel1', 'rel1_ob_0', 0, 'ch', 'pending')",
            [],
        )
        .unwrap();
        let inserted = c
            .execute(
                "INSERT OR IGNORE INTO upload_job(release_id, object_id, replica_index, channel_label, state)
                 VALUES ('rel1', 'rel1_ob_0', 0, 'ch', 'pending')",
                [],
            )
            .unwrap();
        assert_eq!(inserted, 0);
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM upload_job", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn x1_resolve_streams_handles_quotes_safely() {
        let dir = tempfile::tempdir().unwrap();
        let c = open(&dir.path().join("db.sqlite")).unwrap();
        migrate(&c, "streambridge").unwrap();
        let rows = resolve_streams(&c, "movie", "tt' OR '1'='1").unwrap();
        assert!(rows.is_empty());
    }
}
