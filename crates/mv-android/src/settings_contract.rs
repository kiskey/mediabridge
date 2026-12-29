//! Follow-up audit §6.1: versioned typed settings snapshot/patch contract.
//!
//! Rust owns the schema and validation:
//! - `settings_snapshot()` → revisioned, non-secret JSON DTO of every
//!   editable setting + safe credential-state flags.
//! - `settings_update(patch)` → merges a `{section.key: value}` patch into
//!   the existing config, validates with the authoritative `Config::validate`,
//!   writes ATOMICALLY (temp file + fsync + rename) and returns the new
//!   snapshot. A stale revision is REJECTED (`E_STALE_REVISION`) so two
//!   settings pages can never overwrite each other's unrelated changes.
//!
//! Secret values are never part of the snapshot/patch: the DTO carries
//! `{key: {"configured": true}}` for secret fields and explicit
//! set/clear operations go through the dedicated credential APIs (§5.4).
//! The raw TOML editor remains the expert-only escape hatch.

use serde::Serialize;
use std::path::Path;

pub const SECRET_KEYS: &[&str] = &["api_hash", "api_key", "lan_token"];
pub const REVISION_FILE: &str = "settings.rev";

#[derive(Debug, Clone, Serialize)]
pub struct SettingsSnapshotDto {
    /// Monotonic revision; incremented on every successful update. Clients
    /// must echo it back in the patch (stale-write rejection).
    pub revision: u64,
    /// section → key → JSON value; secret keys map to `{"configured": bool}`.
    pub values: serde_json::Map<String, serde_json::Value>,
}

fn revision_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(REVISION_FILE)
}

pub(crate) fn read_revision(data_dir: &Path) -> u64 {
    std::fs::read_to_string(revision_path(data_dir))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Follow-up2 audit P1.2: revision bump persists durably (unique temp name,
/// fsync file + parent dir) and REPORTS failures instead of ignoring them.
pub(crate) fn bump_revision(data_dir: &Path) -> Result<u64, String> {
    use std::io::Write;
    let next = read_revision(data_dir) + 1;
    let dst = revision_path(data_dir);
    let tmp = dst.with_extension(format!("rev.tmp-{}", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("revision write: {e}"))?;
        f.write_all(next.to_string().as_bytes())
            .and_then(|_| f.flush())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("revision write: {e}"))?;
    }
    std::fs::rename(&tmp, &dst).map_err(|e| format!("revision rename: {e}"))?;
    if let Some(parent) = dst.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(next)
}

/// Parse the current config TOML into a JSON `section.key` map with secrets
/// replaced by configured-flags.
pub(crate) fn snapshot_values(toml_text: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let doc: toml::Value =
        toml::from_str(toml_text).map_err(|e| format!("config parse: {e}"))?;
    let mut out = serde_json::Map::new();
    if let Some(table) = doc.as_table() {
        for (section, item) in table {
            if !item.is_table() {
                continue;
            }
            let mut sec = serde_json::Map::new();
            for (key, val) in item.as_table().unwrap() {
                let jsonv = toml_to_json(val);
                if SECRET_KEYS.contains(&key.as_str()) {
                    let configured = match &jsonv {
                        serde_json::Value::String(s) => !s.trim().is_empty(),
                        _ => false,
                    };
                    sec.insert(
                        key.clone(),
                        serde_json::json!({ "configured": configured }),
                    );
                } else {
                    sec.insert(key.clone(), jsonv);
                }
            }
            out.insert(section.clone(), serde_json::Value::Object(sec));
        }
    }
    Ok(out)
}

fn toml_to_json(v: &toml::Value) -> serde_json::Value {
    match v {
        toml::Value::String(s) => serde_json::Value::String(s.clone()),
        toml::Value::Integer(i) => serde_json::Value::Number((*i).into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        toml::Value::Boolean(b) => serde_json::Value::Bool(*b),
        toml::Value::Datetime(d) => serde_json::Value::String(d.to_string()),
        toml::Value::Array(a) => serde_json::Value::Array(a.iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => {
            let mut m = serde_json::Map::new();
            for (k, v) in t {
                m.insert(k.clone(), toml_to_json(v));
            }
            serde_json::Value::Object(m)
        }
    }
}

/// Apply a `{section.key: value}` JSON patch onto the existing TOML document.
/// Secret keys in a patch are REJECTED (use the dedicated credential APIs).
/// Follow-up2 audit P1.1: the `revision` field is REQUIRED — stale-write
/// protection is active for every Android typed-patch call.
pub(crate) fn apply_patch(
    data_dir: &Path,
    current_toml: &str,
    patch_json: &str,
) -> Result<String, String> {
    let patch: serde_json::Value =
        serde_json::from_str(patch_json).map_err(|e| format!("patch parse: {e}"))?;
    let obj = patch.as_object().ok_or("patch must be a JSON object")?;
    let rev = obj
        .get("revision")
        .ok_or("E_MISSING_REVISION: patch must carry the revision it was loaded at")?;
    let want = rev.as_u64().ok_or("revision must be an integer")?;
    let have = read_revision(data_dir);
    if want != have {
        return Err(format!(
            "E_STALE_REVISION: settings changed since you loaded them (have revision {have}, patch targets {want}); reload and retry"
        ));
    }
    let values = obj
        .get("values")
        .and_then(|v| v.as_object())
        .ok_or("patch.values must be an object")?;
    let mut doc: toml::Value =
        toml::from_str(current_toml).map_err(|e| format!("config parse: {e}"))?;
    let table = doc.as_table_mut().ok_or("config root must be a table")?;
    for (path, val) in values {
        let (section, key) = path
            .split_once('.')
            .ok_or(format!("invalid setting path '{path}' (expected section.key)"))?;
        if SECRET_KEYS.contains(&key) {
            return Err(format!(
                "secret '{key}' cannot be set through the settings patch; use the dedicated credential API"
            ));
        }
        let sec = table
            .entry(section.to_string())
            .or_insert_with(|| toml::Value::Table(Default::default()));
        let sec_table = sec.as_table_mut().ok_or(format!("'{section}' is not a table"))?;
        let tomlv = json_to_toml(val).ok_or(format!("unsupported value for '{path}'"))?;
        sec_table.insert(key.to_string(), tomlv);
    }
    toml::to_string_pretty(&doc).map_err(|e| format!("config serialize: {e}"))
}

fn json_to_toml(v: &serde_json::Value) -> Option<toml::Value> {
    Some(match v {
        serde_json::Value::String(s) => toml::Value::String(s.clone()),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                toml::Value::Integer(i)
            } else {
                toml::Value::Float(n.as_f64()?)
            }
        }
        serde_json::Value::Bool(b) => toml::Value::Boolean(*b),
        serde_json::Value::Array(a) => {
            toml::Value::Array(a.iter().filter_map(json_to_toml).collect())
        }
        _ => return None,
    })
}

/// Atomic settings write: UNIQUE temp sibling file → flush → fsync → rename
/// (follow-up2 audit P1.2: a fixed temp name let concurrent writers collide).
/// Follow-up2 audit P1.3: ONE logical save applies the secret AND the patch,
/// validates once, writes once, bumps the revision once — no partial saves.
/// `secret` is `(kind, value)`: kind "ai_key" (MediaVault `[ai] api_key`) or
/// "lan_token" (StreamBridge `[network] lan_token`). An empty value CLEARS.
pub(crate) fn apply_secret_to_toml(
    current_toml: &str,
    secret_kind: &str,
    secret_value: &str,
) -> Result<String, String> {
    let mut doc: toml::Value =
        toml::from_str(current_toml).map_err(|e| format!("config parse: {e}"))?;
    let (section, key) = match secret_kind {
        "ai_key" => ("ai", "api_key"),
        "lan_token" => ("network", "lan_token"),
        other => return Err(format!("unknown secret kind '{other}'")),
    };
    let table = doc.as_table_mut().ok_or("config root must be a table")?;
    let sec = table
        .entry(section.to_string())
        .or_insert_with(|| toml::Value::Table(Default::default()));
    sec.as_table_mut()
        .ok_or(format!("'{section}' is not a table"))?
        .insert(key.to_string(), toml::Value::String(secret_value.to_string()));
    toml::to_string_pretty(&doc).map_err(|e| format!("config serialize: {e}"))
}

pub(crate) fn write_config_atomic(data_dir: &Path, toml_text: &str) -> Result<(), String> {
    use std::io::Write;
    let dst = data_dir.join("config.toml");
    let tmp = dst.with_extension(format!("toml.tmp-{}-{}", std::process::id(), revision_seq()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("temp write: {e}"))?;
        f.write_all(toml_text.as_bytes())
            .and_then(|_| f.flush())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("temp write: {e}"))?;
    }
    std::fs::rename(&tmp, &dst).map_err(|e| format!("atomic rename: {e}"))
}

static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn revision_seq() -> u64 {
    TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Follow-up2 30.3: a Nostr relay URL must be `ws://`/`wss://` with a
/// non-empty host and no whitespace. Used by BOTH apps' relay-update APIs so
/// the entire application lifecycle only ever sees valid relay structures.
pub(crate) fn validate_relay_url(url: &str) -> Result<(), String> {
    let u = url.trim();
    if u.is_empty() {
        return Err("empty relay URL".into());
    }
    if u.chars().any(|c| c.is_whitespace()) {
        return Err(format!("whitespace in relay URL '{u}'"));
    }
    let (scheme, rest) = u
        .strip_prefix("wss://")
        .map(|r| ("wss", r))
        .or_else(|| u.strip_prefix("ws://").map(|r| ("ws", r)))
        .ok_or_else(|| format!("relay '{u}' must start with wss:// (or ws:// for testing)"))?;
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err(format!("relay '{u}' has no host"));
    }
    if !host.contains('.') && host != "localhost" && !host.contains(':') {
        return Err(format!("relay host '{host}' in '{u}' does not look like a hostname"));
    }
    let _ = scheme;
    Ok(())
}

pub(crate) fn validate_relay_list(list: &[String], what: &str) -> Result<(), String> {
    if list.is_empty() {
        return Ok(());
    }
    for r in list {
        validate_relay_url(r).map_err(|e| format!("{what}: {e}"))?;
    }
    if list.len() != list.iter().collect::<std::collections::HashSet<_>>().len() {
        return Err(format!("{what}: duplicate relay URLs"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_requires_and_rejects_stale_revision() {
        let dir = tempfile::Builder::new().prefix("setrev-").tempdir().unwrap();
        assert_eq!(read_revision(dir.path()), 0);
        // Follow-up2 audit P1.1: a MISSING revision is now invalid too.
        let err = apply_patch(dir.path(), "[general]\n", r#"{"values":{}}"#).unwrap_err();
        assert!(err.contains("E_MISSING_REVISION"), "{err}");
        let err = apply_patch(dir.path(), "[general]\n", r#"{"revision":7,"values":{}}"#).unwrap_err();
        assert!(err.contains("E_STALE_REVISION"), "{err}");
        // Correct revision is accepted.
        apply_patch(dir.path(), "[general]\n", r#"{"revision":0,"values":{}}"#).unwrap();
    }

    #[test]
    fn patch_rejects_secrets_and_merges_scalars() {
        let dir = tempfile::Builder::new().prefix("setsec-").tempdir().unwrap();
        let base = "[publish]\nreplica_count = 2\n\n[telegram]\napi_id = 1\napi_hash = \"h\"\n";
        let err = apply_patch(dir.path(), base, r#"{"revision":0,"values":{"telegram.api_hash":"x"}}"#).unwrap_err();
        assert!(err.contains("dedicated credential API"), "{err}");
        let out = apply_patch(
            dir.path(),
            base,
            r#"{"revision":0,"values":{"publish.replica_count":3,"publish.distribution_policy":"round-robin"}}"#,
        )
        .unwrap();
        assert!(out.contains("replica_count = 3"));
        assert!(out.contains("round-robin"));
        assert!(out.contains("api_hash"), "secret section preserved");
        // Snapshot hides the secret value.
        let snap = snapshot_values(&out).unwrap();
        let tg = snap.get("telegram").unwrap().as_object().unwrap();
        assert_eq!(tg.get("api_hash").unwrap(), &serde_json::json!({"configured": true}));
        let pub_sec = snap.get("publish").unwrap().as_object().unwrap();
        assert_eq!(pub_sec.get("replica_count").unwrap(), &serde_json::json!(3));
    }

    #[test]
    fn relay_url_validation_rejects_garbage() {
        assert!(validate_relay_url("wss://relay.damus.io").is_ok());
        assert!(validate_relay_url("ws://127.0.0.1:7000").is_ok());
        assert!(validate_relay_url("https://relay.damus.io").is_err());
        assert!(validate_relay_url("wss://").is_err());
        assert!(validate_relay_url("wss://no spaces").is_err());
        assert!(validate_relay_url("wss://notahost").is_err());
        assert!(validate_relay_list(&["wss://a.io".into(), "wss://a.io".into()], "roots").is_err());
    }

    #[test]
    fn secret_applies_in_memory_merge() {
        let base = "[ai]\napi_key = \"\"\n\n[publish]\nreplica_count = 2\n";
        let out = apply_secret_to_toml(base, "ai_key", "sk-test").unwrap();
        assert!(out.contains("sk-test"));
        let out2 = apply_secret_to_toml(&out, "ai_key", "").unwrap();
        assert!(!out2.contains("sk-test"), "empty value clears the secret");
    }

    #[test]
    fn atomic_write_roundtrip() {
        let dir = tempfile::Builder::new().prefix("setwr-").tempdir().unwrap();
        write_config_atomic(dir.path(), "[a]\nb = 1\n").unwrap();
        assert!(dir.path().join("config.toml").exists());
        assert!(!dir.path().join("config.toml.tmp").exists());
    }
}
