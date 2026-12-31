//! Serializable DTOs crossing the FFI boundary (§K.5 payloads). Secret-bearing
//! fields are stripped here (Section G): api_hash, api_key, lan_token and the
//! DEK never appear in any DTO.

use serde::{Deserialize, Serialize};

// ---------- shared ----------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TgStatus {
    pub configured: bool,
    pub authorized: bool,
    pub session_file: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum LoginStep {
    Authenticated,
    PasswordRequired,
}

/// Review 3.0 §5.4: safe typed Telegram credential/session state. Contains
/// the saved api_id and whether the hash is configured — NEVER the hash value.
/// Computed without touching the network or building a transport, so it is
/// safe to call at page-entry time.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TgSettingsSnapshot {
    pub api_id: i64,
    pub api_hash_configured: bool,
    pub session_file: String,
    /// `not_configured` | `saved_no_session` | `session_file_present`.
    /// Live authorization (a real `is_authorized` round-trip) still comes
    /// from `tg_status()` — UIs must call that asynchronously, not during
    /// composition (review §10.1).
    pub session_state: String,
}

/// Review 3.0 §6.3: a discovered Telegram channel for destination selection.
/// No access hash crosses this boundary (held as transport state in Rust).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TgChannelDto {
    pub tg_channel_id: i64,
    pub title: String,
    pub username: Option<String>,
    /// `broadcast` | `supergroup` | `group`.
    pub peer_type: String,
    /// Best-effort writability hint; the authoritative check is
    /// `channel_check_access`.
    pub can_post_hint: bool,
}

/// Review 3.0 §6.4 / follow-up audit §4: result of the real per-role rights
/// test for a configured destination — distinct from local selection.
/// `state` is the authoritative vocabulary: `can_post` | `read_only` |
/// `failed` (the check itself did not complete — never a permission).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelAccessDto {
    pub label: String,
    pub accessible: bool,
    pub can_post: bool,
    pub checked_at: String,
    /// can_post | read_only | failed
    pub state: String,
    /// Human-readable detail (error message when state == failed).
    pub detail: String,
}

/// Follow-up2 30.3 analysis: Nostr relay configuration options —
/// application-provided vs user-provided topology. Rust owns the structure
/// for the whole lifecycle (publish/discovery read the config each cycle).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostrRelayOptionsDto {
    pub enabled: bool,
    /// "app" (built-in root/shard topology) or "user" (explicit lists).
    pub mode: String,
    /// The application's built-in root relays.
    pub app_root_relays: Vec<String>,
    /// The application's built-in shard pool (MediaVault; shards are cut
    /// from it deterministically). StreamBridge shards come from the fabric
    /// index, so this is empty there.
    pub app_relay_pool: Vec<String>,
    /// The user's root relays (empty = not configured).
    pub user_root_relays: Vec<String>,
    /// The user's shard pool (MediaVault only).
    pub user_relay_pool: Vec<String>,
    pub shard_count: u32,
    pub relays_per_shard: usize,
    pub write_quorum_root: usize,
    pub write_quorum_shard: usize,
}

/// Review 3.0 §7.3: AI provider connection test result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiTestResultDto {
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitReport {
    pub data_dir: String,
    pub config_path: String,
    pub db_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
    #[serde(default)]
    pub budgets: Vec<BudgetRowDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetRowDto {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadLimitsDto {
    pub max_file_bytes: u64,
    pub max_file_parts: u32,
}

// ---------- MediaVault (publisher) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityInfo {
    pub publisher_id: String,
    pub fingerprint: String,
    pub key_history: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub label: String,
    pub kind: String,
    pub visibility: String,
    pub reference: String,
    pub verified: bool,
    /// Review 3.0 §6.4: last remote rights-check outcome ("" = never checked).
    #[serde(default)]
    pub access_state: String,
    #[serde(default)]
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryUpdateReport {
    pub ran: bool,
    pub seq: u64,
    pub shard_acks: usize,
    pub root_acks: usize,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedJobDto {
    pub release_id: String,
    pub source_path: String,
    pub file_size: u64,
    pub file_hash_hex: String,
    pub encrypted_size: u64,
    pub record_count: u64,
    pub record_size: u64,
    pub metadata_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRow {
    pub id: i64,
    pub release_id: String,
    pub object_id: String,
    pub replica_index: i64,
    pub channel_label: String,
    pub state: String,
    pub next_part: i64,
    pub file_id: Option<i64>,
    pub error: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadStatsDto {
    pub parts_sent: u64,
    pub part_retries: u64,
    pub bytes_uploaded: u64,
    pub flood_events: u64,
    pub flood_event_budget: u64,
    pub resumed_parts_sent: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobShowDto {
    pub release_id: String,
    pub jobs: Vec<JobRow>,
    pub stats: Option<UploadStatsDto>,
    pub encrypted_size: u64,
    pub total_parts: u64,
    pub upload_part_bytes: u32,
    pub record_count: u64,
    pub record_size: u64,
    pub running: bool,
    #[serde(default)]
    pub live_parts_done: u64,
    #[serde(default)]
    pub live_parts_total: u64,
    #[serde(default)]
    pub live_bytes_done: u64,
    #[serde(default)]
    pub live_bytes_total: u64,
    #[serde(default)]
    pub replica_count: u64,
    #[serde(default)]
    pub release_status: String,
}

/// Follow-up2 audit §6 P1.1: paged, filtered Library page — the whole
/// release library is no longer loaded into memory. Stable order
/// (title + release_id tie-breaker) so pagination is deterministic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryPageDto {
    pub rows: Vec<ReleaseRow>,
    pub skip: usize,
    pub has_more: bool,
    pub total_matching: usize,
}

/// 30.4 / 30.8 audit: server-aggregated upload job summary per release with
/// joined title/status metadata and BOTH replica-upload row counts and distinct
/// object counts so the UI never conflates replicas with media objects.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobGroupSummaryDto {
    pub release_id: String,
    pub title: String,
    pub release_status: String,
    pub total_rows: usize,
    pub verified_rows: usize,
    pub running_rows: usize,
    pub failed_rows: usize,
    pub pending_rows: usize,
    #[serde(default)]
    pub distinct_object_count: usize,
    #[serde(default)]
    pub verified_object_count: usize,
    pub last_error: Option<String>,
    pub updated_at: Option<String>,
}

/// 30.8 audit: title-group paginated row for MediaVault's publisher-first
/// library console. Aggregates cover ALL editions of `title_id` in SQL — a
/// title is never split across release-row page boundaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleGroupRowDto {
    pub title_id: String,
    pub primary_title: String,
    pub kind: String,
    pub year: Option<i64>,
    pub edition_count: usize,
    pub active_count: usize,
    pub publishing_count: usize,
    pub failed_count: usize,
    pub staged_count: usize,
    pub withdrawn_count: usize,
    pub latest_status: String,
    pub last_published_at: Option<String>,
    pub verified_replica_count: usize,
    pub required_replica_count: usize,
    pub total_size: u64,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleGroupPageDto {
    pub rows: Vec<TitleGroupRowDto>,
    pub skip: usize,
    pub has_more: bool,
    pub total_matching: usize,
    #[serde(default)]
    pub publishing_groups: usize,
    #[serde(default)]
    pub failed_groups: usize,
    #[serde(default)]
    pub staged_groups: usize,
    #[serde(default)]
    pub active_groups: usize,
    #[serde(default)]
    pub withdrawn_groups: usize,
}

/// 30.8 audit: lazy-loaded edition row inside an expanded MediaVault title group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleEditionDto {
    pub release_id: String,
    pub title_id: String,
    pub label: Option<String>,
    pub original_filename: Option<String>,
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub hdr: Option<String>,
    pub container: Option<String>,
    pub file_size: u64,
    pub status: String,
    pub verified_replica_count: usize,
    pub required_replica_count: usize,
    pub last_error: Option<String>,
    pub published_at: Option<String>,
    pub manifest_hash: Option<String>,
    pub record_count: u64,
    pub distinct_object_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleEditionPageDto {
    pub title_id: String,
    pub rows: Vec<TitleEditionDto>,
    pub skip: usize,
    pub has_more: bool,
    pub total_matching: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseRow {
    pub release_id: String,
    pub title_id: String,
    pub title: String,
    pub label: Option<String>,
    pub file_size: u64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseDetailDto {
    pub release_id: String,
    pub title_id: String,
    pub primary_title: String,
    pub kind: String,
    pub year: Option<i64>,
    pub synopsis: Option<String>,
    pub label: Option<String>,
    pub original_filename: Option<String>,
    pub file_size: u64,
    pub encrypted_size: u64,
    pub record_size: u64,
    pub record_count: u64,
    pub file_sha256: String,
    pub status: String,
    pub published_at: Option<String>,
    pub manifest_hash: Option<String>,
    pub provenance: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogStatus {
    pub active: i64,
    pub withdrawn: i64,
    pub staged: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagingCleanReport {
    pub paths: Vec<String>,
    pub reclaimable_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostrRelayState {
    pub url: String,
    pub tier: String,
    pub last_ok: Option<String>,
    pub consecutive_failures: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostrPublishReport {
    pub ok: bool,
    pub detail: String,
    pub relays: Vec<NostrRelayState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NostrStatusDetailDto {
    pub enabled: bool,
    pub publisher_id: Option<String>,
    pub npub_hex: Option<String>,
    pub shard: u32,
    pub shard_count: u32,
    pub relays_per_shard: usize,
    pub write_quorum_shard: usize,
    pub write_quorum_root: usize,
    pub shard_relays: Vec<String>,
    pub root_relays: Vec<String>,
    pub relays: Vec<NostrRelayState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryStatusDto {
    pub channel_ref: Option<String>,
    pub last_seq: u64,
    pub prev_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GovernorDiagnosticsDto {
    pub global_inflight_limit: usize,
    pub per_channel_inflight_limit: usize,
    pub upload_inflight_parts: usize,
    pub parallel_uploads: usize,
    pub flood_event_budget: u64,
    pub recent_flood_events: u64,
    pub active_publish_releases: Vec<String>,
}

// ---------- StreamBridge (consumer) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublisherInfo {
    pub publisher_id: String,
    pub display_name: Option<String>,
    pub mode: String,
    pub status: String,
    pub trust: bool,
    pub last_seq: Option<i64>,
}

/// Review 3.0 §7.2: Publisher Details (`Publisher Show` parity).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublisherDetailDto {
    pub publisher_id: String,
    pub display_name: Option<String>,
    pub mode: String,
    pub status: String,
    pub trust: bool,
    pub last_seq: Option<i64>,
    pub catalog_titles: i64,
    pub last_sync_at: Option<String>,
    pub allowlisted: bool,
}

/// Review 3.0 §7.2 + follow-up audit §6.3: Nostr discovery health for
/// StreamBridge, with source-specific persisted counters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SbNostrStatusDto {
    pub enabled: bool,
    pub root_relays: Vec<String>,
    pub trusted_operator: Option<String>,
    /// Records seen by the LAST completed fabric cycle (persisted).
    pub last_records_seen: Option<i64>,
    /// ISO-8601 time the last discovery cycle finished (any source).
    pub last_finished: Option<String>,
}

/// Review 3.0 §7.2 + follow-up audit §6.3: Directory status for StreamBridge.
/// `directory_records_scanned` counts records seen by the LAST directory scan
/// (persisted per source); `local_imported_publishers` is the count of
/// publishers imported on this device — deliberately reported separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SbDirectoryStatusDto {
    pub enabled: bool,
    pub channel: String,
    /// ISO-8601 time of the last directory scan.
    pub last_refresh: Option<String>,
    /// Records scanned by the last directory scan (source-specific).
    pub directory_records_scanned: i64,
    /// Total rows in the local publisher table (NOT a directory count).
    pub local_imported_publishers: i64,
}

/// Follow-up audit §2: start handle for the long-running incremental
/// discovery operation. `started=false` means an operation was already active
/// and this call focused the existing one (single-flight).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverStartDto {
    pub operation_id: u64,
    pub started: bool,
}

/// Follow-up audit §2: typed progress snapshot for the incremental discovery
/// operation — updated after EVERY committed publisher batch.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiscoveryProgressDto {
    pub operation_id: u64,
    /// idle | scanning_directory | discovering_nostr | syncing | done | failed | cancelled
    pub phase: String,
    pub total_publishers: usize,
    pub completed_publishers: usize,
    pub current_publisher: String,
    pub records_seen: usize,
    pub accepted: usize,
    pub applied_updates: usize,
    pub publishers_failed: usize,
    pub stale: usize,
    pub last_error: Option<String>,
    pub finished: bool,
    /// Follow-up2 audit P1.6: new publishers were accepted this run.
    pub publishers_changed: bool,
    /// Follow-up2 audit P1.5: cancellation requested, batches still draining.
    pub cancelling: bool,
    pub final_report: Option<SyncReport>,
}

/// Review 3.0 §10.4: aggregate snapshot so home/settings summaries cost one
/// FFI call instead of several.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SbHomeSnapshotDto {
    pub publisher_count: usize,
    pub trusted_publishers: usize,
    pub catalog_titles: i64,
    pub serve_running: bool,
    pub stremio_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub phase: String,
    pub lines: Vec<String>,
    pub records_seen: usize,
    pub accepted: usize,
    pub rejected: Vec<(String, String)>,
    pub publishers_failed: usize,
    pub applied_updates: usize,
    pub stale: Vec<(String, u64, u64)>,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogRowDto {
    pub title_id: String,
    pub release_id: String,
    pub publisher_id: String,
    pub kind: String,
    pub primary_title: String,
    pub year: Option<i64>,
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub hdr: Option<String>,
    pub size: u64,
    pub season: Option<i64>,
    pub episode: Option<i64>,
}

/// Follow-up2 audit §5 P1.1: ONE row per logical TITLE (not per
/// release/episode/publisher copy), with aggregate counts for the Library
/// tile and a representative poster hydrated in one batched query (P1.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogTitleDto {
    pub title_id: String,
    pub kind: String,
    pub primary_title: String,
    pub year: Option<i64>,
    pub poster_url: Option<String>,
    pub release_count: u64,
    pub publisher_count: u64,
    pub episode_count: u64,
    pub total_size: u64,
    /// Best available quality across copies (highest resolution).
    pub best_resolution: Option<String>,
    pub is_hdr: bool,
}

/// 30.4 audit: paged + kind-aware title catalog response carrying real
/// pagination metadata (`has_more` and `total_matching`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogTitlePageDto {
    pub rows: Vec<CatalogTitleDto>,
    pub skip: usize,
    pub has_more: bool,
    pub total_matching: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamDto {
    pub name: String,
    pub description: String,
    pub release_id: String,
    pub publisher_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeCopyDto {
    pub release_id: String,
    pub publisher_id: String,
    pub resolution: Option<String>,
    pub codec: Option<String>,
    pub hdr: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeDto {
    pub season: i64,
    pub episode: i64,
    pub title: Option<String>,
    pub release_id: String,
    #[serde(default)]
    pub copies: Vec<EpisodeCopyDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleDetail {
    pub title_id: String,
    pub kind: String,
    pub primary_title: String,
    pub year: Option<i64>,
    pub synopsis: Option<String>,
    pub poster_url: Option<String>,
    pub background_url: Option<String>,
    pub external_ids: Option<String>,
    /// Follow-up2 audit §5 P1.3: typed genre list (was a joined string the
    /// Android side read as an array — chips never rendered).
    pub genres: Option<Vec<String>>,
    pub duration_seconds: Option<u64>,
    pub episodes: Vec<EpisodeDto>,
    pub streams: Vec<StreamDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrityDto {
    pub release_id: String,
    pub record_count: u64,
    pub expected_root: Option<String>,
    pub computed_root: String,
    pub root_matches: bool,
    pub corrupt_records: Vec<u64>,
    /// Follow-up2 analysis: records that could not be FETCHED during the
    /// scan (transient network/GetFile) — not corruption evidence.
    #[serde(default)]
    pub unfetchable_records: Vec<u64>,
    /// Follow-up2 analysis: false when the manifest predates the Merkle-root
    /// field — integrity is UNVERIFIABLE, not failed.
    #[serde(default)]
    pub root_present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServeStatus {
    pub running: bool,
    pub bind: String,
    pub port: u16,
    pub stremio_url: String,
    pub lan: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStatus {
    pub disk_used_bytes: u64,
    pub disk_quota_bytes: u64,
    pub disk_enabled: bool,
    pub catalog_entries: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TelemetryDto {
    pub engines_alive: usize,
    pub mem_hits: u64,
    pub disk_hits: u64,
    pub network_fetches: u64,
    pub coalesced_fetches: u64,
    pub bytes_downloaded: u64,
    pub bytes_served: u64,
    pub prefetch_started: u64,
    pub prefetch_aborted: u64,
    pub seek_p50_ms: Option<u128>,
    pub seek_p95_ms: Option<u128>,
    pub seek_p99_ms: Option<u128>,
    pub ttfb_p50_ms: Option<u128>,
    /// 30.10: HTTP-layer counters — WITHOUT these the diagnostics could not
    /// distinguish "player never reached the server" from "server returned
    /// 503 cooldowns the player retried into the ground" (the exact 30.9
    /// blind spot: bytes downloaded/served looked healthy while every
    /// request was actually failing).
    pub http_requests: u64,
    pub http_status_2xx: u64,
    pub http_status_4xx: u64,
    pub http_status_5xx: u64,
    pub http_body_errors: u64,
    pub http_session_miss: u64,
    /// 30.10: remaining Telegram read-class cooldown (ms, 0 = none) — the
    /// single number that explains "engine fetched bytes but playback
    /// stalls": a post-discovery flood-wait the account must wait out.
    pub telegram_cooldown_ms: u64,
}

impl From<mv_engine::RangeStatsSnapshot> for TelemetryDto {
    fn from(s: mv_engine::RangeStatsSnapshot) -> Self {
        Self {
            engines_alive: 0,
            mem_hits: s.mem_hits,
            disk_hits: s.disk_hits,
            network_fetches: s.network_fetches,
            coalesced_fetches: s.coalesced_followers,
            bytes_downloaded: s.bytes_downloaded,
            bytes_served: s.bytes_served,
            prefetch_started: s.prefetch_records_started,
            prefetch_aborted: s.prefetch_records_aborted,
            ..Default::default()
        }
    }
}
