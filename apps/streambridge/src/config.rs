
//! streambridge configuration (SRD Appendix A.2). Unknown keys rejected.
/// Authoritative default config (SRD Appendix A) — shared by the CLI
/// `init` and the mv-android FFI crate (D10: config.rs defaults rule).
pub const DEFAULT_CONFIG: &str = r#"# streambridge configuration (SRD Appendix A.2)
[general]
data_dir = "."

[telegram]
api_id = 0            # from my.telegram.org (never bundled)
api_hash = ""
session_file = "session"

[sync]
interval_seconds = 900
eager_manifests = false
max_publishers_parallel = 4

[directory]                                   # SRD v3.2 §8.6/§14.9 — directory channel to scan
enabled = false
channel = ""                                  # invite (@name / t.me/... / +hash) or #channel_id

[discovery]
# (M11.4 fix: the removed `mirrors_fallback` field used to be emitted here;
# [discovery] is deny_unknown_fields, so a fresh `init` produced a config the
# app itself refused to load.)
order = "directory-first"
refresh_seconds = 900
accept_publishers = "any"                     # any | allowlist
allowlist = []

[network]
bind = "127.0.0.1"
port = 9750
bind_ipv6 = false
lan = false           # opt-in; requires lan_token
lan_token = ""
advertise_host = "127.0.0.1"

[download]
part_bytes = 524288   # 262144 | 524288; 1 MiB forbidden (SRD v3.1: reply exceeds MTProto MAX_BODY_SIZE)
workers = 4           # record-level parallelism per range
chunk_workers = 2     # GetFile chunk parallelism PER RECORD (separate knob; workers×chunks was unbounded fan-out)
read_inflight = 12    # ACCOUNT-WIDE in-flight GetFile ceiling across all engines/prefetch
timeout_seconds = 120

[playback]
head_prefetch_records = 2
tail_prefetch_records = 2
target_buffer_bytes = 33554432
max_concurrent_range_requests = 4
session_ttl_hours = 12
session_idle_timeout_seconds = 60

[cache]
memory_mib = 64
disk_enabled = true
disk_mib = 1024
allow_plaintext = false

[stremio]
addon_id = "org.mediavault.streambridge"

"#;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub general: General,
    #[serde(default)]
    pub telegram: Telegram,
    #[serde(default)]
    pub sync: Sync,
    #[serde(default)]
    pub network: Network,
    #[serde(default)]
    pub download: Download,
    #[serde(default)]
    pub playback: Playback,
    #[serde(default)]
    pub cache: Cache,
    #[serde(default)]
    pub stremio: Stremio,
    /// v3.4 §8.7: Nostr discovery fabric (consumer side).
    #[serde(default)]
    pub nostr: Nostr,
    /// v3.2: directory channel (§8.6) — the primary discovery source.
    #[serde(default)]
    pub directory: Directory,
    /// v3.2: discovery ordering + publisher acceptance gate (§8.6.5).
    #[serde(default)]
    pub discovery: Discovery,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub channel: String,
}
impl Default for Directory {
    fn default() -> Self {
        Self { enabled: false, channel: String::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    /// v3.4: directory-first | nostr-first | nostr-only.
    #[serde(default = "d_order")]
    pub order: String,
    #[serde(default = "d_refresh")]
    pub refresh_seconds: u64,
    #[serde(default = "d_accept")]
    pub accept_publishers: String, // any | allowlist
    #[serde(default)]
    pub allowlist: Vec<String>,
}
impl Default for Discovery {
    fn default() -> Self {
        Self {
            order: d_order(),
            refresh_seconds: d_refresh(),
            accept_publishers: d_accept(),
            allowlist: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct General {
    #[serde(default = "d_data_dir")]
    pub data_dir: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Telegram {
    #[serde(default)]
    pub api_id: i64,
    #[serde(default)]
    pub api_hash: String,
    #[serde(default = "d_session")]
    pub session_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    #[serde(default = "d_interval")]
    pub interval_seconds: u64,
    #[serde(default)]
    pub eager_manifests: bool,
    #[serde(default = "d_parallel")]
    pub max_publishers_parallel: usize,
}
impl Default for Sync {
    fn default() -> Self {
        Self { interval_seconds: d_interval(), eager_manifests: false, max_publishers_parallel: d_parallel() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    #[serde(default = "d_bind")]
    pub bind: String,
    #[serde(default = "d_port")]
    pub port: u16,
    #[serde(default)]
    pub bind_ipv6: bool,
    #[serde(default)]
    pub lan: bool,
    #[serde(default)]
    pub lan_token: String,
    #[serde(default = "d_advertise")]
    pub advertise_host: String,
}
impl Default for Network {
    fn default() -> Self {
        Self {
            bind: d_bind(),
            port: d_port(),
            bind_ipv6: false,
            lan: false,
            lan_token: String::new(),
            advertise_host: d_advertise(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Download {
    #[serde(default = "d_part_bytes")]
    pub part_bytes: u32, // 262144 | 524288 | 1048576
    #[serde(default = "d_workers")]
    pub workers: usize,
    /// 30.8 audit §4.2: ACCOUNT-WIDE in-flight `upload.GetFile` budget —
    /// a hard ceiling on aggregate Telegram read concurrency across every
    /// release engine, prefetch and integrity scan sharing the account.
    #[serde(default = "d_read_inflight")]
    pub read_inflight: usize,
    /// 30.8 audit §4.2: chunk-level GetFile parallelism per record
    /// (separate from `workers`, which is record-level parallelism — the
    /// old code reused it at both levels and multiplied concurrency).
    #[serde(default = "d_chunk_workers")]
    pub chunk_workers: usize,
    #[serde(default = "d_timeout")]
    pub timeout_seconds: u64,
}
impl Default for Download {
    fn default() -> Self {
        Self {
            part_bytes: d_part_bytes(),
            workers: d_workers(),
            read_inflight: d_read_inflight(),
            chunk_workers: d_chunk_workers(),
            timeout_seconds: d_timeout(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playback {
    #[serde(default = "d_head")]
    pub head_prefetch_records: u64,
    #[serde(default = "d_tail")]
    pub tail_prefetch_records: u64,
    #[serde(default = "d_buffer")]
    pub target_buffer_bytes: u64, // cap 67108864
    #[serde(default = "d_conc")]
    pub max_concurrent_range_requests: usize,
    #[serde(default = "d_ttl")]
    pub session_ttl_hours: u64,
    #[serde(default = "d_idle")]
    pub session_idle_timeout_seconds: u64,
    /// v3.8 (SRD §R): LRU ceiling on simultaneously-alive playback engines
    /// (each engine holds a record cache + the unwrapped DEK in Zeroizing
    /// RAM). Evicting an engine drops its DEK + record cache; the disk cache
    /// is untouched. A later request rebuilds the engine (< 1 ms DEK unwrap).
    #[serde(default = "d_max_engines")]
    pub max_active_engines: usize,
}
impl Default for Playback {
    fn default() -> Self {
        Self {
            head_prefetch_records: d_head(),
            tail_prefetch_records: d_tail(),
            target_buffer_bytes: d_buffer(),
            max_concurrent_range_requests: d_conc(),
            session_ttl_hours: d_ttl(),
            session_idle_timeout_seconds: d_idle(),
            max_active_engines: d_max_engines(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cache {
    #[serde(default = "d_mem")]
    pub memory_mib: usize,
    /// v3.8 (SRD §R): process-wide ceiling for the SUM of all in-memory
    /// record caches. Each engine's per-release cache is sized
    /// `min(memory_mib, memory_total_mib / max_active_engines)` so N active
    /// engines can never exceed the total budget together.
    #[serde(default = "d_mem_total")]
    pub memory_total_mib: usize,
    #[serde(default = "d_disk_enabled")]
    pub disk_enabled: bool,
    #[serde(default = "d_disk")]
    pub disk_mib: usize,
    #[serde(default)]
    pub allow_plaintext: bool, // NEVER default true (D20); startup warning when set
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            memory_mib: d_mem(),
            memory_total_mib: d_mem_total(),
            disk_enabled: d_disk_enabled(),
            disk_mib: d_disk(),
            allow_plaintext: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Stremio {
    #[serde(default = "d_addon_id")]
    pub addon_id: String,
}

/// v3.4 §8.7.6: consumer-side Nostr discovery fabric configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nostr {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Empty = the pre-configured default root pool (§8.7.4).
    #[serde(default)]
    pub root_relays: Vec<String>,
    /// 64-hex x-only; empty = accept any signed shard index with a warning.
    #[serde(default)]
    pub trusted_operator: String,
    /// Private/fixed deployments: pin shard sets explicitly (wins over the
    /// fetched shard index).
    #[serde(default)]
    pub shard_relays_override: Vec<ShardOverride>,
    #[serde(default = "d_shard_count")]
    pub shard_count: u32,
    #[serde(default = "d_max_parallel")]
    pub max_parallel_relays: usize,
    #[serde(default = "d_read_timeout")]
    pub read_timeout_seconds: u64,
    /// Shard-index staleness bound (§8.7.4 rule 3).
    #[serde(default = "d_index_age")]
    pub max_shard_index_age_secs: u64,
    /// M11.1 (SRD v3.5 §8.7.6 rule 2): keep persistent NIP-01 SUBs open on the
    /// root relays while `serve --watch` runs; a verified fabric event for a
    /// known publisher triggers an immediate sync cycle instead of waiting for
    /// the interval tick. The interval cycle stays as the fallback.
    #[serde(default = "default_true")]
    pub subscribe_updates: bool,
    /// v3.6 (SB-105, review §5): the persistent SUB reconnect cursor
    /// OVERLAP window. Reconnects re-request events since
    /// `now - reconnect_overlap_seconds` and dedup by event id, so an event
    /// published during a socket outage is never lost. Also applied (as
    /// `cursor - overlap`) on the first connect after a restart.
    #[serde(default = "d_reconnect_overlap")]
    pub reconnect_overlap_seconds: u64,
}
impl Default for Nostr {
    fn default() -> Self {
        Self {
            enabled: true,
            root_relays: Vec::new(),
            trusted_operator: String::new(),
            shard_relays_override: Vec::new(),
            shard_count: d_shard_count(),
            max_parallel_relays: d_max_parallel(),
            read_timeout_seconds: d_read_timeout(),
            max_shard_index_age_secs: d_index_age(),
            subscribe_updates: true,
            reconnect_overlap_seconds: d_reconnect_overlap(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardOverride {
    pub shard: u32,
    pub relays: Vec<String>,
}

fn default_true() -> bool { true }
fn d_reconnect_overlap() -> u64 { 60 }
fn d_shard_count() -> u32 { 16 }
fn d_max_parallel() -> usize { 8 }
fn d_read_timeout() -> u64 { 5 }
fn d_index_age() -> u64 { 2_592_000 }

fn d_data_dir() -> String { "streambridge-data".into() }
fn d_session() -> String { "session".into() }
fn d_interval() -> u64 { 900 }
fn d_parallel() -> usize { 4 }
fn d_bind() -> String { "127.0.0.1".into() }
fn d_port() -> u16 { 9750 }
fn d_advertise() -> String { "127.0.0.1".into() }
fn d_part_bytes() -> u32 { 524288 }
fn d_workers() -> usize { 4 }
/// 30.8 audit §4.2: account-wide in-flight GetFile budget (see `Download`).
fn d_read_inflight() -> usize { 12 }
/// 30.8 audit §4.2: chunk-level parallelism per record.
fn d_chunk_workers() -> usize { 2 }
fn d_timeout() -> u64 { 120 }
fn d_head() -> u64 { 2 }
fn d_tail() -> u64 { 2 }
fn d_buffer() -> u64 { 33_554_432 }
fn d_conc() -> usize { 4 }
fn d_ttl() -> u64 { 12 }
fn d_idle() -> u64 { 60 }
fn d_mem() -> usize { 64 }
fn d_mem_total() -> usize { 256 }
fn d_max_engines() -> usize { 8 }
fn d_disk_enabled() -> bool { true }
fn d_disk() -> usize { 1024 }
fn d_order() -> String { "directory-first".into() }
fn d_refresh() -> u64 { 900 }
fn d_accept() -> String { "any".into() }
fn d_true() -> bool { true }
fn d_addon_id() -> String { "org.mediavault.streambridge".into() }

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

    pub fn validate(&self) -> Result<(), String> {
        // v3.1 live-verified: 1 MiB GetFile replies overflow MTProto
        // Message::MAX_BODY_SIZE and panic the deserializer — forbidden.
        if self.download.part_bytes != 262144 && self.download.part_bytes != 524288 {
            return Err(format!("download.part_bytes must be 262144|524288 (1 MiB forbidden, SRD v3.1), got {}", self.download.part_bytes));
        }
        if self.directory.enabled && self.directory.channel.is_empty() {
            return Err("directory.enabled = true requires directory.channel".into());
        }
        if !matches!(self.discovery.order.as_str(), "directory-first" | "nostr-first" | "nostr-only") {
            return Err("discovery.order must be directory-first|nostr-first|nostr-only".into());
        }
        if !matches!(self.discovery.accept_publishers.as_str(), "any" | "allowlist") {
            return Err("discovery.accept_publishers must be any|allowlist".into());
        }
        if !(1..=8).contains(&self.download.workers) {
            return Err(format!("download.workers must be 1..=8, got {}", self.download.workers));
        }
        if self.playback.target_buffer_bytes > 67_108_864 {
            return Err(format!("playback.target_buffer_bytes cap is 67108864, got {}", self.playback.target_buffer_bytes));
        }
        if self.download.timeout_seconds == 0 {
            return Err("download.timeout_seconds must be > 0".into());
        }
        if self.playback.session_idle_timeout_seconds == 0 {
            return Err("playback.session_idle_timeout_seconds must be > 0".into());
        }
        if self.cache.allow_plaintext {
            return Err("cache.allow_plaintext = true is not supported in this build".into());
        }
        if self.network.lan && self.network.lan_token.is_empty() {
            return Err("network.lan = true requires network.lan_token (SRD §16.3)".into());
        }
        if self.network.bind_ipv6 && !self.network.bind.contains(':') {
            return Err("network.bind_ipv6 = true requires an IPv6 address in network.bind".into());
        }
        // v3.6 SB-105: overlap window bounds how much history a reconnect
        // re-requests; keep it sane (1 h cap).
        if !(1..=3600).contains(&self.nostr.reconnect_overlap_seconds) {
            return Err(format!(
                "nostr.reconnect_overlap_seconds must be 1..=3600, got {}",
                self.nostr.reconnect_overlap_seconds
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        assert!(Config::default().validate().is_ok());
    }

    #[test]
    fn unknown_keys_rejected() {
        let r: Result<Config, _> = toml::from_str("[network]\nprt = 1\n");
        assert!(r.is_err());
    }

    #[test]
    fn lan_requires_token() {
        let text = "[network]\nlan = true\n";
        let c: Config = toml::from_str(text).unwrap();
        assert!(c.validate().is_err());
    }

    #[test]
    fn unsupported_allow_plaintext_rejected() {
        let text = "[cache]\nallow_plaintext = true\n";
        let c: Config = toml::from_str(text).unwrap();
        assert!(c.validate().is_err());
    }
}
