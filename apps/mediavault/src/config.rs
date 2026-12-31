
//! mediavault configuration (SRD Appendix A.1). Unknown keys are startup
//! errors with the offending key name (typo detection, A.3).
/// Authoritative default config (SRD Appendix A) — shared by the CLI
/// `init` and the mv-android FFI crate (D10: config.rs defaults rule).
pub const DEFAULT_CONFIG: &str = r#"# mediavault configuration (SRD Appendix A.1)
[general]
data_dir = "."

[telegram]
api_id = 0            # from my.telegram.org (never bundled)
api_hash = ""
session_file = "session"

[publish]
record_size_mib = 1
object_target_bytes = 1800000000
distribution_policy = "spread"
replica_count = 2
upload_part_bytes = 524288
upload_inflight_parts = 6
parallel_uploads = 1
# v3.6 §9.6.1: central admission budgets (in-flight upload parts).
upload_global_inflight_requests = 16
upload_channel_inflight_requests = 8
verify_full_hash = false
snapshot_interval_events = 50
keep_staged_days = 7
# v3.6 MV-101: staging quota in GiB (0 = unlimited).
staging_quota_gib = 50

[nostr]                                       # SRD v3.4 §8.7 — Nostr discovery fabric
enabled = true

[directory]                                   # SRD v3.2 §8.6 — Telegram directory/registry channel
enabled = false
channel = ""                                  # label of a channel added with `channel add --kind directory`
publish_on_release = true

[ai]                                          # SRD v3.2 §11.4 — OpenRouter metadata enrichment
enabled = false
provider = "openrouter"
base_url = "https://openrouter.ai/api/v1"
api_key = ""
model = ""
mode = "fill_gaps"
request_timeout_seconds = 30
max_retries = 2
cache_days = 30
send_folder_name = true
extra_context = ""
metadata_fields = []

[security]
identity_protection = "keyfile"

[logging]
level = "info"
redact = true
"#;

use serde::{Deserialize, Serialize};

fn default_true() -> bool { true }
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub general: General,
    #[serde(default)]
    pub telegram: Telegram,
    #[serde(default)]
    pub publish: Publish,
    #[serde(default)]
    pub nostr: Nostr,
    #[serde(default)]
    pub security: Security,
    #[serde(default)]
    pub logging: Logging,
    /// v3.2 §8.6: Telegram directory/registry channel.
    #[serde(default)]
    pub directory: Directory,
    /// v3.2 §11.4: OpenRouter metadata enrichment.
    #[serde(default)]
    pub ai: mv_meta::ai::AiConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub channel: String,
    #[serde(default = "default_true")]
    pub publish_on_release: bool,
}
impl Default for Directory {
    fn default() -> Self {
        Self { enabled: false, channel: String::new(), publish_on_release: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct General {
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
}

impl Default for General {
    fn default() -> Self {
        Self { data_dir: default_data_dir() }
    }
}

fn default_data_dir() -> String {
    "mediavault-data".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Telegram {
    #[serde(default)]
    pub api_id: i64,
    #[serde(default)]
    pub api_hash: String,
    #[serde(default = "default_session")]
    pub session_file: String,
}

impl Default for Telegram {
    fn default() -> Self {
        Self { api_id: 0, api_hash: String::new(), session_file: default_session() }
    }
}

fn default_session() -> String {
    "session".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publish {
    #[serde(default = "default_record_mib")]
    pub record_size_mib: u64, // 1 | 2 | 4
    #[serde(default = "default_object_target")]
    pub object_target_bytes: u64,
    #[serde(default = "default_policy")]
    pub distribution_policy: String,
    #[serde(default = "default_replicas")]
    pub replica_count: usize,
    #[serde(default = "default_part_bytes")]
    pub upload_part_bytes: u32,
    #[serde(default = "default_inflight")]
    pub upload_inflight_parts: usize,
    #[serde(default = "default_parallel")]
    pub parallel_uploads: usize,
    #[serde(default = "default_global_inflight")]
    pub upload_global_inflight_requests: usize,
    #[serde(default = "default_channel_inflight")]
    pub upload_channel_inflight_requests: usize,
    #[serde(default)]
    pub verify_full_hash: bool,
    #[serde(default = "default_snapshot_interval")]
    pub snapshot_interval_events: u64,
    #[serde(default = "default_keep_staged")]
    pub keep_staged_days: u64,
    /// v3.6 (MV-101, review §2C): staging quota in GiB; 0 = unlimited. A
    /// stage that would push the staging directory over the quota fails with
    /// a clear error; `mediavault staging clean` reclaims space.
    #[serde(default = "default_staging_quota_gib")]
    pub staging_quota_gib: u64,
    /// v3.8 (SRD §13.1.5): object-granular stage→upload overlap. When true,
    /// object k's upload begins as soon as object k is SEALED (§13.1.3),
    /// while objects k+1.. continue staging behind it. The publication
    /// barrier is unchanged (the manifest is published only after EVERY
    /// object passes replica verification). `false` = v3.7 fully sequential
    /// staging-then-upload behavior.
    #[serde(default = "default_true")]
    pub pipeline_overlap: bool,
}

impl Default for Publish {
    fn default() -> Self {
        Self {
            record_size_mib: default_record_mib(),
            object_target_bytes: default_object_target(),
            distribution_policy: default_policy(),
            replica_count: default_replicas(),
            upload_part_bytes: default_part_bytes(),
            upload_inflight_parts: default_inflight(),
            parallel_uploads: default_parallel(),
            upload_global_inflight_requests: default_global_inflight(),
            upload_channel_inflight_requests: default_channel_inflight(),
            verify_full_hash: false,
            snapshot_interval_events: default_snapshot_interval(),
            keep_staged_days: default_keep_staged(),
            staging_quota_gib: default_staging_quota_gib(),
            pipeline_overlap: true,
        }
    }
}

fn default_record_mib() -> u64 { 1 }
fn default_object_target() -> u64 { 1_800_000_000 }
fn default_policy() -> String { "spread".into() }
fn default_replicas() -> usize { 2 }
fn default_part_bytes() -> u32 { 524288 }
fn default_inflight() -> usize { 6 }
fn default_parallel() -> usize { 1 }
fn default_global_inflight() -> usize { 16 }
fn default_channel_inflight() -> usize { 8 }
fn default_snapshot_interval() -> u64 { 50 }
fn default_keep_staged() -> u64 { 7 }
fn default_staging_quota_gib() -> u64 { 50 }

/// v3.4 §8.7: Nostr discovery fabric (publisher side).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nostr {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_relay_pool")]
    pub relay_pool: Vec<String>,
    #[serde(default)]
    pub root_relays: Vec<String>,
    #[serde(default = "d_shard_count")]
    pub shard_count: u32,
    #[serde(default = "d_relays_per_shard")]
    pub relays_per_shard: usize,
    #[serde(default = "d_quorum")]
    pub write_quorum_shard: usize,
    #[serde(default = "d_quorum")]
    pub write_quorum_root: usize,
    #[serde(default = "d_read_timeout")]
    pub read_timeout_seconds: u64,
    #[serde(default = "d_read_timeout")]
    pub publish_timeout_seconds: u64,
    #[serde(default = "d_max_parallel")]
    pub max_parallel_relays: usize,
}
impl Default for Nostr {
    fn default() -> Self {
        Self {
            enabled: true,
            relay_pool: default_relay_pool(),
            root_relays: Vec::new(),
            shard_count: d_shard_count(),
            relays_per_shard: d_relays_per_shard(),
            write_quorum_shard: d_quorum(),
            write_quorum_root: d_quorum(),
            read_timeout_seconds: d_read_timeout(),
            publish_timeout_seconds: d_read_timeout(),
            max_parallel_relays: d_max_parallel(),
        }
    }
}
fn default_relay_pool() -> Vec<String> {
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
fn d_shard_count() -> u32 { 16 }
fn d_relays_per_shard() -> usize { 2 }
fn d_quorum() -> usize { 1 }
fn d_read_timeout() -> u64 { 5 }
fn d_max_parallel() -> usize { 8 }

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Security {
    #[serde(default = "default_identity_protection")]
    pub identity_protection: String,
}

fn default_identity_protection() -> String { "keyfile".into() }

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Logging {
    #[serde(default = "default_level")]
    pub level: String,
    #[serde(default = "default_redact")]
    pub redact: bool, // always true; cannot disable redaction (D21)
}

fn default_level() -> String { "info".into() }
fn default_redact() -> bool { true }

impl Config {
    pub fn load(path: &std::path::Path) -> Result<Config, String> {
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let cfg: Config = toml::from_str(&text).map_err(|e| format!("config parse: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Startup validation with explicit key names (SRD §22.1).
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.publish.record_size_mib, 1 | 2 | 4) {
            return Err(format!("publish.record_size_mib must be 1|2|4, got {}", self.publish.record_size_mib));
        }
        if !matches!(
            self.publish.distribution_policy.as_str(),
            "fill-first" | "round-robin" | "spread"
        ) {
            return Err(format!("publish.distribution_policy invalid: {}", self.publish.distribution_policy));
        }
        if self.publish.replica_count < 1 {
            return Err("publish.replica_count must be >= 1".into());
        }
        let v = self.publish.upload_part_bytes;
        if !(512..=524288).contains(&v) || v % 1024 != 0 || 524288 % v != 0 {
            return Err("publish.upload_part_bytes must be a multiple of 1024 dividing 524288".into());
        }
        if !(1..=8).contains(&self.publish.upload_inflight_parts) {
            return Err("publish.upload_inflight_parts must be 1..=8".into());
        }
        // v3.6 §9.6.1 (review §2B): account-wide and per-channel in-flight
        // upload-part budgets — the central Telegram admission control.
        if !(1..=64).contains(&self.publish.upload_global_inflight_requests) {
            return Err("publish.upload_global_inflight_requests must be 1..=64".into());
        }
        if !(1..=16).contains(&self.publish.upload_channel_inflight_requests) {
            return Err("publish.upload_channel_inflight_requests must be 1..=16".into());
        }
        if self.publish.object_target_bytes == 0 {
            return Err("publish.object_target_bytes must be > 0".into());
        }
        Ok(())
    }

    pub fn record_size(&self) -> u64 {
        self.publish.record_size_mib * 1_048_576
    }
}

pub fn default_config_path(data_dir: &PathBuf) -> PathBuf {
    data_dir.join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let c = Config::default();
        assert!(c.validate().is_ok());
        assert_eq!(c.record_size(), 1_048_576);
    }

    #[test]
    fn unknown_keys_rejected() {
        let r: Result<Config, _> = toml::from_str("[publish]\nrecord_size_mibx = 1\n");
        assert!(r.is_err(), "typo key must fail");
    }

    #[test]
    fn bad_part_bytes_rejected() {
        let mut c = Config::default();
        c.publish.upload_part_bytes = 300000;
        assert!(c.validate().is_err());
    }

    #[test]
    fn v36_admission_budgets_validated() {
        let mut c = Config::default();
        c.publish.upload_global_inflight_requests = 0;
        assert!(c.validate().is_err());
        c.publish.upload_global_inflight_requests = 16;
        c.publish.upload_channel_inflight_requests = 0;
        assert!(c.validate().is_err());
    }

    #[test]
    fn u3_zero_part_bytes_returns_err_no_panic() {
        let mut c = Config::default();
        c.publish.upload_part_bytes = 0;
        assert!(c.validate().is_err());
        c.publish.upload_part_bytes = 512;
        assert!(c.validate().is_err());
    }
}
