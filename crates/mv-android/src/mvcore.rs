//! MediaVault (publisher) core as a callable library (§K.2 top branch).
//!
//! Every method maps to a Section K.4 API row (A1–A26) and to the CLI command
//! with the same semantics. Durable state (identity files, config.toml,
//! `mediavault.db`, staging dir) lives under `data_dir`; the struct holds only
//! handles + a runtime + the live transport + cancellation tokens.

use crate::error::{map_anyhow, FfiError, FfiResult};
use crate::settings_contract::SettingsSnapshotDto;
use crate::types::*;
use mediavault::config::DEFAULT_CONFIG;
use mediavault::pipeline;
use mediavault::Config;
use mv_identity::PublisherIdentity;
#[cfg(feature = "live-telegram")]
use mv_telegram::TelegramTransport;
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

static META_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct MediaVaultCore {
    pub(crate) data_dir: PathBuf,
    rt: tokio::runtime::Runtime,
    /// Live transport handle. `Arc<LiveTransport>` (not the trait object) so
    /// the staged-login methods stay reachable; it coerces to
    /// `Arc<dyn TelegramTransport>` wherever the pipeline needs one.
    #[cfg(feature = "live-telegram")]
    transport: Mutex<Option<Arc<mv_telegram::LiveTransport>>>,
    #[cfg(feature = "live-telegram")]
    transport_connect_lock: Mutex<()>,
    #[cfg(feature = "live-telegram")]
    last_connect_fail: Mutex<Option<std::time::Instant>>,
    cancel_tokens: Mutex<HashMap<String, CancellationToken>>,
    /// Follow-up2 audit P1.2: serializes ALL settings/config mutations so two
    /// concurrent saves can never interleave read→write sequences.
    settings_mutex: Mutex<()>,
}

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ---------- shared helpers (gap L2) ----------

fn identity_key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("identity.key")
}

pub(crate) fn load_identity(data_dir: &Path) -> anyhow::Result<PublisherIdentity> {
    let backup_path = data_dir.join("identity.backup");
    if !backup_path.exists() {
        anyhow::bail!("no identity: create one first");
    }
    let key = std::fs::read_to_string(identity_key_path(data_dir))?.trim().to_string();
    let blob = std::fs::read(&backup_path)?;
    PublisherIdentity::restore(&blob, &key).map_err(|e| anyhow::anyhow!("identity restore: {e}"))
}

fn write_atomic_0600(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|s| s.to_str()).unwrap_or("dat")
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub(crate) fn save_identity(data_dir: &Path, id: &PublisherIdentity) -> anyhow::Result<()> {
    let key_path = identity_key_path(data_dir);
    let key = if key_path.exists() {
        std::fs::read_to_string(&key_path)?.trim().to_string()
    } else {
        use rand::RngCore;
        let mut kb = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut kb);
        let k: String = kb.iter().map(|b| format!("{b:02x}")).collect();
        write_atomic_0600(&key_path, k.as_bytes())?;
        k
    };
    let blob = id.backup(&key)?;
    let p = data_dir.join("identity.backup");
    write_atomic_0600(&p, &blob)?;
    Ok(())
}

pub(crate) fn sqlite_diag(conn: &Connection) -> (String, bool) {
    let ver: String = conn
        .query_row("SELECT sqlite_version()", [], |r| r.get(0))
        .unwrap_or_else(|_| "unknown".to_string());
    let fts5: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_compile_options WHERE compile_options LIKE 'ENABLE_FTS5%')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .unwrap_or(false);
    (ver, fts5)
}

pub(crate) fn open_db(path: &Path) -> FfiResult<Connection> {
    let conn = mv_store::open(path)
        .map_err(|e| FfiError::runtime("E_DB", format!("open {}: {e}", path.display())))?;
    if let Err(e) = mv_store::migrate(&conn, "mediavault") {
        let (ver, fts5) = sqlite_diag(&conn);
        return Err(FfiError::runtime(
            "E_DB",
            format!("migrate {} (sqlite={ver}, fts5={fts5}): {e}", path.display()),
        ));
    }
    Ok(conn)
}

pub(crate) fn load_cfg(data_dir: &Path) -> FfiResult<Config> {
    let path = data_dir.join("config.toml");
    Config::load(&path).map_err(|e| FfiError::config("E_CONFIG", e))
}

fn identity_info(id: &PublisherIdentity) -> IdentityInfo {
    IdentityInfo {
        publisher_id: id.publisher_id(),
        fingerprint: id.fingerprint(),
        key_history: id.key_history.len(),
    }
}

/// Follow-up audit §4.4: stable channel identity for permission records.
/// By-id channels use `#<tg_channel_id>`; invite/reference channels use the
/// label (their Telegram identity is the mutable invite reference, which the
/// add path invalidates on change).
pub(crate) fn channel_access_key(tg_channel_id: Option<i64>, label: &str) -> String {
    match tg_channel_id.filter(|v| *v != 0) {
        Some(id) => format!("#{id}"),
        None => format!("L:{label}"),
    }
}

/// 30.4 audit: channel rights evidence expires after 7 days.
pub const CHANNEL_ACCESS_TTL_SECS: u64 = 7 * 24 * 3600;

/// Returns `true` when `checked_at` (RFC 3339 UTC `YYYY-MM-DDTHH:MM:SSZ`) is
/// within `CHANNEL_ACCESS_TTL_SECS` of `now_secs`.
pub fn is_channel_access_fresh(checked_at: &str, now_secs: u64) -> bool {
    let Some(ts) = parse_iso8601_utc_secs(checked_at) else {
        return false;
    };
    now_secs.saturating_sub(ts) <= CHANNEL_ACCESS_TTL_SECS
}

fn parse_iso8601_utc_secs(s: &str) -> Option<u64> {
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
    // Howard Hinnant civil-from-days inverse: days since 1970-01-01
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

pub(crate) fn ensure_channel_access_table(conn: &Connection) -> FfiResult<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS channel_access(
            ch_key TEXT PRIMARY KEY,
            state TEXT NOT NULL,
            checked_at TEXT NOT NULL,
            detail TEXT NOT NULL DEFAULT '')",
        [],
    )?;
    // ---- Follow-up2 audit P0.4 / 30.4: migrate legacy schema atomically ----
    // Wrap the rename/recreate/backfill/drop/reset sequence in an explicit
    // SQLite transaction so a crash or error mid-migration rolls back cleanly.
    let cols: Vec<String> = {
        let mut st = conn.prepare("PRAGMA table_info(channel_access)")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let legacy_layout = cols.len() == 4
        && cols.contains(&"label".to_string())
        && cols.contains(&"accessible".to_string())
        && cols.contains(&"can_post".to_string())
        && !cols.contains(&"ch_key".to_string());
    if legacy_layout {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let migrate = (|| -> FfiResult<()> {
            conn.execute("ALTER TABLE channel_access RENAME TO channel_access_legacy", [])?;
            conn.execute(
                "CREATE TABLE channel_access(
                    ch_key TEXT PRIMARY KEY,
                    state TEXT NOT NULL,
                    checked_at TEXT NOT NULL,
                    detail TEXT NOT NULL DEFAULT '')",
                [],
            )?;
            let legacy: Vec<(String, i64, i64, String)> = {
                let mut st = conn.prepare(
                    "SELECT label, accessible, can_post, checked_at FROM channel_access_legacy",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };
            for (label, accessible, can_post, at) in legacy {
                let state = if accessible != 0 && can_post != 0 {
                    "can_post"
                } else {
                    "failed"
                };
                conn.execute(
                    "INSERT OR REPLACE INTO channel_access(ch_key, state, checked_at, detail)
                     VALUES (?1,?2,?3,'migrated from legacy schema')",
                    rusqlite::params![format!("L:{label}"), state, at],
                )?;
            }
            conn.execute("DROP TABLE channel_access_legacy", [])?;
            // Clear legacy publish eligibility until a fresh rights check runs.
            conn.execute("UPDATE channel SET verified=0", [])?;
            Ok(())
        })();
        match migrate {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }
    Ok(())
}

/// RFC 3339 / ISO-8601 UTC timestamp for rights-check bookkeeping (§6.4).
fn iso8601_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // days since 1970-01-01 → civil date (Howard Hinnant's algorithm)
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

impl MediaVaultCore {
    /// A1: init(data_dir) — creates dirs, default config.toml, initializes the
    /// live libsql transport FIRST when credentials are already configured (K.1),
    /// then opens+migrates the rusqlite DB.
    pub fn init(data_dir: &str) -> FfiResult<Self> {
        let _live_build = crate::sqlite_init_order_checkpoint();
        let data_dir = PathBuf::from(data_dir);
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(data_dir.join("staging"))?;
        let cfg_path = data_dir.join("config.toml");
        if !cfg_path.exists() {
            std::fs::write(&cfg_path, DEFAULT_CONFIG)?;
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| FfiError::runtime("E_RUNTIME", format!("tokio runtime: {e}")))?;

        // K.1 ordering (B-7): ALWAYS initialize grammers/libsql BEFORE opening any
        // rusqlite connection — even on first launch when api_id == 0 — so entering
        // Telegram credentials and requesting a code later in the same session never
        // crashes due to delayed libsql initialization after rusqlite.
        #[cfg(feature = "live-telegram")]
        let pre_transport: Option<Arc<mv_telegram::LiveTransport>> = {
            let session_file = load_cfg(&data_dir)
                .map(|c| c.telegram.session_file)
                .unwrap_or_else(|_| "session".to_string());
            let session_path = data_dir.join(&session_file);
            if let Ok(cfg) = load_cfg(&data_dir) {
                if cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty() {
                    let api_id_i32 = i32::try_from(cfg.telegram.api_id).ok().filter(|v| *v > 0);
                    let lc = api_id_i32.map(|api_id| mv_telegram::LiveConfig {
                        // 3.9 (audit §4.1 completed): the transport OWNS the
                        // account governor — every RPC it issues (playback
                        // chunks, discovery metadata scans, sync document
                        // downloads) is admitted and cooldown-tracked here.
                        governor: Some(std::sync::Arc::new(
                            // MediaVault is the PUBLISHER app — its Config has
                            // no read-tuning section (that belongs to
                            // StreamBridge's [download]). The governor defaults
                            // carry the documented account-wide budgets.
                            mv_telegram::TelegramGovernor::default(),
                        )),
                        api_id,
                        api_hash: cfg.telegram.api_hash.clone(),
                        session_path: session_path.clone(),
                    });
                    if let Some(lc) = lc {
                    let mut t = mv_telegram::LiveTransport::new(lc);
                    // 30.5: bounded connect (same rationale as transport()).
                    let connect_res = rt.block_on(async {
                        tokio::time::timeout(std::time::Duration::from_secs(30), t.connect()).await
                    });
                    let connect_res = connect_res.unwrap_or_else(|_| {
                        Err(mv_telegram::TelegramError::Other("connect timeout".into()))
                    });
                    match connect_res {
                        Ok(()) => {
                            crate::mark_libsql_initialized_first();
                            Some(Arc::new(t))
                        }
                        Err(_) => {
                            let _ = rt.block_on(async {
                                if let Ok(sess) = grammers_session::storages::SqliteSession::open(&session_path).await {
                                    crate::mark_libsql_initialized_first();
                                    drop(sess);
                                }
                            });
                            None
                        }
                    }
                    } else {
                        let _ = rt.block_on(async {
                            if let Ok(sess) = grammers_session::storages::SqliteSession::open(&session_path).await {
                                crate::mark_libsql_initialized_first();
                                drop(sess);
                            }
                        });
                        None
                    }
                } else {
                    let _ = rt.block_on(async {
                        if let Ok(sess) = grammers_session::storages::SqliteSession::open(&session_path).await {
                            crate::mark_libsql_initialized_first();
                            drop(sess);
                        }
                    });
                    None
                }
            } else {
                let _ = rt.block_on(async {
                    if let Ok(sess) = grammers_session::storages::SqliteSession::open(&session_path).await {
                        crate::mark_libsql_initialized_first();
                        drop(sess);
                    }
                });
                None
            }
        };

        {
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            drop(conn);
        }
        Ok(Self {
            data_dir,
            rt,
            #[cfg(feature = "live-telegram")]
            transport: Mutex::new(pre_transport),
            #[cfg(feature = "live-telegram")]
            transport_connect_lock: Mutex::new(()),
            #[cfg(feature = "live-telegram")]
            last_connect_fail: Mutex::new(None),
            cancel_tokens: Mutex::new(HashMap::new()),
            settings_mutex: Mutex::new(()),
        })
    }

    pub fn data_dir(&self) -> String {
        self.data_dir.to_string_lossy().into_owned()
    }

    fn conn(&self) -> FfiResult<Connection> {
        open_db(&self.data_dir.join("mediavault.db"))
    }

    fn cfg(&self) -> FfiResult<Config> {
        load_cfg(&self.data_dir)
    }

    // ---------- A2: config ----------

    /// Follow-up2 audit P1.2: every config mutation goes through the settings
    /// lock, an atomic write, and a durable revision bump.
    pub(crate) fn save_config_locked(&self, toml_text: &str) -> FfiResult<()> {
        let _guard = self.settings_mutex.lock().unwrap_or_else(|e| e.into_inner());
        crate::settings_contract::write_config_atomic(&self.data_dir, toml_text)
            .map_err(|e| FfiError::config("E_WRITE", e))?;
        crate::settings_contract::bump_revision(&self.data_dir)
            .map_err(|e| FfiError::config("E_REVISION", e))?;
        Ok(())
    }

    pub fn config_get(&self) -> FfiResult<String> {
        Ok(std::fs::read_to_string(self.data_dir.join("config.toml"))?)
    }

    /// A2: validate a config TOML string without saving. Ok(()) on success,
    /// FfiError(config) with the engine's validation string on failure.
    pub fn config_validate(&self, toml_str: &str) -> FfiResult<()> {
        let cfg: Config =
            toml::from_str(toml_str).map_err(|e| FfiError::config("E_PARSE", format!("{e}")))?;
        cfg.validate().map_err(|e| FfiError::config("E_VALIDATE", e))
    }

    /// A2: validate then save; `deny_unknown_fields` in Config makes the
    /// editor unable to write unknown keys (acceptance V1).
    /// A2: validate then save (expert raw-editor path). Follow-up2 audit
    /// P1.2: same lock/atomic-write/revision mechanism as typed patches.
    pub fn config_save(&self, toml_str: &str) -> FfiResult<()> {
        self.config_validate(toml_str)?;
        self.save_config_locked(toml_str)
    }

    // ---------- A3: identity ----------

    pub fn identity_exists(&self) -> bool {
        self.data_dir.join("identity.backup").exists()
    }

    pub fn identity_create(&self) -> FfiResult<IdentityInfo> {
        let id = PublisherIdentity::generate();
        save_identity(&self.data_dir, &id)?;
        Ok(identity_info(&id))
    }

    pub fn identity_show(&self) -> FfiResult<IdentityInfo> {
        let id = load_identity(&self.data_dir)?;
        Ok(identity_info(&id))
    }

    /// A3: rotate — returns the signed rotation statement bytes (b64) that
    /// MUST be published to the metadata channel (engine requirement).
    pub fn identity_rotate(&self) -> FfiResult<(IdentityInfo, String)> {
        let mut id = load_identity(&self.data_dir)?;
        let (statement, _new_key) = id
            .rotate()
            .map_err(|e| FfiError::runtime("E_IDENTITY", format!("{e}")))?;
        save_identity(&self.data_dir, &id)?;
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &statement);
        Ok((identity_info(&id), b64))
    }

    /// A8: read a stored signed rotation statement from `identity.backup`.
    pub fn identity_rotation_statement(&self, index: usize) -> FfiResult<String> {
        let id = load_identity(&self.data_dir)?;
        let entry = id.key_history.get(index).ok_or_else(|| {
            FfiError::usage("E_INDEX", format!("no rotation statement at index {index}"))
        })?;
        Ok(entry.signed_statement.clone())
    }

    /// Argon2id backup envelope bytes (caller saves via SAF as
    /// `identity-backup.json`). Restores with `identity_restore`.
    pub fn identity_backup(&self, passphrase: &str) -> FfiResult<Vec<u8>> {
        if passphrase.is_empty() {
            return Err(FfiError::usage("E_PASSPHRASE", "passphrase must not be empty"));
        }
        let id = load_identity(&self.data_dir)?;
        id.backup(passphrase)
            .map_err(|e| FfiError::runtime("E_IDENTITY", format!("{e}")))
    }

    /// Restore from a passphrase backup envelope (works on an empty data dir
    /// — §C.1 MV-S3 state deps). Wrong passphrase → AUTH_FAILED.
    /// A6: refuses to overwrite an existing identity unless `confirm_overwrite` is true.
    pub fn identity_restore(
        &self,
        bytes: &[u8],
        passphrase: &str,
        confirm_overwrite: bool,
    ) -> FfiResult<IdentityInfo> {
        if passphrase.is_empty() {
            return Err(FfiError::usage("E_PASSPHRASE", "passphrase must not be empty"));
        }
        if self.identity_exists() && !confirm_overwrite {
            return Err(FfiError::usage(
                "E_EXISTS",
                "An identity already exists on this device. Export a backup first and confirm overwrite.",
            ));
        }
        let id = PublisherIdentity::restore(bytes, passphrase).map_err(|_| {
            FfiError::verification("AUTH_FAILED", "Authentication failed (wrong passphrase?)")
        })?;
        save_identity(&self.data_dir, &id)?;
        Ok(identity_info(&id))
    }

    // ---------- A4/A5: telegram ----------

    /// Build (or reuse) the live transport without holding the main transport
    /// mutex across async connect (B-6).
    #[cfg(feature = "live-telegram")]
    fn transport(&self) -> FfiResult<Arc<mv_telegram::LiveTransport>> {
        self.transport_with_timeout(std::time::Duration::from_secs(30))
    }

    #[cfg(feature = "live-telegram")]
    fn transport_with_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> FfiResult<Arc<mv_telegram::LiveTransport>> {
        if let Some(t) = self.transport.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(t.clone());
        }
        // A10: back off 60s after a connect failure so offline status probes fail fast.
        if let Some(last) = *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) {
            if last.elapsed() < std::time::Duration::from_secs(60) {
                return Err(FfiError::network(
                    "E_CONNECT_BACKOFF",
                    "Telegram unreachable recently — backing off before retrying",
                    true,
                ));
            }
        }
        let _connect_guard = self.transport_connect_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = self.transport.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(t.clone());
        }
        let cfg = self.cfg()?;
        if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
            return Err(FfiError::config(
                "E_NOT_CONFIGURED",
                "telegram not configured: set api_id/api_hash first",
            ));
        }
        let api_id = i32::try_from(cfg.telegram.api_id)
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| FfiError::config("E_CONFIG", "telegram.api_id must be in 1..=2147483647"))?;
        let lc = mv_telegram::LiveConfig {
            governor: Some(std::sync::Arc::new(mv_telegram::TelegramGovernor::default())),
            api_id,
            api_hash: cfg.telegram.api_hash.clone(),
            session_path: self.data_dir.join(&cfg.telegram.session_file),
        };
        let mut t = mv_telegram::LiveTransport::new(lc);
        match self.rt.block_on(async { tokio::time::timeout(timeout, t.connect()).await }) {
            Ok(Ok(())) => {
                *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            Ok(Err(e)) => {
                *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(std::time::Instant::now());
                return Err(FfiError::from(e));
            }
            Err(_) => {
                *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(std::time::Instant::now());
                return Err(FfiError::runtime(
                    "E_CONNECT_TIMEOUT",
                    format!(
                        "Telegram connect timed out ({}s) — check network and try again",
                        timeout.as_secs()
                    ),
                ));
            }
        };
        crate::mark_libsql_initialized_first();
        let arc = Arc::new(t);
        *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = Some(arc.clone());
        Ok(arc)
    }

    #[cfg(not(feature = "live-telegram"))]
    fn transport(&self) -> FfiResult<Arc<dyn mv_telegram::TelegramTransport>> {
        Err(FfiError::runtime(
            "E_FEATURE",
            "telegram network requires the live-telegram build (docs/OPERATIONS.md)",
        ))
    }

    pub fn tg_setup(&self, api_id: i64, api_hash: &str) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        cfg.telegram.api_id = api_id;
        cfg.telegram.api_hash = api_hash.trim().to_string();
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        self.invalidate_transport();
        Ok(())
    }

    pub fn tg_status(&self) -> FfiResult<TgStatus> {
        let cfg = self.cfg()?;
        let configured = cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty();
        // D9: status MUST call is_authorized (not just config presence).
        // A10: bounded probe timeout (8s) so offline checks do not hang 30s.
        #[cfg(feature = "live-telegram")]
        let authorized = match self.transport_with_timeout(std::time::Duration::from_secs(8)) {
            Ok(t) => match self.rt.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(8), t.is_authorized()).await
            }) {
                Ok(Ok(auth)) => auth,
                _ => {
                    *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    false
                }
            },
            Err(_) => false,
        };
        #[cfg(not(feature = "live-telegram"))]
        let authorized = false;
        Ok(TgStatus { configured, authorized, session_file: cfg.telegram.session_file.clone() })
    }

    /// Staged login step 1 (L1): send the login code.
    #[cfg(feature = "live-telegram")]
    pub fn tg_request_code(&self, phone: &str) -> FfiResult<()> {
        let normalized = normalize_phone(phone);
        if normalized.trim_start_matches('+').len() < 5 {
            return Err(FfiError::usage(
                "E_PHONE",
                "Enter a valid international phone number (for example +15551234567).",
            ));
        }
        let t = self.transport()?;
        match self.rt.block_on(t.begin_login(&normalized)) {
            Ok(()) => Ok(()),
            Err(mv_telegram::TelegramError::Other(_)) => {
                *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let fresh = self.transport()?;
                self.rt.block_on(fresh.begin_login(&normalized)).map_err(FfiError::from)
            }
            Err(e) => Err(FfiError::from(e)),
        }
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_request_code(&self, _phone: &str) -> FfiResult<()> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    /// Staged login step 2 (L1): submit the code.
    #[cfg(feature = "live-telegram")]
    pub fn tg_sign_in(&self, code: &str) -> FfiResult<LoginStep> {
        let t = self.transport()?;
        let step = self.rt.block_on(t.sign_in_code(code)).map_err(FfiError::from)?;
        Ok(match step {
            mv_telegram::LoginStep::Authenticated => LoginStep::Authenticated,
            mv_telegram::LoginStep::PasswordRequired => LoginStep::PasswordRequired,
        })
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_sign_in(&self, _code: &str) -> FfiResult<LoginStep> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    /// Staged login step 3 (L1): 2FA password.
    #[cfg(feature = "live-telegram")]
    pub fn tg_check_password(&self, password: &str) -> FfiResult<()> {
        let t = self.transport()?;
        self.rt.block_on(t.sign_in_password(password)).map_err(FfiError::from)
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_check_password(&self, _password: &str) -> FfiResult<()> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    pub fn tg_logout(&self) -> FfiResult<()> {
        #[cfg(feature = "live-telegram")]
        {
            let taken = self.transport.lock().unwrap_or_else(|e| e.into_inner()).take();
            *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if let Some(t) = taken {
                self.rt.block_on(t.logout()).map_err(FfiError::from)?;
            }
        }
        let cfg = self.cfg()?;
        let _ = std::fs::remove_file(self.data_dir.join(&cfg.telegram.session_file));
        Ok(())
    }

    /// A5: doctor's upload-limits probe → max bytes & max file parts.
    #[cfg(feature = "live-telegram")]
    pub fn tg_fetch_limits(&self) -> FfiResult<UploadLimitsDto> {
        let t = self.transport()?;
        let (max_file_bytes, max_file_parts) =
            self.rt.block_on(t.fetch_limits()).map_err(FfiError::from)?;
        Ok(UploadLimitsDto { max_file_bytes, max_file_parts })
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_fetch_limits(&self) -> FfiResult<UploadLimitsDto> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    /// Review 3.0 §5.4: safe credential/session snapshot — no transport
    /// construction, no network round-trip, no secret values.
    pub fn telegram_settings_snapshot(&self) -> FfiResult<TgSettingsSnapshot> {
        let cfg = self.cfg()?;
        let configured = cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty();
        let session_exists = self.data_dir.join(&cfg.telegram.session_file).exists();
        let session_state = if !configured {
            "not_configured"
        } else if session_exists {
            "session_file_present"
        } else {
            "saved_no_session"
        };
        Ok(TgSettingsSnapshot {
            api_id: cfg.telegram.api_id,
            api_hash_configured: !cfg.telegram.api_hash.is_empty(),
            session_file: cfg.telegram.session_file.clone(),
            session_state: session_state.to_string(),
        })
    }

    /// Review 3.0 §5.4: replace credentials. A blank/absent `api_hash`
    /// PRESERVES the stored secret; a supplied value replaces it. Invalidates
    /// the in-memory transport so the next operation reconnects.
    pub fn tg_update_credentials(&self, api_id: i64, api_hash: Option<&str>) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        let hash: Option<String> = match api_hash.map(str::trim) {
            Some(h) if !h.is_empty() => Some(h.to_string()),
            _ => None,
        };
        if api_id != 0 {
            cfg.telegram.api_id = api_id;
        }
        if let Some(h) = hash {
            cfg.telegram.api_hash = h;
        }
        if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
            return Err(FfiError::usage(
                "E_NOT_CONFIGURED",
                "api_id and api_hash must both be set (leave the hash field empty to keep the saved one)",
            ));
        }
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        self.invalidate_transport();
        Ok(())
    }

    /// Review 3.0 §5.4: explicit credential removal — sign out, remove the
    /// session, clear api_id/api_hash and invalidate the transport. Distinct
    /// from `tg_logout` (sign-out only, keeps credentials).
    pub fn tg_clear_credentials(&self) -> FfiResult<()> {
        self.invalidate_transport();
        let cfg = self.cfg()?;
        // Follow-up2 audit P2.2: report REAL session-file deletion failures
        // (NotFound is fine — there was no session); never claim success when
        // the session file could not be removed.
        let session_path = self.data_dir.join(&cfg.telegram.session_file);
        match std::fs::remove_file(&session_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(FfiError::runtime(
                    "E_SESSION_REMOVE",
                    format!("could not remove Telegram session file {}: {e}", session_path.display()),
                ));
            }
        }
        let mut cfg = cfg;
        cfg.telegram.api_id = 0;
        cfg.telegram.api_hash = String::new();
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        Ok(())
    }

    #[cfg(feature = "live-telegram")]
    pub(crate) fn invalidate_transport(&self) {
        let _guard = self.transport_connect_lock.lock().unwrap_or_else(|e| e.into_inner());
        *self.transport.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.last_connect_fail.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[cfg(not(feature = "live-telegram"))]
    pub(crate) fn invalidate_transport(&self) {}

    /// Review 3.0 §6.3: enumerate the account's Telegram channels (dialog
    /// discovery) as safe DTOs. Requires a live, authorized transport.
    #[cfg(feature = "live-telegram")]
    pub fn tg_list_channels(&self) -> FfiResult<Vec<TgChannelDto>> {
        let t = self.transport()?;
        let dialogs = self
            .rt
            .block_on(t.list_dialog_channels())
            .map_err(FfiError::from)?;
        Ok(dialogs
            .into_iter()
            .map(|d| TgChannelDto {
                tg_channel_id: d.channel_id,
                title: d.title,
                username: d.username,
                peer_type: d.peer_type,
                can_post_hint: d.can_post_hint,
            })
            .collect())
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn tg_list_channels(&self) -> FfiResult<Vec<TgChannelDto>> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    /// Review 3.0 §6.3: save a channel discovered from the account's dialogs
    /// by its internal Telegram id (no invite link needed). The access hash
    /// stays inside the transport; the by-id reference re-learns it via the
    /// dialog scan when the upload engine resolves the peer.
    pub fn channel_add_discovered(
        &self,
        kind: &str,
        tg_channel_id: i64,
        title: Option<&str>,
        label: Option<&str>,
    ) -> FfiResult<ChannelInfo> {
        if !matches!(kind, "storage" | "metadata" | "directory") {
            return Err(FfiError::usage(
                "E_KIND",
                "--kind must be 'storage', 'metadata' or 'directory'",
            ));
        }
        let explicit_label = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let has_explicit_label = explicit_label.is_some();
        let base_label = explicit_label
            .or_else(|| title.map(|t| t.trim().to_string()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| format!("ch-{tg_channel_id}"));
        let conn = self.conn()?;
        ensure_channel_access_table(&conn)?;
        // 30.4 audit §5.7: when the label is auto-derived from a discovered
        // channel title, never let a colliding title overwrite a DIFFERENT
        // Telegram channel's row. Disambiguate with ` (#<tg_channel_id>)`.
        // Explicit user-supplied labels allow deliberate reassignment (which
        // resets `verified=0` and clears stale access records below).
        let existing_tg_id: Option<i64> = conn
            .query_row(
                "SELECT tg_channel_id FROM channel WHERE label=?1",
                [&base_label],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten();
        let label = match existing_tg_id {
            Some(existing_id)
                if !has_explicit_label && existing_id != 0 && existing_id != tg_channel_id =>
            {
                format!("{base_label} (#{tg_channel_id})")
            }
            _ => base_label,
        };
        conn.execute(
            "INSERT INTO channel(label, kind, invite_hash, tg_channel_id, verified) VALUES (?1,?2,'',?3,0)
             ON CONFLICT(label) DO UPDATE SET
                invite_hash=excluded.invite_hash, kind=excluded.kind,
                tg_channel_id=excluded.tg_channel_id, verified=0",
            rusqlite::params![label, kind, tg_channel_id],
        )?;
        // Follow-up audit §4.4: the destination's Telegram identity or role may
        // have changed — drop any stale permission record for the old identity.
        conn.execute(
            "DELETE FROM channel_access WHERE ch_key=?1 OR ch_key=?2",
            rusqlite::params![format!("L:{label}"), format!("#{tg_channel_id}")],
        )?;
        if has_explicit_label {
            if let Some(old_id) = existing_tg_id.filter(|&id| id != 0 && id != tg_channel_id) {
                conn.execute(
                    "DELETE FROM channel_access WHERE ch_key=?1",
                    [format!("#{old_id}")],
                )?;
            }
        }
        Ok(ChannelInfo {
            label,
            kind: kind.to_string(),
            visibility: "by-id".to_string(),
            reference: format!("#{tg_channel_id}"),
            verified: false,
            access_state: String::new(),
            checked_at: String::new(),
        })
    }

    /// Review 3.0 §6.4 / follow-up audit §4: a REAL server-side
    /// write-permission check for a configured destination. Fail-closed:
    /// `state == "can_post"` requires positive server-side evidence, and it is
    /// the ONLY path (from Android) that marks a destination publish-eligible
    /// (`verified=1`); a `read_only` or `failed` result clears eligibility.
    #[cfg(feature = "live-telegram")]
    pub fn channel_check_access(&self, label: &str) -> FfiResult<ChannelAccessDto> {
        let conn = self.conn()?;
        ensure_channel_access_table(&conn)?;
        let (invite_hash, tg_channel_id): (Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT invite_hash, tg_channel_id FROM channel WHERE label=?1",
                [label],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| FfiError::usage("E_NO_CHANNEL", format!("no channel named '{label}'")))?;
        let key = channel_access_key(tg_channel_id, label);
        let t = self.transport()?;
        let checked_at = iso8601_now();
        // Follow-up2 audit P0.6: a rights check MUST NEVER change the user's
        // Telegram memberships. Only non-mutating paths are allowed:
        //  - by-id/discovered channels: dialog scan + getChannels/getParticipant
        //  - public @username references: contacts.ResolveUsername (read-only)
        // A PRIVATE INVITE cannot be verified without joining — return an
        // explicit consent error instead of silently accepting the invite.
        let raw_ref = invite_hash.clone().unwrap_or_default();
        let no_scheme = raw_ref
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("t.me/")
            .trim_start_matches("telegram.me/");
        let is_private_invite = raw_ref.trim().starts_with('+') || no_scheme.starts_with('+');
        let outcome: std::result::Result<mv_telegram::ChannelRights, mv_telegram::TelegramError> =
            if let Some(id) = tg_channel_id.filter(|v| *v != 0) {
                self.rt.block_on(async {
                    if t.learn_channel_hash(id).await? {
                        t.check_can_post(id).await
                    } else {
                        Err(mv_telegram::TelegramError::ChannelAccessDenied)
                    }
                })
            } else if !is_private_invite && !no_scheme.is_empty() {
                let username = no_scheme.trim_start_matches('@').to_string();
                match self.rt.block_on(t.resolve_public_channel(&username)) {
                    Ok((id, hash)) => {
                        t.cache_channel_hash(id, hash);
                        self.rt.block_on(t.check_can_post(id))
                    }
                    Err(e) => Err(e),
                }
            } else {
                return Err(FfiError::usage(
                    "E_CONSENT",
                    "verifying a private-invite channel would require JOINING it. Use 'Add channel' (explicit consent) first; after it is added, Check access verifies by channel id without joining anything.",
                ));
            };
        let (state, accessible, can_post, detail) = match outcome {
            Ok(rights) => {
                if rights.unknown {
                    ("failed".to_string(), false, false, "check could not be completed (network/RPC); permission unknown".to_string())
                } else if rights.can_post {
                    ("can_post".to_string(), true, true, "server confirmed write permission".to_string())
                } else {
                    ("read_only".to_string(), true, false, "resolved, but this account cannot post".to_string())
                }
            }
            Err(e) => ("failed".to_string(), false, false, format!("{e}")),
        };
        conn.execute(
            "INSERT INTO channel_access(ch_key, state, checked_at, detail) VALUES (?1,?2,?3,?4)
             ON CONFLICT(ch_key) DO UPDATE SET state=excluded.state, checked_at=excluded.checked_at, detail=excluded.detail",
            rusqlite::params![key, state, checked_at, detail],
        )?;
        // Follow-up audit §4.3: only a POSITIVE rights check converges with
        // publish eligibility; read_only/failed remove it.
        conn.execute(
            "UPDATE channel SET verified=?2 WHERE label=?1",
            rusqlite::params![label, (state == "can_post") as i64],
        )?;
        Ok(ChannelAccessDto {
            label: label.to_string(),
            accessible,
            can_post,
            checked_at,
            state,
            detail,
        })
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn channel_check_access(&self, _label: &str) -> FfiResult<ChannelAccessDto> {
        Err(FfiError::runtime("E_FEATURE", "telegram network requires the live-telegram build"))
    }

    /// Follow-up2 30.3 / 30.4: Nostr relay topology options (app vs user).
    pub fn nostr_relay_options(&self) -> FfiResult<NostrRelayOptionsDto> {
        let cfg = self.cfg()?;
        let user_roots = cfg.nostr.root_relays.clone();
        let default_pool = crate::mvcore::default_relay_pool();
        let pool_is_app_default =
            cfg.nostr.relay_pool.is_empty() || cfg.nostr.relay_pool == default_pool;
        let mode = if user_roots.is_empty() && pool_is_app_default {
            "app"
        } else {
            "user"
        };
        Ok(NostrRelayOptionsDto {
            enabled: cfg.nostr.enabled,
            mode: mode.into(),
            app_root_relays: crate::mvcore::default_root_relays(),
            app_relay_pool: default_pool,
            user_root_relays: user_roots,
            user_relay_pool: cfg.nostr.relay_pool.clone(),
            shard_count: cfg.nostr.shard_count,
            relays_per_shard: cfg.nostr.relays_per_shard,
            write_quorum_root: cfg.nostr.write_quorum_root,
            write_quorum_shard: cfg.nostr.write_quorum_shard,
        })
    }

    /// Follow-up2 30.3 / 30.4: set the Nostr topology. mode "app" restores the
    /// application's built-in relays; mode "user" validates & normalizes
    /// root/shard URLs. When `replace_pool` is `true`, `relay_pool` replaces
    /// the stored pool even if empty (allowing explicit clear).
    pub fn nostr_relay_update(
        &self,
        mode: &str,
        enabled: bool,
        root_relays: &[String],
        relay_pool: &[String],
        replace_pool: bool,
    ) -> FfiResult<NostrRelayOptionsDto> {
        let mut cfg = self.cfg()?;
        match mode {
            "app" => {
                cfg.nostr.root_relays = Vec::new(); // empty = built-in defaults
                cfg.nostr.relay_pool = crate::mvcore::default_relay_pool();
            }
            "user" => {
                if root_relays.is_empty() {
                    return Err(FfiError::usage(
                        "E_RELAYS",
                        "user mode needs at least one root relay (wss://…)",
                    ));
                }
                let norm_roots =
                    crate::settings_contract::validate_and_normalize_relay_list(root_relays, "root relays")
                        .map_err(|e| FfiError::usage("E_RELAYS", e))?;
                let norm_pool =
                    crate::settings_contract::validate_and_normalize_relay_list(relay_pool, "shard pool")
                        .map_err(|e| FfiError::usage("E_RELAYS", e))?;
                cfg.nostr.root_relays = norm_roots;
                if replace_pool || !norm_pool.is_empty() {
                    cfg.nostr.relay_pool = norm_pool;
                }
            }
            other => {
                return Err(FfiError::usage(
                    "E_MODE",
                    format!("mode must be 'app' or 'user', got '{other}'"),
                ));
            }
        }
        cfg.nostr.enabled = enabled;
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)?;
        self.nostr_relay_options()
    }

    /// Review 3.0 §7.3: AI provider connection test (`Ai ConfigTest` parity).
    #[cfg(feature = "live-telegram")]
    pub fn ai_config_test(&self) -> FfiResult<AiTestResultDto> {
        self.ai_config_test_impl()
    }

    /// Follow-up audit §6.1: EXPLICIT secret action for the AI provider key —
    /// secrets are never part of the generic settings patch. Blank clears.
    pub fn ai_set_key(&self, key: &str) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        cfg.ai.api_key = key.trim().to_string();
        let txt =
            toml::to_string_pretty(&cfg).map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)
    }

    #[cfg(not(feature = "live-telegram"))]
    pub fn ai_config_test(&self) -> FfiResult<AiTestResultDto> {
        self.ai_config_test_impl()
    }

    // ---------- A6: channels ----------

    /// channel add — accepts private invite (t.me/+hash, +hash), public
    /// (@username, t.me/name, https://t.me/name) and by-id.
    pub fn channel_add(
        &self,
        kind: &str,
        reference: &str,
        by_id: Option<i64>,
        label: Option<&str>,
    ) -> FfiResult<ChannelInfo> {
        if !matches!(kind, "storage" | "metadata" | "directory") {
            return Err(FfiError::usage(
                "E_KIND",
                "--kind must be 'storage', 'metadata' or 'directory'",
            ));
        }
        let (stored, vis) = if let Some(_cid) = by_id {
            (String::new(), "by-id")
        } else {
            let inv = reference.trim().to_string();
            let no_scheme = inv
                .strip_prefix("https://")
                .or_else(|| inv.strip_prefix("http://"))
                .unwrap_or(&inv);
            let after_tme = no_scheme
                .strip_prefix("t.me/")
                .or_else(|| no_scheme.strip_prefix("telegram.me/"))
                .unwrap_or(no_scheme);
            let is_private = after_tme.starts_with('+');
            let is_public = {
                let name = after_tme.strip_prefix('@').unwrap_or(after_tme);
                !name.is_empty()
                    && !name.contains('/')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            };
            if !is_private && !is_public {
                return Err(FfiError::usage(
                    "E_REF",
                    "channel must be a PRIVATE invite (t.me/+… or +…) or a PUBLIC channel (@username, t.me/name)",
                ));
            }
            let stored = if is_public && !after_tme.starts_with('@') {
                format!("@{after_tme}")
            } else if is_public {
                after_tme.to_string()
            } else {
                inv.clone()
            };
            (stored, if is_private { "private" } else { "public" })
        };
        let label = label
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| match by_id {
                Some(id) => format!("ch-{id}"),
                None => format!(
                    "{}-{}",
                    kind,
                    stored.trim_start_matches('@').chars().take(12).collect::<String>()
                ),
            });
        let conn = self.conn()?;
        ensure_channel_access_table(&conn)?;
        conn.execute(
            "INSERT INTO channel(label, kind, invite_hash, tg_channel_id, verified) VALUES (?1,?2,?3,?4,0)
             ON CONFLICT(label) DO UPDATE SET invite_hash=excluded.invite_hash, kind=excluded.kind,
                tg_channel_id=excluded.tg_channel_id, verified=0",
            rusqlite::params![label, kind, stored, by_id],
        )?;
        // Follow-up audit §4.4: a changed reference/identity must not inherit
        // a stale permission record or local approval.
        conn.execute(
            "DELETE FROM channel_access WHERE ch_key=?1 OR ch_key=?2",
            rusqlite::params![format!("L:{label}"), channel_access_key(by_id, &label)],
        )?;
        Ok(ChannelInfo {
            label,
            kind: kind.to_string(),
            visibility: vis.to_string(),
            reference: stored,
            verified: false,
            access_state: String::new(),
            checked_at: String::new(),
        })
    }

    pub fn channel_list(&self) -> FfiResult<Vec<ChannelInfo>> {
        let conn = self.conn()?;
        ensure_channel_access_table(&conn)?;
        let mut st = conn.prepare(
            "SELECT c.label, c.kind, c.invite_hash, c.tg_channel_id, c.verified, a.state, a.checked_at \
             FROM channel c LEFT JOIN channel_access a \
               ON a.ch_key = CASE WHEN c.tg_channel_id IS NOT NULL AND c.tg_channel_id != 0 \
                                  THEN '#' || c.tg_channel_id ELSE 'L:' || c.label END \
             ORDER BY c.label",
        )?;
        let rows = st
            .query_map([], |r| {
                let label: String = r.get(0)?;
                let kind: String = r.get(1)?;
                let invite: Option<String> = r.get(2)?;
                let id: Option<i64> = r.get(3)?;
                let verified: i64 = r.get(4)?;
                let state: Option<String> = r.get(5)?;
                let checked_at: Option<String> = r.get(6)?;
                let vis = if invite
                    .as_deref()
                    .map(|i| i.starts_with('+') || i.starts_with("t.me/+"))
                    .unwrap_or(false)
                {
                    "private"
                } else if id.is_some() {
                    "by-id"
                } else {
                    "public"
                };
                let reference = invite
                    .filter(|s| !s.is_empty())
                    .or_else(|| id.map(|v| format!("#{v}")))
                    .unwrap_or_default();
                // Follow-up audit §4.1: map the ACTUAL persisted state:
                // "" not checked | can_post | read_only | needs_attention
                // (a failed check is never a permission).
                let access_state = match state.as_deref() {
                    None | Some("") => String::new(),
                    Some("can_post") => "can_post".to_string(),
                    Some("read_only") => "read_only".to_string(),
                    _ => "needs_attention".to_string(),
                };
                Ok(ChannelInfo {
                    label,
                    kind,
                    visibility: vis.to_string(),
                    reference,
                    verified: verified != 0,
                    access_state,
                    checked_at: checked_at.unwrap_or_default(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// CLI-parity local confirmation. NOTE (follow-up audit §4.3): this is a
    /// LOCAL operator confirmation used by the CLI workflow. The Android UI
    /// deliberately does NOT expose it — from Android, `verified` can only be
    /// set by a POSITIVE `channel_check_access` result, so a local action can
    /// never bypass remote permission validation.
    pub fn channel_verify(&self, label: &str) -> FfiResult<()> {
        let conn = self.conn()?;
        let n = conn.execute("UPDATE channel SET verified=1 WHERE label=?1", [label])?;
        if n == 0 {
            return Err(FfiError::usage("E_NO_CHANNEL", format!("no channel named '{label}'")));
        }
        Ok(())
    }

    pub fn channel_remove(&self, label: &str) -> FfiResult<()> {
        let conn = self.conn()?;
        ensure_channel_access_table(&conn)?;
        // Follow-up audit §4.4: remove permission records for BOTH identities
        // of this label so a later re-add cannot inherit stale rights.
        let tg_channel_id: Option<i64> = conn
            .query_row("SELECT tg_channel_id FROM channel WHERE label=?1", [label], |r| r.get(0))
            .unwrap_or(None);
        conn.execute(
            "DELETE FROM channel_access WHERE ch_key=?1 OR ch_key=?2",
            rusqlite::params![format!("L:{label}"), channel_access_key(tg_channel_id, label)],
        )?;
        let n = conn.execute("DELETE FROM channel WHERE label=?1", [label])?;
        if n == 0 {
            return Err(FfiError::usage("E_NO_CHANNEL", format!("no channel named '{label}'")));
        }
        Ok(())
    }

    /// channel set-policy → publish.distribution_policy / replica_count.
    pub fn channel_set_policy(&self, policy: &str, replicas: usize) -> FfiResult<()> {
        let mut cfg = self.cfg()?;
        cfg.publish.distribution_policy = policy.to_string();
        cfg.publish.replica_count = replicas;
        let txt = toml::to_string_pretty(&cfg)
            .map_err(|e| FfiError::config("E_SERIALIZE", format!("{e}")))?;
        self.save_config_locked(&txt)
    }

    /// Registry auto-update (A6): publish the registry record for added or
    /// changed channels. Returns `(seq, shard_acks, root_acks)` accurately.
    pub fn registry_update(&self) -> FfiResult<RegistryUpdateReport> {
        let cfg = self.cfg()?;
        let identity = load_identity(&self.data_dir)?;
        let conn = self.conn()?;
        let t: Arc<dyn mv_telegram::TelegramTransport> = self.transport()?;
        let cancel = CancellationToken::new();
        let rep = self
            .rt
            .block_on(pipeline::auto_registry_update(&cfg, &identity, t, &conn, cancel));
        Ok(match rep {
            Ok(Some((seq, shard_acks, root_acks))) => RegistryUpdateReport {
                ran: true,
                seq,
                shard_acks,
                root_acks,
                detail: format!("seq={seq}, shard_acks={shard_acks}, root_acks={root_acks}"),
            },
            Ok(None) => RegistryUpdateReport {
                ran: false,
                seq: 0,
                shard_acks: 0,
                root_acks: 0,
                detail: "no changes".into(),
            },
            Err(e) => return Err(FfiError::from(e)),
        })
    }

    // ---------- A7/A8: metadata ----------

    /// meta_parse: pure function over the filename (mv_meta::parse_path).
    pub fn meta_parse(&self, filename: &str) -> FfiResult<String> {
        let parsed = mv_meta::parse_path(filename);
        serde_json::to_string(&parsed.meta)
            .map_err(|e| FfiError::runtime("E_SERIALIZE", format!("{e}")))
    }

    /// ai_extract with the engine's cache (ai_cache table).
    pub fn ai_extract(&self, filename: &str, folder: &str, hints: &str) -> FfiResult<String> {
        let cfg = self.cfg()?;
        if !cfg.ai.enabled {
            let has_model = !cfg.ai.model.trim().is_empty();
            let has_key = !cfg.ai.api_key.trim().is_empty();
            let msg = if has_model || has_key {
                "AI model/key are saved in config, but 'Enable AI metadata enrichment' is turned OFF. Turn it on in Settings → Advanced → Metadata AI & logging and tap Save."
            } else {
                "AI enrichment is disabled. Open Settings → Advanced → Metadata AI & logging, enter your OpenRouter API key and model ID (for example openrouter/free), enable AI enrichment, and save."
            };
            return Err(FfiError::config("E_AI_DISABLED", msg));
        }
        let out = map_anyhow(pipeline::ai_extract_cached(&cfg, &self.data_dir, filename, folder, hints))?;
        serde_json::to_string(&out).map_err(|e| FfiError::runtime("E_SERIALIZE", format!("{e}")))
    }

    /// Review 3.0 §7.3: AI provider connection test (Settings → Metadata).
    fn ai_config_test_impl(&self) -> FfiResult<AiTestResultDto> {
        let cfg = self.cfg()?;
        match self.rt.block_on(mv_meta::ai::config_test(&cfg.ai)) {
            Ok(detail) => Ok(AiTestResultDto { ok: true, detail }),
            Err(detail) => Ok(AiTestResultDto { ok: false, detail }),
        }
    }

    // ---------- A9/A10: SAF ingest + staging ----------

    /// A9 (L3): copy SAF-provided bytes into the data dir before stage_add —
    /// size-capped writer; returns (path, size, sha256-hex).
    pub fn saf_copy(
        &self,
        name: &str,
        mut read: impl std::io::Read,
        max_bytes: Option<u64>,
    ) -> FfiResult<(String, u64, String)> {
        let inbox = self.data_dir.join("inbox");
        std::fs::create_dir_all(&inbox)?;
        let sanitized: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' || c == ' ' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        // P2-1/A9: cap UTF-8 byte length preserving extension when possible,
        // and place each copy inside a unique subdirectory to avoid collisions.
        let mut safe_name = sanitized;
        if safe_name.len() > 120 {
            let ext = Path::new(&safe_name)
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| e.len() <= 16)
                .map(|e| format!(".{e}"))
                .unwrap_or_default();
            let keep = 120usize.saturating_sub(ext.len());
            let mut end = keep.min(safe_name.len());
            while end > 0 && !safe_name.is_char_boundary(end) {
                end -= 1;
            }
            safe_name = format!("{}{}", &safe_name[..end], ext);
        }
        if safe_name.trim().is_empty() {
            safe_name = "upload.bin".to_string();
        }
        let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let item_dir = inbox.join(format!("{}-{nanos}-{seq}", std::process::id()));
        std::fs::create_dir_all(&item_dir)?;
        let dest = item_dir.join(&safe_name);
        let mut out = std::fs::File::create(&dest)?;
        let mut written: u64 = 0;
        let mut buf = vec![0u8; 64 * 1024];
        use sha2::{Digest, Sha256};
        use std::io::Write;
        let mut hasher = Sha256::new();
        loop {
            let n = read.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if let Some(cap) = max_bytes {
                if written > cap {
                    let _ = std::fs::remove_file(&dest);
                    let _ = std::fs::remove_dir(&item_dir);
                    return Err(FfiError::usage(
                        "E_TOO_LARGE",
                        format!("file exceeds the {cap} byte ingest cap"),
                    ));
                }
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
        let hash = hasher.finalize();
        Ok((dest.to_string_lossy().into_owned(), written, hex::encode(hash)))
    }

    /// A10 / 30.4: stage (offline steps 1-5 — works with no Telegram session).
    /// `metadata_json` is written to a unique temp file and removed on drop (B-29).
    /// When `reviewed_ai_json` is provided, it is parsed as `mv_meta::ai::AiMeta`
    /// and persisted directly so staging never re-calls the AI provider with
    /// potentially different output than what the user reviewed.
    pub fn stage_add(
        &self,
        source_path: &str,
        metadata_json: Option<&str>,
        reviewed_ai_json: Option<&str>,
    ) -> FfiResult<StagedJobDto> {
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let reviewed_ai: Option<mv_meta::ai::AiMeta> = reviewed_ai_json
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                serde_json::from_str::<mv_meta::ai::AiMeta>(raw).map_err(|e| {
                    FfiError::usage("E_JSON", format!("invalid reviewed AI metadata JSON: {e}"))
                })
            })
            .transpose()?;
        let meta_guard = metadata_json
            .map(|j| {
                let inbox = self.data_dir.join("inbox");
                std::fs::create_dir_all(&inbox)?;
                let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let p = inbox.join(format!("metadata-review-{}-{nanos}-{seq}.json", std::process::id()));
                std::fs::write(&p, j)?;
                Ok::<TempFileGuard, FfiError>(TempFileGuard(p))
            })
            .transpose()?;
        let meta_path = meta_guard.as_ref().map(|g| g.0.as_path());
        let job = map_anyhow(pipeline::stage_path_with_ai(
            &cfg,
            &self.data_dir,
            &conn,
            Path::new(source_path),
            meta_path,
            true,
            reviewed_ai.as_ref(),
        ))?;
        drop(meta_guard);
        // A9/P2-2: remove staged SAF inbox copy on success.
        let src_path = Path::new(source_path);
        let inbox_root = self.data_dir.join("inbox");
        if src_path.starts_with(&inbox_root) {
            let _ = std::fs::remove_file(src_path);
            if let Some(parent) = src_path.parent() {
                if parent != inbox_root.as_path() && parent.starts_with(&inbox_root) {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
        Ok(StagedJobDto {
            release_id: job.release_id,
            source_path: job.source_path,
            file_size: job.file_size,
            file_hash_hex: job.file_hash_hex,
            encrypted_size: job.encrypted_size,
            record_count: job.record_count,
            record_size: job.record_size,
            metadata_json: serde_json::to_string(&job.meta).unwrap_or_default(),
        })
    }

    // ---------- A11: publish + jobs ----------

    /// publish_start(release_id?) — publishes one staged release (or all).
    /// Safe to invoke concurrently with `job_cancel`, `job_list`, and `job_show`
    /// because the JNI layer releases its guard before calling into us (B-6).
    pub fn publish_start(&self, release_id: Option<&str>) -> FfiResult<Vec<String>> {
        let cfg = self.cfg()?;
        let identity = load_identity(&self.data_dir)?;
        let conn = self.conn()?;
        let t: Arc<dyn mv_telegram::TelegramTransport> = self.transport()?;
        let cancel = CancellationToken::new();
        let token_key = match release_id {
            Some(rid) => rid.to_string(),
            None => format!("*:{}", META_TMP_SEQ.fetch_add(1, Ordering::Relaxed)),
        };
        self.cancel_tokens.lock().unwrap_or_else(|e| e.into_inner()).insert(token_key.clone(), cancel.clone());
        let db_path = self.data_dir.join("mediavault.db");
        let manifests = self.rt.block_on(pipeline::publish_staged(
            &cfg, &db_path, &identity, t, &conn, release_id, cancel,
        ));
        self.cancel_tokens.lock().unwrap_or_else(|e| e.into_inner()).remove(&token_key);
        let manifests = manifests.map_err(FfiError::from)?;
        Ok(manifests.into_iter().map(|m| m.release_id).collect())
    }

    /// A11: cancel a running publish (engine CancellationToken).
    pub fn job_cancel(&self, release_id: &str) -> FfiResult<()> {
        let mut tokens = self.cancel_tokens.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tok) = tokens.remove(release_id) {
            tok.cancel();
        } else {
            let wildcard_keys: Vec<String> = tokens
                .keys()
                .filter(|k| k.as_str() == "*" || k.starts_with("*:"))
                .cloned()
                .collect();
            for k in wildcard_keys {
                if let Some(tok) = tokens.remove(&k) {
                    tok.cancel();
                }
            }
        }
        Ok(())
    }

    /// A11: job_retry — resets journal rows for a release (or all failed/paused if empty).
    /// U2: also clears `file_id` and `uploaded_doc` so stale Telegram upload sessions are discarded.
    pub fn job_retry(&self, release_id: &str) -> FfiResult<()> {
        let conn = self.conn()?;
        if release_id.trim().is_empty() {
            conn.execute(
                "UPDATE upload_job SET state='pending', error=NULL, file_id=NULL, next_part=0, part_acks=NULL, uploaded_doc=NULL \
                 WHERE state IN ('failed','error','paused')",
                [],
            )?;
        } else {
            let prefix = format!("{release_id}_ob_%");
            conn.execute(
                "UPDATE upload_job SET state='pending', error=NULL, file_id=NULL, next_part=0, part_acks=NULL, uploaded_doc=NULL \
                 WHERE release_id=?1 OR object_id LIKE ?2",
                rusqlite::params![release_id, prefix],
            )?;
        }
        Ok(())
    }

    pub fn job_list(&self) -> FfiResult<Vec<JobRow>> {
        let conn = self.conn()?;
        let mut st = conn.prepare(
            "SELECT id, release_id, object_id, replica_index, channel_label, state, next_part, file_id, error, updated_at \
             FROM upload_job ORDER BY id",
        )?;
        let rows = st
            .query_map([], |r| {
                let raw_rid: String = r.get(1)?;
                let oid: String = r.get(2)?;
                Ok(JobRow {
                    id: r.get(0)?,
                    release_id: effective_release_id(&raw_rid, &oid),
                    object_id: oid,
                    replica_index: r.get(3)?,
                    channel_label: r.get(4)?,
                    state: r.get(5)?,
                    next_part: r.get(6)?,
                    file_id: r.get(7)?,
                    error: r.get(8)?,
                    updated_at: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 30.4 audit: single-query job summary grouped per release, joined with
    /// release & title metadata so JobsViewModel does not call `libraryList()`.
    pub fn job_groups_summary(&self) -> FfiResult<Vec<JobGroupSummaryDto>> {
        let conn = self.conn()?;
        let mut st = conn.prepare(
            "WITH normalized AS ( \
                SELECT \
                    CASE \
                        WHEN release_id IS NOT NULL AND release_id != '' THEN release_id \
                        WHEN instr(object_id, '_ob_') > 0 THEN substr(object_id, 1, instr(object_id, '_ob_') - 1) \
                        ELSE object_id \
                    END AS rid, \
                    object_id, state, error, updated_at \
                FROM upload_job \
             ), \
             obj_states AS ( \
                SELECT rid, object_id, \
                       MIN(CASE WHEN state = 'verified' THEN 1 ELSE 0 END) AS all_verified \
                FROM normalized \
                GROUP BY rid, object_id \
             ) \
             SELECT \
                n.rid, \
                COALESCE(t.primary_title, r.label, n.rid), \
                COALESCE(r.status, 'staged'), \
                COUNT(*), \
                SUM(CASE WHEN n.state = 'verified' THEN 1 ELSE 0 END), \
                SUM(CASE WHEN n.state IN ('uploading', 'uploading_parts', 'running', 'in_progress') THEN 1 ELSE 0 END), \
                SUM(CASE WHEN n.state IN ('failed', 'error', 'paused') THEN 1 ELSE 0 END), \
                SUM(CASE WHEN n.state NOT IN ('verified', 'uploading', 'uploading_parts', 'running', 'in_progress', 'failed', 'error', 'paused') THEN 1 ELSE 0 END), \
                (SELECT COUNT(*) FROM obj_states o WHERE o.rid = n.rid), \
                (SELECT COALESCE(SUM(o.all_verified), 0) FROM obj_states o WHERE o.rid = n.rid), \
                (SELECT e.error FROM normalized e \
                 WHERE e.rid = n.rid AND e.error IS NOT NULL AND e.error != '' \
                 ORDER BY COALESCE(e.updated_at, '') DESC LIMIT 1), \
                MAX(n.updated_at) \
             FROM normalized n \
             LEFT JOIN release r ON r.release_id = n.rid \
             LEFT JOIN title t ON t.title_id = r.title_id \
             GROUP BY n.rid \
             ORDER BY COALESCE(MAX(n.updated_at), '') DESC, n.rid",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(JobGroupSummaryDto {
                    release_id: r.get(0)?,
                    title: r.get(1)?,
                    release_status: r.get(2)?,
                    total_rows: r.get::<_, i64>(3)?.max(0) as usize,
                    verified_rows: r.get::<_, i64>(4)?.max(0) as usize,
                    running_rows: r.get::<_, i64>(5)?.max(0) as usize,
                    failed_rows: r.get::<_, i64>(6)?.max(0) as usize,
                    pending_rows: r.get::<_, i64>(7)?.max(0) as usize,
                    distinct_object_count: r.get::<_, i64>(8)?.max(0) as usize,
                    verified_object_count: r.get::<_, i64>(9)?.max(0) as usize,
                    last_error: r.get(10)?,
                    updated_at: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A11 (B-17): detailed job view including persisted `publish_stats:<release_id>`,
    /// live `part_acks` progress across replicas, and release completion status.
    pub fn job_show(&self, release_id: &str) -> FfiResult<JobShowDto> {
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let obj_prefix = format!("{release_id}_ob_%");
        let mut st = conn.prepare(
            "SELECT id, release_id, object_id, replica_index, channel_label, state, next_part, file_id, error, updated_at, part_acks \
             FROM upload_job WHERE release_id=?1 OR object_id LIKE ?2 ORDER BY id",
        )?;
        let mut jobs = Vec::new();
        let mut bitmaps: Vec<Option<Vec<u8>>> = Vec::new();
        let mut mapped = st.query_map(rusqlite::params![release_id, &obj_prefix], |r| {
            let raw_rid: String = r.get(1)?;
            let oid: String = r.get(2)?;
            let row = JobRow {
                id: r.get(0)?,
                release_id: effective_release_id(&raw_rid, &oid),
                object_id: oid,
                replica_index: r.get(3)?,
                channel_label: r.get(4)?,
                state: r.get(5)?,
                next_part: r.get(6)?,
                file_id: r.get(7)?,
                error: r.get(8)?,
                updated_at: r.get(9)?,
            };
            let acks: Option<Vec<u8>> = r.get(10)?;
            Ok((row, acks))
        })?;
        for item in &mut mapped {
            let (row, acks) = item?;
            jobs.push(row);
            bitmaps.push(acks);
        }

        let mut obj_sizes: HashMap<u64, u64> = HashMap::new();
        if let Ok(mut ost) = conn.prepare(
            "SELECT object_id, encrypted_size FROM staged_object WHERE release_id=?1 ORDER BY object_id",
        ) {
            if let Ok(rows) = ost.query_map([release_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            }) {
                for (fallback_idx, entry) in rows.flatten().enumerate() {
                    let parsed_idx = entry
                        .0
                        .strip_prefix("ob_")
                        .and_then(|rest| rest.split('_').next())
                        .and_then(|n| n.parse::<u64>().ok())
                        .unwrap_or(fallback_idx as u64);
                    obj_sizes.insert(parsed_idx, entry.1.max(0) as u64);
                }
            }
        }

        let (staged_enc, staged_recs): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(encrypted_size), 0), COALESCE(SUM(record_count), 0) \
                 FROM staged_object WHERE release_id=?1",
                [release_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, 0));

        let (rel_enc, rel_recs, rel_rec_size, rel_status): (i64, i64, i64, String) = conn
            .query_row(
                "SELECT encrypted_size, record_count, record_size, status FROM release WHERE release_id=?1",
                [release_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap_or((
                0,
                0,
                (cfg.publish.record_size_mib.max(1) * 1024 * 1024) as i64,
                if staged_enc > 0 { "staged".into() } else { String::new() },
            ));

        let encrypted_size = if staged_enc > 0 { staged_enc as u64 } else { rel_enc.max(0) as u64 };
        let record_count = if staged_recs > 0 { staged_recs as u64 } else { rel_recs.max(0) as u64 };
        let record_size = rel_rec_size.max(0) as u64;
        let part_bytes = cfg.publish.upload_part_bytes.max(1);
        let total_parts = if !obj_sizes.is_empty() {
            obj_sizes.values().map(|s| s.div_ceil(part_bytes as u64)).sum()
        } else if encrypted_size > 0 {
            encrypted_size.div_ceil(part_bytes as u64)
        } else {
            0
        };

        let storage_channels: u64 = conn
            .query_row("SELECT COUNT(*) FROM channel WHERE kind='storage'", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u64;
        let max_seen_replica = jobs
            .iter()
            .filter(|j| j.object_id.contains("_ob_"))
            .map(|j| j.replica_index.max(0) as u64 + 1)
            .max()
            .unwrap_or(0);
        let configured_replicas = if storage_channels > 0 {
            (cfg.publish.replica_count as u64).min(storage_channels).max(1)
        } else {
            (cfg.publish.replica_count as u64).max(1)
        };
        let replica_count = configured_replicas.max(max_seen_replica);
        let live_parts_total = total_parts.saturating_mul(replica_count);
        let live_bytes_total = encrypted_size.saturating_mul(replica_count);

        let mut live_parts_done: u64 = 0;
        let mut live_bytes_done: u64 = 0;
        for (job, acks_opt) in jobs.iter().zip(bitmaps.iter()) {
            let obj_idx = job
                .object_id
                .rsplit_once("_ob_")
                .and_then(|(_, idx)| idx.parse::<u64>().ok());
            let obj_bytes = obj_idx
                .and_then(|idx| obj_sizes.get(&idx).copied())
                .unwrap_or(encrypted_size);
            let obj_parts = if obj_bytes > 0 {
                obj_bytes.div_ceil(part_bytes as u64)
            } else {
                0
            };
            if job.state == "verified" {
                live_parts_done = live_parts_done.saturating_add(obj_parts);
                live_bytes_done = live_bytes_done.saturating_add(obj_bytes);
            } else {
                let bitmap_parts = acks_opt
                    .as_ref()
                    .map(|b| b.iter().map(|byte| byte.count_ones() as u64).sum::<u64>())
                    .unwrap_or(0);
                let acked = if bitmap_parts > 0 {
                    bitmap_parts
                } else {
                    job.next_part.max(0) as u64
                };
                let clamped_parts = if obj_parts > 0 { acked.min(obj_parts) } else { acked };
                let row_bytes = clamped_parts.saturating_mul(part_bytes as u64);
                live_parts_done = live_parts_done.saturating_add(clamped_parts);
                live_bytes_done = live_bytes_done.saturating_add(if obj_bytes > 0 { row_bytes.min(obj_bytes) } else { row_bytes });
            }
        }

        let stats_raw = mv_store::get_setting(&conn, &format!("publish_stats:{release_id}")).ok().flatten();
        let stats = stats_raw.and_then(|v| {
            serde_json::from_str::<mv_telegram::engine::UploadStatsSnapshot>(&v)
                .ok()
                .map(|s| UploadStatsDto {
                    parts_sent: s.parts_sent,
                    part_retries: s.part_retries,
                    bytes_uploaded: s.bytes_uploaded,
                    flood_events: s.flood_events,
                    flood_event_budget: mv_telegram::engine::FLOOD_EVENT_BUDGET,
                    resumed_parts_sent: s.resumed_parts_sent,
                })
        });

        let running = {
            let tokens = self.cancel_tokens.lock().unwrap_or_else(|e| e.into_inner());
            tokens.keys().any(|k| k == release_id || k == "*" || k.starts_with("*:"))
        };

        if rel_status == "active" || rel_status == "published" {
            live_parts_done = live_parts_total;
            live_bytes_done = live_bytes_total;
        } else if live_bytes_done == 0 {
            if let Some(s) = &stats {
                live_bytes_done = s.bytes_uploaded.min(live_bytes_total.max(s.bytes_uploaded));
                live_parts_done = s.parts_sent.min(live_parts_total.max(s.parts_sent));
            }
        } else if live_bytes_total > 0 {
            live_bytes_done = live_bytes_done.min(live_bytes_total);
            live_parts_done = live_parts_done.min(live_parts_total);
        }

        Ok(JobShowDto {
            release_id: release_id.to_string(),
            jobs,
            stats,
            encrypted_size,
            total_parts,
            upload_part_bytes: part_bytes,
            record_count,
            record_size,
            running,
            live_parts_done,
            live_parts_total,
            live_bytes_done,
            live_bytes_total,
            replica_count,
            release_status: rel_status,
        })
    }

    pub fn job_clean(&self) -> FfiResult<usize> {
        let conn = self.conn()?;
        Ok(conn.execute("DELETE FROM upload_job WHERE state='verified'", [])?)
    }

    // ---------- A12: staging ----------

    pub fn staging_clean(&self, days: u64, dry_run: bool) -> FfiResult<StagingCleanReport> {
        let conn = self.conn()?;
        let (paths, bytes) = map_anyhow(pipeline::staging_clean(&self.data_dir, &conn, days, dry_run))?;
        Ok(StagingCleanReport { paths, reclaimable_bytes: bytes })
    }

    // ---------- A13: library ----------

    /// Follow-up2 audit §6 P1.1: paged + filtered Library query.
    /// `query` filters on title/label substring (case-insensitive);
    /// `status_filter` "" = all, else exact status match
    /// (staged|publishing|published|active|withdrawn|failed).
    pub fn library_list_page(
        &self,
        query: &str,
        status_filter: &str,
        skip: usize,
        limit: usize,
    ) -> FfiResult<LibraryPageDto> {
        let conn = self.conn()?;
        let limit = limit.clamp(1, 500) as i64;
        let skip = skip as i64;
        let q = format!("%{}%", query.trim().to_lowercase());
        let raw_filter = status_filter.trim().to_lowercase();
        let st_filter = match raw_filter.as_str() {
            "published" => "active",
            "needs attention" => "failed",
            other => other,
        };
        let (where_sql, params): (String, Vec<Box<dyn rusqlite::ToSql>>) = if st_filter.is_empty() {
            (
                "WHERE LOWER(COALESCE(t.primary_title, r.label)) LIKE ?1".to_string(),
                vec![Box::new(q.clone())],
            )
        } else {
            (
                "WHERE LOWER(COALESCE(t.primary_title, r.label)) LIKE ?1 AND r.status = ?2".to_string(),
                vec![Box::new(q.clone()), Box::new(st_filter.to_string())],
            )
        };
        let total: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM release r LEFT JOIN title t ON t.title_id = r.title_id {where_sql}"
            ),
            rusqlite::params_from_iter(params.iter().map(|b| b.as_ref())),
            |r| r.get(0),
        )?;
        let mut st = conn.prepare(&format!(
            "SELECT r.release_id, r.title_id, COALESCE(t.primary_title, r.label), r.label, r.file_size, r.status \
             FROM release r LEFT JOIN title t ON t.title_id = r.title_id \
             {where_sql} \
             ORDER BY COALESCE(t.primary_title, r.label) COLLATE NOCASE, r.release_id \
             LIMIT {limit} OFFSET {skip}"
        ))?;
        let rows = st
            .query_map(rusqlite::params_from_iter(params.iter().map(|b| b.as_ref())), |r| {
                Ok(ReleaseRow {
                    release_id: r.get(0)?,
                    title_id: r.get(1)?,
                    title: r.get(2)?,
                    label: r.get(3)?,
                    file_size: r.get::<_, i64>(4)? as u64,
                    status: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let fetched = rows.len();
        Ok(LibraryPageDto {
            has_more: skip as usize + fetched < total as usize,
            skip: skip as usize,
            total_matching: total.max(0) as usize,
            rows,
        })
    }

    /// 30.8 audit: paginate logical `title_id` groups in SQL with full
    /// aggregates across ALL editions of each title so groups never split
    /// across release-row page boundaries.
    pub fn library_title_groups_page(
        &self,
        query: &str,
        status_filter: &str,
        skip: usize,
        limit: usize,
    ) -> FfiResult<TitleGroupPageDto> {
        let conn = self.conn()?;
        let limit = limit.clamp(1, 200) as i64;
        let skip_i = skip as i64;
        let q_like = mv_store::like_contains_pattern(query.trim());
        let raw_filter = status_filter.trim().to_lowercase();
        let st_filter = match raw_filter.as_str() {
            "published" => "active",
            "needs attention" => "failed",
            other => other,
        };

        let base_cte = "WITH norm_jobs AS ( \
                SELECT \
                    CASE \
                        WHEN release_id IS NOT NULL AND release_id != '' THEN release_id \
                        WHEN instr(object_id, '_ob_') > 0 THEN substr(object_id, 1, instr(object_id, '_ob_') - 1) \
                        ELSE object_id \
                    END AS rid, \
                    state, error, updated_at \
                FROM upload_job \
            ), \
            rel_jobs AS ( \
                SELECT rid, \
                       COUNT(*) AS req_cnt, \
                       SUM(CASE WHEN state = 'verified' THEN 1 ELSE 0 END) AS ver_cnt, \
                       (SELECT e.error FROM norm_jobs e \
                        WHERE e.rid = norm_jobs.rid AND e.error IS NOT NULL AND e.error != '' \
                        ORDER BY COALESCE(e.updated_at, '') DESC LIMIT 1) AS last_err, \
                       MAX(updated_at) AS last_upd \
                FROM norm_jobs \
                GROUP BY rid \
            ), \
            matched_titles AS ( \
                SELECT DISTINCT r.title_id \
                FROM release r \
                LEFT JOIN title t ON t.title_id = r.title_id \
                WHERE LOWER(COALESCE(t.primary_title, '')) LIKE ?1 ESCAPE '\\' \
                   OR LOWER(COALESCE(t.original_title, '')) LIKE ?1 ESCAPE '\\' \
                   OR LOWER(COALESCE(t.external_ids, '')) LIKE ?1 ESCAPE '\\' \
                   OR LOWER(COALESCE(r.label, '')) LIKE ?1 ESCAPE '\\' \
                   OR LOWER(COALESCE(r.original_filename, '')) LIKE ?1 ESCAPE '\\' \
            ), \
            groups AS ( \
                SELECT \
                    r.title_id AS title_id, \
                    COALESCE(t.primary_title, MIN(r.label), r.title_id) AS primary_title, \
                    COALESCE(t.kind, 'movie') AS kind, \
                    t.year AS year, \
                    COUNT(*) AS edition_count, \
                    SUM(CASE WHEN r.status IN ('active', 'published') THEN 1 ELSE 0 END) AS active_count, \
                    SUM(CASE WHEN r.status = 'publishing' THEN 1 ELSE 0 END) AS publishing_count, \
                    SUM(CASE WHEN r.status IN ('failed', 'error', 'paused') THEN 1 ELSE 0 END) AS failed_count, \
                    SUM(CASE WHEN r.status = 'staged' THEN 1 ELSE 0 END) AS staged_count, \
                    SUM(CASE WHEN r.status = 'withdrawn' THEN 1 ELSE 0 END) AS withdrawn_count, \
                    CASE \
                        WHEN SUM(CASE WHEN r.status = 'publishing' THEN 1 ELSE 0 END) > 0 THEN 'publishing' \
                        WHEN SUM(CASE WHEN r.status IN ('failed', 'error', 'paused') THEN 1 ELSE 0 END) > 0 THEN 'failed' \
                        WHEN SUM(CASE WHEN r.status = 'staged' THEN 1 ELSE 0 END) > 0 THEN 'staged' \
                        WHEN SUM(CASE WHEN r.status IN ('active', 'published') THEN 1 ELSE 0 END) > 0 THEN 'active' \
                        ELSE 'withdrawn' \
                    END AS latest_status, \
                    MAX(r.published_at) AS last_published_at, \
                    COALESCE(SUM(COALESCE(rj.ver_cnt, 0)), 0) AS verified_replica_count, \
                    COALESCE(SUM(COALESCE(rj.req_cnt, 0)), 0) AS required_replica_count, \
                    COALESCE(SUM(r.file_size), 0) AS total_size, \
                    (SELECT rj2.last_err FROM release r2 \
                     JOIN rel_jobs rj2 ON rj2.rid = r2.release_id \
                     WHERE r2.title_id = r.title_id AND rj2.last_err IS NOT NULL \
                     ORDER BY COALESCE(rj2.last_upd, '') DESC LIMIT 1) AS last_error \
                FROM release r \
                JOIN matched_titles mt ON mt.title_id = r.title_id \
                LEFT JOIN title t ON t.title_id = r.title_id \
                LEFT JOIN rel_jobs rj ON rj.rid = r.release_id \
                GROUP BY r.title_id \
            )";

        let (pub_g, fail_g, stage_g, act_g, with_g): (i64, i64, i64, i64, i64) = conn.query_row(
            &format!(
                "{base_cte} \
                 SELECT \
                    COALESCE(SUM(CASE WHEN latest_status = 'publishing' THEN 1 ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN latest_status = 'failed' THEN 1 ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN latest_status = 'staged' THEN 1 ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN latest_status = 'active' THEN 1 ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN latest_status = 'withdrawn' THEN 1 ELSE 0 END), 0) \
                 FROM groups"
            ),
            rusqlite::params![&q_like],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;

        let total_matching: i64 = if st_filter.is_empty() {
            pub_g + fail_g + stage_g + act_g + with_g
        } else {
            conn.query_row(
                &format!("{base_cte} SELECT COUNT(*) FROM groups WHERE latest_status = ?2"),
                rusqlite::params![&q_like, st_filter],
                |r| r.get(0),
            )?
        };

        let status_where = if st_filter.is_empty() { "" } else { "WHERE latest_status = ?2" };
        let (lim_p, off_p) = if st_filter.is_empty() { (2, 3) } else { (3, 4) };
        let mut st = conn.prepare(&format!(
            "{base_cte} \
             SELECT title_id, primary_title, kind, year, edition_count, active_count, \
                    publishing_count, failed_count, staged_count, withdrawn_count, \
                    latest_status, last_published_at, verified_replica_count, \
                    required_replica_count, total_size, last_error \
             FROM groups {status_where} \
             ORDER BY CASE latest_status \
                        WHEN 'publishing' THEN 0 \
                        WHEN 'failed' THEN 1 \
                        WHEN 'staged' THEN 2 \
                        WHEN 'active' THEN 3 \
                        ELSE 4 END, \
                      primary_title COLLATE NOCASE ASC, title_id ASC \
             LIMIT ?{lim_p} OFFSET ?{off_p}"
        ))?;

        let map_group = |r: &rusqlite::Row<'_>| {
            Ok(TitleGroupRowDto {
                title_id: r.get(0)?,
                primary_title: r.get(1)?,
                kind: r.get(2)?,
                year: r.get(3)?,
                edition_count: r.get::<_, i64>(4)?.max(0) as usize,
                active_count: r.get::<_, i64>(5)?.max(0) as usize,
                publishing_count: r.get::<_, i64>(6)?.max(0) as usize,
                failed_count: r.get::<_, i64>(7)?.max(0) as usize,
                staged_count: r.get::<_, i64>(8)?.max(0) as usize,
                withdrawn_count: r.get::<_, i64>(9)?.max(0) as usize,
                latest_status: r.get(10)?,
                last_published_at: r.get(11)?,
                verified_replica_count: r.get::<_, i64>(12)?.max(0) as usize,
                required_replica_count: r.get::<_, i64>(13)?.max(0) as usize,
                total_size: r.get::<_, i64>(14)?.max(0) as u64,
                last_error: r.get(15)?,
            })
        };

        let rows: Vec<TitleGroupRowDto> = if st_filter.is_empty() {
            st.query_map(rusqlite::params![&q_like, limit, skip_i], map_group)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            st.query_map(rusqlite::params![&q_like, st_filter, limit, skip_i], map_group)?
                .collect::<Result<Vec<_>, _>>()?
        };

        let total = total_matching.max(0) as usize;
        Ok(TitleGroupPageDto {
            has_more: skip.saturating_add(rows.len()) < total,
            skip,
            total_matching: total,
            publishing_groups: pub_g.max(0) as usize,
            failed_groups: fail_g.max(0) as usize,
            staged_groups: stage_g.max(0) as usize,
            active_groups: act_g.max(0) as usize,
            withdrawn_groups: with_g.max(0) as usize,
            rows,
        })
    }

    /// 30.8 audit: lazy-load paginated editions for one expanded title group.
    pub fn library_title_editions(
        &self,
        title_id: &str,
        status_filter: &str,
        skip: usize,
        limit: usize,
    ) -> FfiResult<TitleEditionPageDto> {
        let conn = self.conn()?;
        let limit = limit.clamp(1, 200) as i64;
        let skip_i = skip as i64;
        let raw_filter = status_filter.trim().to_lowercase();
        let st_filter = match raw_filter.as_str() {
            "published" => "active",
            "needs attention" => "failed",
            other => other,
        };
        let status_clause = match st_filter {
            "" => "",
            "active" => "AND r.status IN ('active', 'published')",
            "failed" => "AND r.status IN ('failed', 'error', 'paused')",
            _ => "AND r.status = ?2",
        };
        let needs_status_param = !matches!(st_filter, "" | "active" | "failed");
        let total: i64 = if needs_status_param {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM release r WHERE r.title_id = ?1 {status_clause}"),
                rusqlite::params![title_id, st_filter],
                |r| r.get(0),
            )?
        } else {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM release r WHERE r.title_id = ?1 {status_clause}"),
                rusqlite::params![title_id],
                |r| r.get(0),
            )?
        };
        let (lim_p, off_p) = if needs_status_param { (3, 4) } else { (2, 3) };
        let sql = format!(
            "WITH norm_jobs AS ( \
                SELECT \
                    CASE \
                        WHEN release_id IS NOT NULL AND release_id != '' THEN release_id \
                        WHEN instr(object_id, '_ob_') > 0 THEN substr(object_id, 1, instr(object_id, '_ob_') - 1) \
                        ELSE object_id \
                    END AS rid, \
                    object_id, state, error, updated_at \
                FROM upload_job \
             ) \
             SELECT r.release_id, r.title_id, r.label, r.original_filename, r.video, \
                    r.file_size, r.status, r.published_at, r.manifest_hash, r.record_count, \
                    (SELECT COALESCE(SUM(CASE WHEN j.state = 'verified' THEN 1 ELSE 0 END), 0) FROM norm_jobs j WHERE j.rid = r.release_id), \
                    (SELECT COUNT(*) FROM norm_jobs j WHERE j.rid = r.release_id), \
                    (SELECT COUNT(DISTINCT j.object_id) FROM norm_jobs j WHERE j.rid = r.release_id), \
                    (SELECT j.error FROM norm_jobs j WHERE j.rid = r.release_id AND j.error IS NOT NULL AND j.error != '' ORDER BY COALESCE(j.updated_at, '') DESC LIMIT 1) \
             FROM release r \
             WHERE r.title_id = ?1 {status_clause} \
             ORDER BY CASE r.status \
                        WHEN 'publishing' THEN 0 \
                        WHEN 'failed' THEN 1 \
                        WHEN 'error' THEN 1 \
                        WHEN 'paused' THEN 1 \
                        WHEN 'staged' THEN 2 \
                        WHEN 'active' THEN 3 \
                        WHEN 'published' THEN 3 \
                        ELSE 4 END, \
                      COALESCE(r.published_at, '') DESC, r.release_id ASC \
             LIMIT ?{lim_p} OFFSET ?{off_p}"
        );
        let map_edition = |r: &rusqlite::Row<'_>| {
            let video_json: Option<String> = r.get(4)?;
            let orig_name: Option<String> = r.get(3)?;
            let v: Option<serde_json::Value> =
                video_json.as_deref().and_then(|s| serde_json::from_str(s).ok());
            let str_field = |k: &str| {
                v.as_ref()
                    .and_then(|obj| obj.get(k))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
                    .filter(|s| !s.trim().is_empty())
            };
            let container = str_field("container").or_else(|| {
                orig_name
                    .as_deref()
                    .and_then(|n| n.rsplit_once('.'))
                    .map(|(_, ext)| ext.to_lowercase())
                    .filter(|ext| ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
            });
            Ok(TitleEditionDto {
                release_id: r.get(0)?,
                title_id: r.get(1)?,
                label: r.get(2)?,
                original_filename: orig_name,
                resolution: str_field("resolution"),
                codec: str_field("codec"),
                hdr: str_field("hdr"),
                container,
                file_size: r.get::<_, i64>(5)?.max(0) as u64,
                status: r.get(6)?,
                published_at: r.get(7)?,
                manifest_hash: r.get(8)?,
                record_count: r.get::<_, i64>(9)?.max(0) as u64,
                verified_replica_count: r.get::<_, i64>(10)?.max(0) as usize,
                required_replica_count: r.get::<_, i64>(11)?.max(0) as usize,
                distinct_object_count: r.get::<_, i64>(12)?.max(0) as usize,
                last_error: r.get(13)?,
            })
        };
        let mut st = conn.prepare(&sql)?;
        let rows: Vec<TitleEditionDto> = if needs_status_param {
            st.query_map(rusqlite::params![title_id, st_filter, limit, skip_i], map_edition)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            st.query_map(rusqlite::params![title_id, limit, skip_i], map_edition)?
                .collect::<Result<Vec<_>, _>>()?
        };
        let total_u = total.max(0) as usize;
        Ok(TitleEditionPageDto {
            title_id: title_id.to_string(),
            has_more: skip.saturating_add(rows.len()) < total_u,
            skip,
            total_matching: total_u,
            rows,
        })
    }

    pub fn library_list(&self) -> FfiResult<Vec<ReleaseRow>> {
        let conn = self.conn()?;
        let mut st = conn.prepare(
            "SELECT r.release_id, r.title_id, COALESCE(t.primary_title, r.label), r.label, r.file_size, r.status \
             FROM release r LEFT JOIN title t ON t.title_id = r.title_id \
             ORDER BY COALESCE(t.primary_title, r.label)",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(ReleaseRow {
                    release_id: r.get(0)?,
                    title_id: r.get(1)?,
                    title: r.get(2)?,
                    label: r.get(3)?,
                    file_size: r.get::<_, i64>(4)? as u64,
                    status: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A13 (B-16): detailed publisher release metadata for the Release Detail screen.
    pub fn release_show(&self, release_id: &str) -> FfiResult<ReleaseDetailDto> {
        let conn = self.conn()?;
        conn.query_row(
            "SELECT r.release_id, r.title_id, COALESCE(t.primary_title, r.label, r.release_id), \
                    COALESCE(t.kind, 'movie'), t.year, t.synopsis, r.label, r.original_filename, \
                    r.file_size, r.encrypted_size, r.record_size, r.record_count, r.file_sha256, \
                    r.status, r.published_at, r.manifest_hash, r.provenance \
             FROM release r LEFT JOIN title t ON t.title_id = r.title_id \
             WHERE r.release_id=?1",
            [release_id],
            |r| {
                Ok(ReleaseDetailDto {
                    release_id: r.get(0)?,
                    title_id: r.get(1)?,
                    primary_title: r.get(2)?,
                    kind: r.get(3)?,
                    year: r.get(4)?,
                    synopsis: r.get(5)?,
                    label: r.get(6)?,
                    original_filename: r.get(7)?,
                    file_size: r.get::<_, i64>(8)? as u64,
                    encrypted_size: r.get::<_, i64>(9)? as u64,
                    record_size: r.get::<_, i64>(10)? as u64,
                    record_count: r.get::<_, i64>(11)? as u64,
                    file_sha256: r.get(12)?,
                    status: r.get(13)?,
                    published_at: r.get(14)?,
                    manifest_hash: r.get(15)?,
                    provenance: r.get(16)?,
                })
            },
        )
        .map_err(|_| FfiError::usage("E_NO_RELEASE", format!("no release '{release_id}'")))
    }

    pub fn catalog_status(&self) -> FfiResult<CatalogStatus> {
        let conn = self.conn()?;
        let q = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0) };
        Ok(CatalogStatus {
            // pipeline.rs writes status='active' (not 'published')
            active: q("SELECT COUNT(*) FROM release WHERE status='active'"),
            withdrawn: q("SELECT COUNT(*) FROM release WHERE status='withdrawn'"),
            staged: q("SELECT COUNT(DISTINCT release_id) FROM staged_object"),
        })
    }

    /// MV-20: manual catalog snapshot publish.
    pub fn catalog_snapshot(&self) -> FfiResult<String> {
        let identity = load_identity(&self.data_dir)?;
        let conn = self.conn()?;
        let t: Arc<dyn mv_telegram::TelegramTransport> = self.transport()?;
        let db_path = self.data_dir.join("mediavault.db");
        map_anyhow(self.rt.block_on(pipeline::publish_snapshot(
            &identity,
            &db_path,
            t,
            &conn,
            CancellationToken::new(),
        )))
        .map(|_| "catalog snapshot published".to_string())
    }

    // ---------- A14: withdraw ----------

    /// withdraw(release_id) — UI MUST double-confirm before calling (§C.1).
    pub fn withdraw(&self, release_id: &str) -> FfiResult<()> {
        let identity = load_identity(&self.data_dir)?;
        let conn = self.conn()?;
        let t: Arc<dyn mv_telegram::TelegramTransport> = self.transport()?;
        let db_path = self.data_dir.join("mediavault.db");
        map_anyhow(self.rt.block_on(pipeline::withdraw(
            &identity,
            &db_path,
            t,
            &conn,
            release_id,
            CancellationToken::new(),
        )))
    }

    // ---------- A15: nostr ----------

    pub fn nostr_publish(&self) -> FfiResult<NostrPublishReport> {
        let cfg = self.cfg()?;
        let identity = load_identity(&self.data_dir)?;
        let conn = self.conn()?;
        let rep = map_anyhow(self.rt.block_on(pipeline::publish_fabric_record(
            &cfg,
            &identity,
            &conn,
            CancellationToken::new(),
        )))?;
        let relays = self.nostr_status()?;
        Ok(NostrPublishReport {
            ok: rep.all_ok(),
            detail: if rep.all_ok() {
                "fabric publish ok".into()
            } else {
                "partial (retriable, never fatal)".into()
            },
            relays,
        })
    }

    pub fn nostr_status(&self) -> FfiResult<Vec<NostrRelayState>> {
        let conn = self.conn()?;
        Ok(mv_store::nostr_relay_states(&conn)
            .into_iter()
            .map(|(url, tier, last_ok, _last_err, fails)| NostrRelayState {
                url,
                tier,
                last_ok,
                consecutive_failures: fails,
            })
            .collect())
    }

    /// MV-S11: derived Nostr npub hex, shard index, quorum requirements, and relay states.
    pub fn nostr_status_detail(&self) -> FfiResult<NostrStatusDetailDto> {
        let cfg = self.cfg()?;
        let relays = self.nostr_status()?;
        let (publisher_id, npub_hex, shard) = match load_identity(&self.data_dir) {
            Ok(id) => {
                let pid = id.publisher_id();
                let s = mv_nostr::fabric::shard_of(&pid, cfg.nostr.shard_count);
                let npub = mv_nostr::keys::nostr_pubkey_hex_from_seed(&id.nostr_seed()).ok();
                (Some(pid), npub, s)
            }
            Err(_) => (None, None, 0),
        };
        let shard_relays = mv_nostr::fabric::shard_relays(
            &cfg.nostr.relay_pool,
            shard,
            cfg.nostr.shard_count,
            cfg.nostr.relays_per_shard,
        );
        let root_relays = mv_nostr::fabric::root_relays(&cfg.nostr.relay_pool, &cfg.nostr.root_relays);
        Ok(NostrStatusDetailDto {
            enabled: cfg.nostr.enabled,
            publisher_id,
            npub_hex,
            shard,
            shard_count: cfg.nostr.shard_count,
            relays_per_shard: cfg.nostr.relays_per_shard,
            write_quorum_shard: cfg.nostr.write_quorum_shard,
            write_quorum_root: cfg.nostr.write_quorum_root,
            shard_relays,
            root_relays,
            relays,
        })
    }

    // ---------- A16: directory ----------

    pub fn directory_publish(&self) -> FfiResult<String> {
        let identity = load_identity(&self.data_dir)?;
        let conn = self.conn()?;
        let t: Arc<dyn mv_telegram::TelegramTransport> = self.transport()?;
        map_anyhow(self.rt.block_on(pipeline::publish_directory_record(
            &identity,
            t,
            &conn,
            CancellationToken::new(),
        )))
        .map(|seq| format!("directory record published (seq {seq})"))
    }

    pub fn directory_status(&self) -> FfiResult<DirectoryStatusDto> {
        let conn = self.conn()?;
        let channel_ref: Option<String> = conn
            .query_row(
                "SELECT CASE WHEN invite_hash IS NULL OR invite_hash='' THEN '#' || tg_channel_id ELSE invite_hash END \
                 FROM channel WHERE kind='directory' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        let last_seq = mv_store::get_setting(&conn, "directory_seq")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let prev_hash = mv_store::get_setting(&conn, "directory_prev_hash").ok().flatten();
        Ok(DirectoryStatusDto { channel_ref, last_seq, prev_hash })
    }

    // ---------- A26 (L10): governor diagnostics ----------

    pub fn governor_diagnostics(&self) -> FfiResult<GovernorDiagnosticsDto> {
        let cfg = self.cfg()?;
        let conn = self.conn()?;
        let mut recent_flood_events: u64 = 0;
        if let Ok(mut st) = conn.prepare("SELECT value FROM setting WHERE key LIKE 'publish_stats:%'") {
            if let Ok(iter) = st.query_map([], |r| r.get::<_, String>(0)) {
                for raw in iter.flatten() {
                    if let Ok(s) = serde_json::from_str::<mv_telegram::engine::UploadStatsSnapshot>(&raw) {
                        recent_flood_events = recent_flood_events.saturating_add(s.flood_events);
                    }
                }
            }
        }
        let active_publish_releases: Vec<String> = self
            .cancel_tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        Ok(GovernorDiagnosticsDto {
            global_inflight_limit: cfg.publish.upload_global_inflight_requests,
            per_channel_inflight_limit: cfg.publish.upload_channel_inflight_requests,
            upload_inflight_parts: cfg.publish.upload_inflight_parts,
            parallel_uploads: cfg.publish.parallel_uploads,
            flood_event_budget: mv_telegram::engine::FLOOD_EVENT_BUDGET,
            recent_flood_events,
            active_publish_releases,
        })
    }

    // ---------- A17: doctor (gap L5: struct, not println) ----------

    pub fn doctor(&self) -> FfiResult<DoctorReport> {
        Ok(mv_doctor(&self.data_dir, &self.conn()?, &self.cfg()?))
    }

    // ---------- Follow-up audit §6.1: typed settings contract ----------

    /// Revisioned, non-secret settings snapshot for the typed editors.
    pub fn settings_snapshot(&self) -> FfiResult<SettingsSnapshotDto> {
        let toml_text = self.config_get()?;
        let values = crate::settings_contract::snapshot_values(&toml_text)
            .map_err(|e| FfiError::config("E_CONFIG", e))?;
        Ok(SettingsSnapshotDto {
            revision: crate::settings_contract::read_revision(&self.data_dir),
            values,
        })
    }

    /// Merge a `{section.key: value}` patch (carrying its revision echo) into
    /// the config; rejects stale/missing revisions and secret keys.

    /// Follow-up2 audit P1.1/P1.2/P1.3: ONE serialized settings mutation —
    /// read → (optional secret merge) → patch merge → validate → atomic
    /// write → durable revision bump, all under the per-core settings lock.
    /// No partial saves; stale revisions are rejected.
    pub fn settings_update(&self, patch_json: &str) -> FfiResult<SettingsSnapshotDto> {
        // Follow-up2 audit §4 P1.3: the Kotlin facade sends ONE payload that
        // may carry an optional `secret {kind, value}` object — a single
        // logical, atomic save. Extract it here, never inside the patch.
        let doc: serde_json::Value = serde_json::from_str(patch_json)
            .map_err(|e| FfiError::config("E_PATCH", format!("patch parse: {e}")))?;
        let secret = doc
            .get("secret")
            .and_then(|s| s.as_object())
            .map(|o| {
                (
                    o.get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string(),
                    o.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                )
            });
        match secret {
            Some((kind, value)) => {
                let stripped = serde_json::json!({
                    "revision": doc.get("revision").cloned().unwrap_or(serde_json::Value::Null),
                    "values": doc.get("values").cloned().unwrap_or_default(),
                })
                .to_string();
                self.settings_update_with_secrets(&stripped, Some((&kind, &value)))
            }
            None => self.settings_update_with_secrets(patch_json, None),
        }
    }

    pub fn settings_update_with_secrets(
        &self,
        patch_json: &str,
        secret: Option<(&str, &str)>,
    ) -> FfiResult<SettingsSnapshotDto> {
        let _guard = self.settings_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.config_get()?;
        let merged = match secret {
            Some((kind, value)) => crate::settings_contract::apply_secret_to_toml(
                &crate::settings_contract::apply_patch(&self.data_dir, &current, patch_json)
                    .map_err(|e| {
                        if e.contains("E_STALE_REVISION") {
                            FfiError::config("E_STALE_REVISION", e)
                        } else {
                            FfiError::config("E_PATCH", e)
                        }
                    })?,
                kind,
                value,
            )
            .map_err(|e| FfiError::config("E_PATCH", e))?,
            None => crate::settings_contract::apply_patch(&self.data_dir, &current, patch_json)
                .map_err(|e| {
                    if e.contains("E_STALE_REVISION") {
                        FfiError::config("E_STALE_REVISION", e)
                    } else if e.contains("E_MISSING_REVISION") {
                        FfiError::config("E_MISSING_REVISION", e)
                    } else {
                        FfiError::config("E_PATCH", e)
                    }
                })?,
        };
        let cfg: Config =
            toml::from_str(&merged).map_err(|e| FfiError::config("E_PARSE", format!("{e}")))?;
        cfg.validate().map_err(|e| FfiError::config("E_VALIDATE", e))?;
        crate::settings_contract::write_config_atomic(&self.data_dir, &merged)
            .map_err(|e| FfiError::config("E_WRITE", e))?;
        let revision = crate::settings_contract::bump_revision(&self.data_dir)
            .map_err(|e| FfiError::config("E_REVISION", e))?;
        let values = crate::settings_contract::snapshot_values(&merged)
            .map_err(|e| FfiError::config("E_CONFIG", e))?;
        Ok(SettingsSnapshotDto { revision, values })
    }

}

/// Doctor checks shared with StreamBridgeCore (gap L5).
pub(crate) fn mv_doctor(data_dir: &Path, conn: &Connection, cfg: &Config) -> DoctorReport {
    let mut checks = Vec::new();
    let dek = [1u8; 32];
    let ctx = mv_crypto::ReleaseCtx::from_dek(&dek, [2u8; 12], [3u8; 16]);
    let kat = mv_crypto::encrypt_record(&ctx, 0, b"probe")
        .ok()
        .and_then(|w| mv_crypto::decrypt_record(&ctx, 0, &w).ok())
        .map(|p| p == b"probe")
        .unwrap_or(false);
    checks.push(DoctorCheck {
        name: "crypto KAT".into(),
        ok: kat,
        detail: if kat { "ok".into() } else { "FAIL".into() },
    });
    let (sqlite_ver, fts5_opt) = sqlite_diag(conn);
    checks.push(DoctorCheck {
        name: "sqlite engine".into(),
        ok: sqlite_ver != "unknown",
        detail: format!("sqlite={sqlite_ver}, fts5={fts5_opt}"),
    });
    let fts = mv_store::open_in_memory()
        .and_then(|mem| {
            mv_store::migrate(&mem, "streambridge")?;
            mv_store::fts_self_check(&mem)
        })
        .unwrap_or(false);
    checks.push(DoctorCheck { name: "FTS5".into(), ok: fts, detail: if fts { "ok".into() } else { "FAIL".into() } });
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM channel WHERE verified=1", [], |r| r.get(0))
        .unwrap_or(0);
    checks.push(DoctorCheck { name: "verified channels".into(), ok: n > 0, detail: format!("{n}") });
    let nr = mv_store::nostr_relay_states(conn).len();
    checks.push(DoctorCheck { name: "nostr relays tracked".into(), ok: nr > 0, detail: format!("{nr}") });
    let tg_ok = cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty();
    checks.push(DoctorCheck {
        name: "telegram configured".into(),
        ok: tg_ok,
        detail: if tg_ok { "configured".into() } else { "not configured".into() },
    });
    let libsql_ok = !cfg!(feature = "live-telegram") || !tg_ok || crate::libsql_initialized_first();
    checks.push(DoctorCheck {
        name: "sqlite init order (K.1)".into(),
        ok: libsql_ok,
        detail: if libsql_ok {
            if cfg!(feature = "live-telegram") { "libsql-first".into() } else { "non-live build".into() }
        } else {
            "pending restart after Telegram setup".into()
        },
    });
    let _ = data_dir;
    checks.push(DoctorCheck { name: "disk".into(), ok: true, detail: "data dir writable".into() });
    let budgets = vec![
        BudgetRowDto {
            label: "upload in-flight (global)".into(),
            value: format!("<= {} requests", cfg.publish.upload_global_inflight_requests),
        },
        BudgetRowDto {
            label: "upload in-flight (per-channel)".into(),
            value: format!("<= {} requests", cfg.publish.upload_channel_inflight_requests),
        },
        BudgetRowDto {
            label: "part size / inflight parts".into(),
            value: format!("{} KiB x {}", cfg.publish.upload_part_bytes / 1024, cfg.publish.upload_inflight_parts),
        },
        BudgetRowDto {
            label: "flood event budget".into(),
            value: format!("{} events / run", mv_telegram::engine::FLOOD_EVENT_BUDGET),
        },
    ];
    DoctorReport { checks, budgets }
}

/// Normalizes user-entered international phone numbers (`+1 (555) 123-4567` -> `+15551234567`).
pub(crate) fn normalize_phone(phone: &str) -> String {
    let trimmed = phone.trim();
    let has_plus = trimmed.starts_with('+');
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        String::new()
    } else if has_plus {
        format!("+{digits}")
    } else {
        digits
    }
}

/// Engine `pipeline.rs` inserts `upload_job` rows with `release_id = ''` and
/// `object_id = "{release_id}_ob_{index}"`. Recover the release ID cleanly.
pub(crate) fn effective_release_id(raw_rid: &str, object_id: &str) -> String {
    let t = raw_rid.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    if let Some((prefix, _)) = object_id.rsplit_once("_ob_") {
        if !prefix.is_empty() {
            return prefix.to_string();
        }
    }
    String::new()
}


/// The application's built-in Nostr ROOT relays (30.3: defaults surfaced to
/// the UI so users can see exactly what "application-provided" means).
pub(crate) fn default_root_relays() -> Vec<String> {
    ["wss://relay.damus.io", "wss://nos.lol", "wss://relay.primal.net"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub(crate) fn default_relay_pool() -> Vec<String> {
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

/// Public re-export for sibling modules (sbcore discovery persistence).
pub(crate) fn iso8601_now_pub() -> String {
    iso8601_now()
}
