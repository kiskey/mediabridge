# ANDROID_UI_REQUIREMENTS.md — Android UX layer for MediaVault (publisher) and StreamBridge (consumer)

| | |
|---|---|
| Document version | 1.0 (2026-12-28) |
| Source of truth (engine) | `mediavault-streambridge-src-m114` @ commit `56e1c64` — SRD v3.8 (M11.6) implemented, 139/139 workspace tests + 6/6 live-nostr tests green |
| Spec lineage | `docs/SRD-v3.4.md` → `docs/SRD-v3.8.md` (v3.8 normative), `docs/PROTOCOL.md`, `docs/OPERATIONS.md` |
| Audience | The LLM/developer team implementing the two Android applications |
| Status class legend | **[IMPL]** implemented and usable · **[INT]** implemented but requiring Android integration work · **[PART]** partially implemented · **[PLAN]** planned but not implemented · **[UNS]** unsupported (do not build UI for it) · **[DEPR]** deprecated/removed in engine history — `mv-mirrors` paste-service layer was removed in SRD v3.4 §8.8; no UI, no resurrection |

This document is the implementation-ready Android UI/UX requirements specification for two Android applications that sit on top of the existing Rust engines. It is derived exclusively from the actual source code listed below; no backend capability is assumed that does not exist in the repository. Every Rust-facing reference in this document (`function`, `Config` key, error variant, DB table, HTTP route) was verified against the source tree at the commit above.

## 0. What was inspected (method)

The following was read in full or targeted before writing a single screen:

- `apps/mediavault/src/main.rs` (all 19 command groups), `apps/mediavault/src/config.rs` (structs + `validate()`), `apps/mediavault/src/pipeline.rs` (staging, journal, upload, integrity gate, registry/nostr/snapshot/withdraw entry points), `apps/mediavault/src/publishers.rs` (bootstrap construction).
- `apps/streambridge/src/main.rs`, `config.rs` (+ `validate()`), `serve.rs` (`BridgeCore`, engine LRU, telemetry), `sync.rs`, `nostr.rs`, `directory.rs`, `coalesce.rs`.
- `crates/mv-protocol/src/lib.rs` (Bootstrap/Registry/Snapshot/Event/KeyRotate/Manifest, envelope crypto, Merkle, size bounds), `mv-identity` (identity, rotation, Argon2id backup/restore), `mv-telegram` (`TelegramTransport` trait, `LiveTransport`, `TelegramError`, governor, `UploadStatsSnapshot`), `mv-engine` (`RangeSource`, `EngineConfig`, `RangeStatsSnapshot`, `ReplicaHealth`, `IntegrityReport`, packer seal, layout), `mv-http` (full route table, range parser, session model), `mv-nostr` (event model, kind 30078, fabric), `mv-meta` (filename parser `ExtractedMeta`, AI config), `mv-store` (schema of both databases).
- `docs/` (SRD v3.4–v3.8, PROTOCOL, OPERATIONS, identified_bugs, EXAMPLES configs), `README.md`, `IMPLEMENTATION_NOTES.md` headers.

Where documentation and source disagreed, the source was taken as authoritative and the discrepancy is recorded in §0.3 below and carried into the affected sections.

## 0.1 The one architecture fact that shapes everything

**There is no existing Android/FFI layer.** The workspace builds exactly two CLI binaries (`mediavault`, `streambridge`). `mediavault serve` (local JSON API, phase M8) is present as a command stub that returns an error: *"serve (local JSON API, phase M8) is optional and not enabled in this build"*. Therefore:

- Both Android applications talk to the Rust cores through a **new FFI layer** (Section K) — there is no HTTP API on the publisher side to consume instead.
- The consumer side already contains a proven local HTTP interface (`mv_http::router`) that StreamBridge serves on `127.0.0.1:9750`. The Android player **plays through that loopback HTTP server** (`GET /m/{token}` with standard `Range` handling) rather than reimplementing streaming. This is the exact path Stremio uses and it is the path with live-verified semantics (206/416/502, HEAD, client-disconnect cancellation).
- The prompt's constraint 1 (Rust is authoritative) is implemented literally: Android owns screens, navigation, files picked via SAF, notifications and settings storage; the Rust core owns identity, crypto, Telegram transport, retry, scheduling, journaling, catalog state, caching and all engine business logic.

## 0.2 Telegram session reality (mandatory, stated once, precisely)

Both engines require a **logged-in MTProto session** to do network work:

- Configuration: `telegram.api_id` (i64, from my.telegram.org) + `telegram.api_hash` (string) + `telegram.session_file` (default `"session"` inside the data dir; a grammers/libsql SQLite session).
- Login flow (implemented today only inside `mediavault telegram login` against `grammers-client`: `request_login_code(phone)` → user enters code → `sign_in(token, code)` → on `SignInError::PasswordRequired` prompt 2FA password → `check_password`). The StreamBridge CLI has **no login command at all** (discrepancy D3): consumers copy a session file today. On Android, both apps implement this interactive flow through FFI (Section K lists the required API additions; `TelegramTransport::login(phone, code, password)` exists on the trait but the staged token-based flow used by the CLI is what the UI must drive).
- Public-channel rule (prompt §4.3): **StreamBridge never asks the user to join a channel, never shows invite links as a playback requirement, and has no private-channel configuration workflow.** What the engine actually does is documented here so the UI stays honest:
  - *Playback* (streaming a release) never joins anything: records are fetched by the signed manifest's object coordinates (`ObjectLocation { channel_id, invite_label, message_id, document_id, access_hash, file_reference, is_primary }`) with `refresh_file_reference` on expiry (`crates/mv-telegram/src/live.rs`). No membership step exists on this path.
  - *Catalog synchronization* enumerates the publisher's metadata channel (`sync.rs:162` calls `transport.resolve_or_join_channel`): public channels are resolved by username (best-effort join for posting rights is publisher-side only); private `t.me/+hash` metadata channels are joined via invite link under the hood. Membership state is tracked internally in the `channel_membership` table; the UI surfaces it only as sync success/failure, never as a membership step.
  - A consumer-side Telegram session (api_id/api_hash + login) is a **genuine requirement** — it is how the engine authenticates MTProto downloads. The UI presents it exactly like any app presents sign-in, and never as "joining a channel".

## 0.3 Source-vs-document discrepancies (report first, design second)

| # | Discrepancy | Resolution used in this document |
|---|---|---|
| D1 | `docs/OPERATIONS.md` says public channels are *rejected* ("public channels rejected, D5"); `apps/mediavault/src/main.rs` `channel add` explicitly accepts public references (`@username`, `t.me/name`, `https://t.me/name`) alongside private invites — a recorded D5 deviation — and `live.rs` resolves public channels by username with best-effort join. | The Android publisher UI supports **both** private invite links and public usernames when adding channels; docs statement treated as stale. |
| D2 | The Android tasking prompt asserts publishing uses public channels as the architecture; the engine supports private invite channels *and* public channels, and the live-verified checklist used private channels with 2 replicas. | UI supports both input formats; no UI text claims one is the only mode. Consumer side per §0.2. |
| D3 | `docs/OPERATIONS.md` consumer runbook says "login"; `apps/streambridge/src/main.rs` returns an error for `telegram login` even in live builds ("interactive Telegram login requires the live-telegram feature build") — there is no consumer login command in the CLI at all. | Android StreamBridge implements the login flow itself via FFI (missing-API list, Section K/K.4). |
| D4 | `streambridge cache setlimit` only prints "(hot-reloadable, Appendix D)" and does not persist anything; `streambridge config set` also only prints "edit config.toml directly; restart applies". | Android settings UI writes the config file through FFI (`config save + validate`), not through the CLI stubs. `cache.memory_mib` hot-reload is **not** claimed. |
| D5 | `mediavault serve` (M8 local JSON API) is a command stub that always errors. | The publisher app integrates via FFI only; no REST layer is assumed. |
| D6 | `playback.session_idle_timeout_seconds` is declared in config but the enforced session bound is the creation TTL `session_ttl_hours` (M11.4 fix note in `serve.rs`: TTL enforced on lookup; idle timeout never wired). | UI describes the session lifetime as the creation TTL (default 12 h) and lists the idle knob as **[PART]** not enforced. |
| D7 | Posters/backgrounds/descriptions exist in the manifest schema (`TitleMeta.poster_url/background_url/synopsis`) but `serve.rs meta()` returns `NULL` for poster, background, description and genres, and `CatalogMeta.poster` is always `None`. No pipeline path fills `poster_url` today (AI enrichment lands in `manifest.ai_enrichment`, unread by serve). | Library/detail UIs are specified with **first-class no-artwork states** (initial-based tiles). Poster display is specified as "render when present, never fabricate" with an FFI read of the cached manifest envelope as the integration point (Section K). |
| D8 | `publisher import --secret` is accepted by the CLI and then **ignored** (`let _ = s;`); restricted catalogs (mode `restricted`, no embedded `catalog_secret`) therefore cannot actually sync today — `sync.rs` derives the catalog key from the stored `catalog_secret` column, which import never fills for restricted mode. | Bootstrap `catalog.mode = "open"` is the only fully working import path; the UI labels restricted import as non-functional pending core work (open question Q4, Appendix 7). |
| D9 | `streambridge telegram status/doctor` print config state only — they never call `is_authorized()` (unlike mediavault's `telegram status`). | Android shows live auth status through an FFI `telegram_status()` that does call `is_authorized()` (required API addition). |
| D10 | `EXAMPLES/*.config.toml` in `docs/` predate v3.6/v3.8 keys (`staging_quota_gib`, admission budgets, v3.8 §R/§T knobs). | All settings/defaults in Section E are taken from the `config.rs` files and `DEFAULT_CONFIG` constants, which are authoritative. |
| D11 | `docs/EXAMPLES` claims `cache setlimit` is hot-reloadable "Appendix D"; no reload logic exists. | Same resolution as D4. |

## 1. Products

### 1.1 MediaVault — Publisher application

For a user who wants to publish their media library to Telegram storage channels and make it discoverable. The app drives the real publisher pipeline: identity → Telegram session → channels → add media (parse metadata → encrypt XChaCha20-Poly1305 → pack objects → seal 0400) → upload (multipart, replicas, governed) → verify replicas → publish signed manifest + catalog snapshot → Nostr discovery fabric bootstrap → withdraw/tombstone. All durable state lives in the publisher database (`mediavault.db`: `identity`, `channel`, `title`, `release`, `upload_job`, `staged_object`, `ai_cache`, `nostr_relay_state`, `setting`, `diagnostic_event`) plus the staging directory with sealed `obj-*.mvo` artifacts.

### 1.2 StreamBridge — Consumer and streaming application

For a user who wants to discover publishers and stream their catalogs. The app imports publisher bootstraps (QR/paste/file/URL), runs discovery (directory channel + Nostr fabric), syncs signed catalog documents (snapshot + events, publisher-scoped `last_seq`, tombstones honored), serves the local Stremio-compatible HTTP add-on, and plays releases through the engine's loopback range server with the v3.8 resource budgets (engine LRU, process-wide cache ceiling) and telemetry. All durable state lives in `streambridge.db` (`publisher`, `publisher_key_history`, `bootstrap_cache`, `catalog_entry`, `manifest_cache`, `playback_session`, `channel_membership`, `replica_health`, `directory_state`, `catalog_fts*`, `fabric_seq_hint`) plus the encrypted-at-rest disk cache directory.

### 1.3 Non-goals (do not build)

- No re-implementation of encryption, retry, scheduling, cutting, cache, prefetch, or range logic in Kotlin (constraint 2).
- No publisher-side HTTP API on Android (D5) and no assumptions of CLI availability on the device.
- No StreamBridge screens for channel configuration, invite links, or membership (§0.2; prompt §4.3).
- No subtitles feature beyond the engine's always-empty `/stremio/subtitles` route (`serve.rs subtitles()` returns `Vec::new()`; the core comment reads "external subtitle assets only; never claim embedded extraction"). `manifest.subtitle_assets` is a real field, but no pipeline populates it — status **[UNS]** until the core does.
- No AI metadata features beyond `mv-meta` filename parsing + the existing OpenRouter `ai` config block; no new providers.
- No features for `mv-mirrors` (paste-service layer removed in SRD v3.4 §8.8).
## 2. Implementation capability inventory (engine → Android)

Statuses are assigned per feature from the source at commit `56e1c64`.

### 2.1 MediaVault (publisher core)

| # | Capability | Engine evidence | Status | Android consequence |
|---|---|---|---|---|
| MV-1 | Data-dir init (config + DB + migrations) | `Cmd::Init`, `mv_store::migrate` | [IMPL] | First-run creates app-private data dir via FFI |
| MV-2 | Publisher identity: create/show | `identity_cmd`, `PublisherIdentity::generate`, `publisher_id()` (`pub_`+32 hex), `fingerprint()` (32 hex) | [INT] | FFI create/show; never render key material |
| MV-3 | Identity rotate (signed `mv.keyrotate` statement) | `IdentityCmd::Rotate` (--confirm), `PublisherIdentity::rotate` | [INT] | Advanced flow + explicit confirm; statement must be published to metadata channel (engine note: "publish it to the metadata channel") |
| MV-4 | Identity passphrase backup/restore | `backup()`/`restore()` — `mv.identitybackup` v1, Argon2id m=65536 KiB t=3 p=1, XChaCha20-Poly1305 | [INT] | Export/import via SAF; passphrase never stored |
| MV-5 | Local keyfile protection | `identity.key`/`identity.backup` mode 0600 (`save_identity`) | [INT] | Store under app-private storage; Android Keystore wraps the key file (Section K) |
| MV-6 | Telegram login (phone → code → 2FA) | `live_login`, `request_login_code`, `sign_in`, `SignInError::PasswordRequired`, `check_password` | [INT] | Dedicated login screens; token-based staged flow must be exposed via FFI (K.4) |
| MV-7 | Telegram logout/status/doctor | `TelegramCmd::{Logout,Status,Doctor}`, `is_authorized`, `fetch_limits` | [INT] | Settings → Telegram; doctor shows upload limits |
| MV-8 | Channel add: private invite / public username / by-id | `ChannelCmd::Add` (validation: `t.me/+…`/`+…` private; `@username` public; `--id` by-id) | [INT] | One "Add channel" screen with 3 input modes; kinds `storage`/`metadata`/`directory` |
| MV-9 | Channel list/verify/remove | `ChannelCmd::{List,Verify,Remove}`, `channel` table (`verified` flag) | [INT] | Channels screen; verify is a local mark (`verified=1`) |
| MV-10 | Distribution policy + replicas | `channel set-policy` → `publish.distribution_policy` (`fill-first|round-robin|spread`), `publish.replica_count` (≥1) | [INT] | Publish settings |
| MV-11 | Registry auto-update on channel change | `Cmd::Channel` → `pipeline::auto_registry_update` (registry_sequence bump, re-signed envelope to shard+root relays; failures retriable, never fatal) | [IMPL] | UI shows a post-edit "registry update" status line, non-blocking |
| MV-12 | Media ingest: file/folder, extension filter | `Cmd::Add` (`--folder`, `--any_extension`) | [INT] | SAF picker (single file or folder tree); ingest reads via FFI from a copied temp path or fd (K.4) |
| MV-13 | Metadata parse from filename | `mv_meta::parse_path` → `ExtractedMeta` (kind, title, year, season/episode, episode title, resolution, codec, hdr, source, edition, release group, container, imdb id, audio/subtitle langs, duration) with per-field `Provenance` | [INT] | Metadata review screen, editable before staging |
| MV-14 | AI metadata enrichment (OpenRouter) | `ai` config block, `mv_meta::ai::extract`, `ai_cache` table, modes `fill_gaps|override` | [INT] | Optional toggle; api_key entry is secret-masked |
| MV-15 | Offline staging (encrypt+pack+seal+journal) | `pipeline::stage_path`; `encrypt_and_pack_streaming`; seal = flush+fsync+stat-tuple+chmod 0400 (SRD v3.8 §13.1.3) | [INT] | "Prepare" step with deterministic per-object progress |
| MV-16 | Multipart upload with replicas + governor | `pipeline::publish_staged` → engine; `upload_job` journal (`pending`/`uploading_parts`/`verified`, `file_id`, `next_part`, `part_acks`); `UploadStatsSnapshot { parts_sent, resumed_parts_sent, part_retries, flood_events, bytes_uploaded }` persisted per run | [INT] | Publish job screens driven by journal + run stats (Section F) |
| MV-17 | v3.8 TOCTOU seal + fingerprint gate | §13.1.3/§13.1.4: stat-tuple verify, fail-closed `integrity` error before any transport call | [IMPL] | Error UX: "staging clean" + re-add remedy (Section H) |
| MV-18 | Part-limit fail-closed (≤4000 parts/object) | `TELEGRAM_UPLOAD_MAX_FILEPARTS`, §9.4.1a pre-upload check | [IMPL] | Error UX: re-run add (Section H) |
| MV-19 | Replica verification (size+name+first/last-part hash) | §9.4.3 replica-side check after upload | [IMPL] | Per-replica verified badge only after engine confirms |
| MV-20 | Manifest publish + catalog snapshot | `pipeline::publish_snapshot` after publish; `catalog snapshot` manual | [INT] | Publish flow steps; manual "Publish catalog snapshot" action |
| MV-21 | Nostr bootstrap publish + status | `Cmd::Nostr::{Publish,Status}`; `publish_fabric` with shard/root quorums; per-relay states (`nostr_relay_state`) | [INT] | Nostr screen with per-relay health; publish is retriable/never fatal |
| MV-22 | Withdraw (tombstone) | `pipeline::withdraw` (--confirm) | [INT] | Destructive confirm dialog; final |
| MV-23 | Library list/show | `library_cmd` (`release`+`title` join; size, sha256, records, status, manifest_hash) | [INT] | Library screen + release detail |
| MV-24 | Jobs list/retry/show/clean | `jobs_cmd`; `jobs show` = rows + run stats | [INT] | Jobs screen (Section F) |
| MV-25 | Staging quota + clean | MV-101: `staging_quota_gib=50`; `staging clean --days 7 --dry-run` | [INT] | Storage management screen with dry-run preview |
| MV-26 | Directory channel record publish/status | `Cmd::Directory` (`directory.enabled=false` default; `mvd-*.json ≤512 KiB`) | [INT] | Advanced settings section |
| MV-27 | Doctor | `doctor()`: crypto KAT, FTS5, verified channels, nostr relays tracked, disk free, telegram configured | [INT] | Diagnostics screen |
| MV-28 | Config show/set (subset)/path | `config_cmd` (set supports only `general.data_dir`, `telegram.api_id/api_hash`, `publish.record_size_mib/object_target_bytes/distribution_policy/replica_count`, `logging.level`) | [PART] | Android edits full config via FFI (K.4) — CLI key whitelist is not the UI's limit |
| MV-29 | Publisher local JSON API | `Cmd::Serve` stub → error | [PLAN] | Not built; FFI only (D5) |
| MV-30 | Subtitle asset publishing | `manifest.subtitle_assets` field exists | [PLAN] | No UI (nothing populates it) |

### 2.2 StreamBridge (consumer core)

| # | Capability | Engine evidence | Status | Android consequence |
|---|---|---|---|---|
| SB-1 | Data-dir init | `Cmd::Init` + migrations | [IMPL] | First-run via FFI |
| SB-2 | Telegram session use (no login command) | `live_transport` requires api_id/api_hash + session file; D3 | [PART] | Android implements login via FFI (K.4) |
| SB-3 | Publisher bootstrap import (file/URL≤1 MiB/paste/b64) | `PublisherCmd::Import`, `Bootstrap::verify_from_bytes` (Ed25519 + key-binding validation), 5-step chain | [INT] | Import screen: paste, file, URL, QR (QR content = envelope text/b64) |
| SB-4 | Publisher list/show/verify/remove | `publisher` table (`display_name`, `mode`, `status`, `trust`, `last_seq`) | [INT] | Publishers screen |
| SB-5 | Directory channel scan | `directory::scan` → `DirectoryReport { records_scanned, accepted, cursor, error }`; `directory set` | [INT] | Discovery settings |
| SB-6 | Nostr fabric discovery | `nostr::discover_fabric` → `FabricReport { records_seen, accepted, rejected, relay_errors, shard_topology_ok, root_fallback_used, stale }`; kind 30078; shard index → parallel shard scans → root failover | [INT] | Discovery screen + per-relay health |
| SB-7 | Acceptance gate | `discovery.accept_publishers` = `any|allowlist` + `allowlist` | [IMPL] | Settings toggle |
| SB-8 | Catalog sync (parallel, publisher-scoped seq, tombstones) | `sync_publishers_parallel` (max_publishers_parallel=4); `last_seq` per publisher; `release_withdrawn` applied; last-good state preserved on failure | [INT] | Sync status UI; pull-to-refresh = one `run_sync_cycle` |
| SB-9 | Serve: Stremio add-on + range server | `mv_http::router`: `/stremio/manifest.json`, `/stremio/catalog/{kind}/{rest}` (search/skip), `/stremio/meta/{kind}/{id}`, `/stremio/stream/{kind}/{id}` (session tokens, resolution ladder dedup by manifest_hash), `/stremio/subtitles/{kind}/{id}` (always empty), `/m/{token}` (Range/HEAD/416/502) | [INT] | Local server controller (start/stop, port, LAN opt-in); player target |
| SB-10 | Watch loop (interval + SUB triggers, coalesced) | `serve --watch`: interval ≥60 s; persistent NIP-01 SUBs on root relays; `Coalescer` (2 s window, 10 s max); cross-relay event-id dedup; reconnect overlap 1..=3600 s | [INT] | Background refresh service behavior (Section J/K) |
| SB-11 | Playback engines (v3.8 budgets) | `BridgeCore::engine_for`: LRU `max_active_engines=8`; per-engine cache `min(memory_mib, memory_total_mib/max_engines)`; manifest-envelope freshness token (PERF-22) | [IMPL] | Nothing to configure beyond settings; diagnostics show budgets |
| SB-12 | Cache: memory LRU → disk (encrypted) → in-flight → network | `range.rs` fetch order; disk cache key persisted (`disk_cache_key_b64`); quota `disk_mib` | [IMPL] | Cache screen (status/clear; setlimit writes config, no hot reload — D4) |
| SB-13 | Adaptive bounded prefetch | SB-103/110: window grows on continuation (cap `head_prefetch_records`), resets on seek, cancelled on seek/disconnect; 1 task per release | [IMPL] | Telemetry only; no user knob beyond head/tail records |
| SB-14 | Replica health (EWMA RTT + circuit breaker, shared) | `ReplicaHealth` (SB-104); `replica_health` table | [IMPL] | Advanced diagnostics |
| SB-15 | Singleflight coalescing | SB §2-1: leader + followers; `coalesced_followers` counter | [IMPL] | Telemetry |
| SB-16 | Integrity triage (`verify-release`) | MV-110: Merkle root over record ciphertext digests → `IntegrityReport { record_count, expected_root, computed_root, root_matches, corrupt_records }` | [INT] | "Check release integrity" action on a title |
| SB-17 | Doctor + budgets + telemetry (v3.8 §R/§T) | `Cmd::Doctor`: crypto KAT, FTS5, publishers, bind, budgets table, `playback_telemetry()` (mem/disk hits, network fetches, coalesced followers, bytes down/served, prefetch started/aborted, seek p50/p95/p99, TTFB p50) | [INT] | Diagnostics screens (Section I) |
| SB-18 | Stremio manifest URL + self-test | `stremio url`, `stremio test` (endpoint + CORS check) | [INT] | "Connect Stremio" screen with copy URL + run test |
| SB-19 | FTS5 catalog search | `mv_store::search` (FTS5), `cache reindex` | [INT] | Library search box |
| SB-20 | LAN exposure | `network.lan` + `lan_token` required (validate), `bind`, `bind_ipv6` | [IMPL] | Advanced network settings with token entry; default loopback-only |
| SB-21 | Poster/artwork serving | `meta()` returns NULL poster/background/description/genres (D7) | [UNS for now] | No-artwork UI states mandatory |
| SB-22 | Subtitles serving | always empty | [UNS for now] | No subtitle UI |
## Section A — Product and capability mapping

Every relevant implemented engine capability is mapped to an Android screen. Advanced features are included even when they are not part of the default interface.

### A.1 MediaVault

| Rust capability | App | Android screen | User action | Mode | Status |
|---|---|---|---|---|---|
| `init` (config+DB) | MV | Onboarding → Finish | tap Get started | Both | [INT] |
| `identity create/show` | MV | Identity screen | Create publisher / view ID + fingerprint | Beginner | [INT] |
| `identity rotate` | MV | Identity → Advanced | Rotate (double confirm) | Advanced | [INT] |
| `identity backup/restore` (Argon2id envelope) | MV | Identity → Backup / Restore | Export/import file + passphrase | Beginner | [INT] |
| `telegram login` staged flow | MV | Sign in to Telegram (phone → code → 2FA) | enter phone/code/password | Beginner | [INT] |
| `telegram status/logout/doctor` | MV | Settings → Telegram | view status, sign out, check limits | Beginner/Advanced | [INT] |
| `channel add/list/verify/remove` (private+public+by-id) | MV | Channels | Add channel (invite/username/by-id), verify, remove | Beginner (add/verify), Advanced (by-id) | [INT] |
| `channel set-policy` | MV | Settings → Publishing | pick policy + replicas | Advanced | [INT] |
| Registry auto-update after channel change | MV | Channels (status line) | automatic | Both | [IMPL] |
| `add --publish` (parse→stage→seal→upload→verify→publish) | MV | Add media → Review → Publish job | pick file, review metadata, start | Beginner | [INT] |
| `add` offline staging + `publish` later | MV | Add media → Prepare only; Jobs → Retry | prepare now, publish later | Advanced | [INT] |
| Metadata review/edit (`ExtractedMeta`) | MV | Review metadata | edit fields, provenance chips | Beginner | [INT] |
| AI enrichment (`ai` block, `ai_cache`) | MV | Settings → Metadata (AI) | enable, key, model, mode | Advanced | [INT] |
| Upload journal + resume (`upload_job`) | MV | Publish job detail; Jobs | view progress; retry | Beginner | [INT] |
| Run stats (`UploadStatsSnapshot`) | MV | Publish job detail → Stats | view | Advanced | [INT] |
| Replica verification badge (§9.4.3) | MV | Publish job detail (per object/replica) | automatic | Both | [IMPL] |
| Catalog snapshot (`publish_snapshot`) | MV | Library → Publish snapshot | manual action | Advanced | [INT] |
| Withdraw tombstone (`withdraw`) | MV | Library → Release detail → Withdraw | confirm twice | Advanced | [INT] |
| Nostr publish/status (`publish_fabric`, relay states) | MV | Nostr | publish bootstrap, view relays | Advanced | [INT] |
| Directory channel record (`directory`) | MV | Settings → Directory | enable, publish record | Advanced | [INT] |
| Staging clean/quota (`staging clean`, MV-101) | MV | Settings → Storage | dry-run, clean | Advanced | [INT] |
| Doctor (KAT/FTS5/channels/relays/disk) | MV | Diagnostics | run | Advanced | [INT] |
| Config edit (`config show/set` subset) | MV | Settings → Advanced | edit any key via FFI | Advanced | [PART→FFI] |
| `serve` M8 API | MV | — | — | — | [PLAN] (no UI) |
| Subtitle assets | MV | — | — | — | [PLAN] (no UI) |

### A.2 StreamBridge

| Rust capability | App | Android screen | User action | Mode | Status |
|---|---|---|---|---|---|
| `init` | SB | Onboarding → Finish | tap Get started | Both | [IMPL] |
| Telegram session (login via FFI — D3) | SB | Sign in to Telegram | phone/code/2FA | Beginner | [PART→FFI] |
| `publisher import` (paste/file/URL/QR) | SB | Add publisher | paste/scan/pick/URL | Beginner | [INT] |
| `publisher list/show/verify/remove` | SB | Publishers | manage list | Beginner | [INT] |
| `directory scan/set` | SB | Settings → Discovery | set channel, scan now | Advanced | [INT] |
| `nostr discover/status` (+relay health) | SB | Discovery | run cycle, view relays | Beginner (run), Advanced (relays) | [INT] |
| Acceptance gate (`accept_publishers`, allowlist) | SB | Settings → Discovery | any/allowlist | Advanced | [IMPL] |
| `sync` (parallel, seq, tombstones) | SB | Library / Sync card | pull-to-refresh | Beginner | [INT] |
| Watch loop + SUB triggers | SB | (background service) | toggle in settings | Advanced | [INT] |
| Serve controller (`serve`, port/bind/watch) | SB | Settings → Local server | start/stop, port, LAN | Advanced | [INT] |
| Stremio connect (`stremio url/test`) | SB | Connect Stremio | copy URL, run test | Beginner | [INT] |
| Library browse + FTS5 search | SB | Library, Title detail | browse/search | Beginner | [INT] |
| Stream ladder (resolution/codec/hdr/size) | SB | Title detail → Watch | pick stream | Beginner | [INT] |
| Playback via `/m/{token}` (Range) | SB | Player | play/seek/pause | Beginner | [INT] |
| v3.8 engine budgets (LRU, cache ceiling) | SB | Diagnostics → Budgets | view | Advanced | [IMPL] |
| Telemetry §T (hits, fetches, coalesced, bytes, prefetch, seek p50/95/99, TTFB) | SB | Diagnostics → Playback | view | Advanced | [INT] |
| Cache status/clear/reindex/setlimit | SB | Settings → Cache | clear, reindex, limits | Advanced | [INT] |
| `verify-release` (Merkle triage) | SB | Title detail → Check integrity | run per release | Advanced | [INT] |
| Replica fallback (health-based) | SB | (automatic) + Diagnostics | automatic | Advanced | [IMPL] |
| LAN exposure (`lan`+`lan_token`) | SB | Settings → Local server → Advanced | enable + token | Advanced | [IMPL] |
| Posters/descriptions | SB | (no-artwork states) | — | — | [UNS for now] (D7) |
| Subtitles | SB | — | — | — | [UNS for now] |

## Section B — Navigation architecture

Shared conventions for both apps: Material 3, single-activity, Jetpack Compose, Navigation-Compose. Bottom navigation has **3 items maximum**. Deep back-stack is avoided: settings screens are reached from a top-right gear on their host screen, never nested more than two levels. All destructive or irreversible actions (withdraw, identity rotate, channel remove, cache clear, sign out) use confirmation dialogs with the specific object named (e.g. "Withdraw Release of the Wolves? Tombstones are final.").

### B.1 MediaVault

**Bottom navigation (3):**
1. **Library** (home) — published + staged releases.
2. **Jobs** — publish jobs and their states.
3. **Settings** — account, channels, publishing, storage, metadata, diagnostics entry points.

**Main screens:** Onboarding (welcome → identity → telegram → channels checklist), Library, Add media (picker + Review metadata), Publish job detail, Jobs list, Release detail (withdraw entry), Channels, Nostr, Diagnostics (Doctor), Settings tree.

**Settings hierarchy (two levels max):**
```
Settings
├─ Account: Publisher identity / Telegram
├─ Channels (top-level from Library toolbar too)
├─ Publishing (advanced): policy, replicas, sizes, budgets
├─ Metadata (AI)  ├─ Storage (staging)  ├─ Discovery (directory)
├─ Appearance: theme, Advanced mode toggle
└─ Diagnostics → Doctor screen
```
Advanced mode is a single toggle (`Settings → Appearance → Advanced mode`, default **off**). It never changes navigation, only reveals controls listed in Section E and unhides the Stats/Diagnostics deep content.

**Dialogs/sheets:** Add-channel bottom sheet; Metadata review as full screen (needs editing space); Confirm-withdraw dialog; Staging clean preview dialog; QR-import not applicable (publisher).

**Transitions:** default forward/back; the publish job detail screen updates live and must never be re-created on process recreation (it re-binds from the journal — Section K.6).

**Deep links:** `mediavault://job/{id}` (from a completion notification); `mediavault://add?uri=<content-uri>` ignored in v1 (SAF picks in-app).

**Back behavior:** Publish job detail ← Jobs ← Library; system back from Add media cancels selection only (staging already started continues in the job — cancellation is explicit via the job Cancel button, mapped to the engine `CancellationToken`).

### B.2 StreamBridge

**Bottom navigation (3):**
1. **Library** (home) — movie/series tabs + search.
2. **Discover** — publishers, discovery run, relay status.
3. **Settings** — Telegram, local server, cache, discovery, diagnostics.

**Main screens:** Onboarding (welcome → telegram sign-in → add first publisher), Library (grid), Title detail (episodes + streams), Player, Add publisher (paste/QR/file/URL), Publishers, Discovery (fabric + directory status), Connect Stremio, Diagnostics (Doctor/Budgets/Playback), Settings tree.

**Settings hierarchy:**
```
Settings
├─ Telegram  ├─ Publishers (link to Discover)  ├─ Local server (port, LAN, watch)
├─ Cache (limits, clear, reindex)  ├─ Discovery (order, gate, intervals)
├─ Playback (prefetch records, buffer)  ├─ Appearance: theme, Advanced mode
└─ Diagnostics → Doctor
```

**Dialogs/sheets:** Add-publisher bottom sheet with paste field + QR scan + file/URL buttons; Remove-publisher confirm; Clear-cache confirm; Stream-picker bottom sheet on Title detail.

**Transitions:** Library → Title detail → Player (player is a full-screen route; back stops playback and closes the HTTP session token naturally — tokens expire via TTL).

**Deep links:** `streambridge://title/{title_id}`; `streambridge://import?d=<envelope-or-b64>` — registering as a QR/share target so scanning a publisher QR from any camera app opens the import sheet prefilled.

**Back behavior:** Player back returns to Title detail; the stream request token remains valid until TTL (12 h default) or idle eviction; re-entering Watch reuses or re-creates a session token via the stream route.
## Section C — Complete screen specifications

Format per screen: the 16 required fields. Backend references name the exact Rust entry point the FFI must call (Section K defines the wrapper). "Events" are the FFI event-stream payloads defined in K.5.

### C.1 MediaVault screens

**MV-S1 Onboarding — Welcome**
1. *Purpose:* create the data dir, config and DB; route to identity setup or restore.
2. *User type:* both modes.
3. *Layout:* centered app mark, one paragraph ("Publish your media to your own Telegram storage. Local encryption. You keep the keys."), one primary button.
4. *Visible components:* title, body text, "Get started" button, "I have a publisher backup" text button.
5. *Primary action:* `core.init(data_dir)` (maps `Cmd::Init`: create dirs, write default config.toml, open+migrate `mediavault.db`).
6. *Secondary:* Restore (→ MV-S3 restore tab).
7. *Inputs:* none.
8. *Defaults:* data dir = app-private `filesDir/mv-data`.
9. *Loading:* button spinner while migrations run (<1 s).
10. *Empty state:* n/a (this is the empty state).
11. *Success:* navigate to MV-S2 (no identity found) or Library (identity exists).
12. *Error:* storage failure → inline "Can't create data folder" + system detail in Advanced.
13. *Advanced:* show data-dir path; allow changing it before init.
14. *Backend:* `init()`, then `identity_exists()`, `telegram_status()`, `channel_list()` to drive the checklist badges.
15. *State deps:* onboarding-checklist state {identity, telegram, channels}.
16. *Events:* none.

**MV-S2 Identity create**
1. *Purpose:* generate the publisher identity (Ed25519 + catalog secret + salt) — `PublisherIdentity::generate`.
2. *User type:* both.
3. *Layout:* explanation card ("This ID signs everything you publish. Back it up."), primary Continue.
4. *Components:* fingerprint preview box (32 hex chars, copyable — this is public info), backup-now checklist.
5. *Primary:* `identity_create()` → shows `publisher_id` + `fingerprint` (exact strings printed by `identity create`).
6. *Secondary:* "Back up now" → MV-S3 backup tab.
7. *Inputs:* none (no passphrases at create time; keyfile mode default `security.identity_protection="keyfile"`).
8. *Defaults:* n/a.
9. *Loading:* generation is instant; still show 200 ms progress for affordance.
10. *Empty:* n/a.
11. *Success:* publisher_id shown once with copy button → Library with onboarding badge cleared.
12. *Error:* keyfile write failure → "Can't save identity" (app-private storage full).
13. *Advanced:* "Show key history" (rotate count) from `identity show`.
14. *Backend:* `identity_create/show`.
15. *State deps:* none.
16. *Events:* none.

**MV-S3 Identity backup / restore / rotate**
1. *Purpose:* passphrase backup (`backup()`), restore (`restore()`), advanced rotation.
2. *User type:* backup/restore beginner; rotate advanced.
3. *Layout:* two tabs (Backup, Restore) + Advanced collapse.
4. *Components:* passphrase field (visibility toggle), strength hint, file destination via `CreateDocument` (SAF), restore file picker `OpenDocument`, rotate button (Advanced only).
5. *Primary:* Backup → `identity_backup(passphrase)` → SAF save of the `mv.identitybackup` JSON envelope.
6. *Secondary:* Restore → pick file + passphrase → `identity_restore(bytes, passphrase)`; Rotate → dialog "Losing the old key without this signed statement kills the identity." → `identity_rotate()` → then prompt "Publish rotation statement" (publish to metadata channel — engine requirement printed by CLI).
7. *Inputs:* passphrase (min 1 char enforced by engine `EmptyPassphrase` — UI enforces ≥8 with a warning below).
8. *Defaults:* suggested filename `identity-backup.json`.
9. *Loading:* Argon2id m=64 MiB t=3 → ~0.5–2 s spinner ("Deriving key…").
10. *Empty:* n/a.
11. *Success:* "Backup saved" / "Identity restored: pub_…" / "Rotated to pub_…" + reminder to publish statement.
12. *Error:* wrong passphrase → "Authentication failed (wrong passphrase?)" (exact engine message `mv-identity`); file errors mapped in Section H.
13. *Advanced:* rotation, key history count.
14. *Backend:* `identity_backup/restore/rotate`.
15. *State deps:* identity exists (restore works on empty dir — creates it).
16. *Events:* none. **Security:** passphrase field `FLAG_SECURE`; never logged; never in exports.

**MV-S4 Telegram sign-in (phone → code → 2FA)**
1. *Purpose:* create the MTProto session — the only network-auth screen.
2. *User type:* beginner.
3. *Layout:* three sequential steps in one screen container (phone → code → optional password), progress dots.
4. *Components:* api_id/api_hash setup card shown first if unset ("Create an app at my.telegram.org", masked api_hash field, inline link to the site), phone field (international format, `+…`), code field (6 digits), password field (2FA, shown only on `PasswordRequired`).
5. *Primary:* per-step Continue → FFI `tg_request_code(phone)` → `tg_sign_in(code)` → `tg_check_password(password)`; final state writes the session file (`telegram.session_file`).
6. *Secondary:* "Use api_id/api_hash from file" (advanced paste of the two values).
7. *Inputs:* api_id (i64), api_hash (masked), phone, code, password.
8. *Defaults:* session file "session" in data dir.
9. *Loading:* per-request spinners; code resend link after 60 s (Telegram-side pacing; do not spam — errors surface as FloodWait).
10. *Empty:* n/a.
11. *Success:* "Signed in. Session saved." → back to caller screen; Telegram badge turns green.
12. *Error:* map `TelegramError` variants (Section H): FloodWait ("Telegram is rate-limiting this account — wait {n} s"), wrong code (retry), 2FA wrong password (retry), network (retry button).
13. *Advanced:* show session file path, "Sign out" (`logout()`), "Check upload limits" (`fetch_limits` → "max file parts: {n}").
14. *Backend:* `tg_request_code/tg_sign_in/tg_check_password/tg_status(is_authorized)/tg_logout` (K.4 — staged login API to be added).
15. *State deps:* api credentials set.
16. *Events:* `TgAuthState` changes.

**MV-S5 Channels**
1. *Purpose:* manage storage / metadata / directory channels — the only place invite links appear in either app.
2. *User type:* beginner (add public username), advanced (private invite, by-id).
3. *Layout:* list of channels (label, kind chip, visibility chip public/private/by-id, verified check), FAB "Add channel".
4. *Components:* channel rows; add-sheet with kind selector (storage default, metadata, directory) + one input accepting any of: `t.me/+hash`, `+hash`, `@username`, `t.me/name`, `https://t.me/name`, `#<id>` (advanced); policy summary line ("Spread across channels, 2 copies").
5. *Primary:* Add → `channel_add(kind, ref)` — engine normalizes public refs to `@username`, private as-is; then auto registry update runs (`auto_registry_update`) — UI shows a transient "Registry update: publishing…" → "done (shard acks n, root acks m)" or "failed (retriable)".
6. *Secondary:* row tap → detail (verify button → `channel_verify(label)` sets `verified=1`; remove with confirm), "Set copies & spread" (→ `channel_set_policy(policy, replicas)` writing `publish.distribution_policy/replica_count`).
7. *Inputs:* channel reference, kind.
8. *Defaults:* kind=storage; policy=`spread`, replicas=2.
9. *Loading:* add = resolve attempt (network) with spinner.
10. *Empty:* "No channels yet. Add a public channel or a private invite to store your media." + why-one-channel hint.
11. *Success:* row appears (verified=0) with "Run verify" hint.
12. *Error:* invalid reference → engine text "channel must be a PRIVATE invite (t.me/+…) or a PUBLIC channel (@username, t.me/name)"; `ChannelJoinLimit`, `ChannelAccessDenied` mapped (Section H).
13. *Advanced:* by-id add (#id, requires the logged-in session's peer cache — engine scans dialogs on connect), per-channel invite string reveal (publisher's own links only), registry update log.
14. *Backend:* `channel_add/list/verify/remove/set_policy`, `registry_update_status`.
15. *State deps:* telegram session (resolve needs it).
16. *Events:* `RegistryUpdateState`.

**MV-S6 Library (home)**
1. *Purpose:* every staged/published release; entry to publishing and withdrawal.
2. *User type:* both.
3. *Layout:* 2-column grid of release cards (title, year, size, status chip: Staged / Publishing / Published / Withdrawn), top bar with search (local), FAB "Add media".
4. *Components:* cards; filter chips (All/Published/Staged/Withdrawn).
5. *Primary:* Add media (→ MV-S7).
6. *Secondary:* card tap → Release detail (MV-S8); toolbar "Publish catalog snapshot" (Advanced) → `catalog_snapshot()` ("snapshot published").
7. *Inputs:* search text (client-side filter over `library list`).
8. *Defaults:* sorted by title (engine orders by `primary_title`).
9. *Loading:* skeleton grid on first query.
10. *Empty:* "Your shelf is empty. Add your first file." + single primary button.
11. *Success:* n/a.
12. *Error:* DB open failure → generic data error + doctor link.
13. *Advanced:* status filter chips; per-card long-press → jobs for that release.
14. *Backend:* `library_list()` (release_id, title, label, file_size, status), `catalog_status()` (active/withdrawn counts for header chips).
15. *State deps:* job events (status chips update from `JobEvent`).
16. *Events:* `JobEvent`, `LibraryChanged`.

**MV-S7 Add media (picker + ingest)**
1. *Purpose:* choose a file or folder, ingest, review metadata, stage.
2. *User type:* beginner.
3. *Layout:* step 1 system SAF picker (`OpenDocument`/`OpenDocumentTree` for folder); step 2 ingest summary; step 3 → MV-S8 (Review metadata).
4. *Components:* picker; ingest card (filename, size); "any extension" toggle (Advanced) mapping `--any_extension`.
5. *Primary:* "Review metadata" → parse via FFI `meta_parse(filename)` (`mv_meta::parse_path` → `ExtractedMeta` fields with per-field provenance) then stage after review (`stage_add(path, metadata_json, publish=false|true)`).
6. *Secondary:* "Prepare only" (stages without uploading — `add` without `--publish`).
7. *Inputs:* SAF uri (single file; folder → enumerate media files in-app and enqueue sequentially).
8. *Defaults:* record size 1 MiB, object target 1.8 GB, parts 512 KiB, policy from settings.
9. *Loading:* "Reading file…" while hashing/encrypting begins; deterministic per-object progress (Section F).
10. *Empty:* folder with no media → "No media files found in this folder."
11. *Success:* staged → Jobs with a "Ready to publish" card.
12. *Error:* unsupported extension (unless any-extension), too-large/overflow validation (engine `Validation`), disk full (staging quota) — Section H rows E-12/E-15.
13. *Advanced:* extension gate off; direct `metadata_json` import (SAF) for pre-edited metadata.
14. *Backend:* `saf_copy(uri)→path` (K.4), `meta_parse`, `stage_add`.
15. *State deps:* storage settings; identity+channels for publish path.
16. *Events:* `StageProgress` per object.

**MV-S8 Review metadata**
1. *Purpose:* confirm/edit the parsed metadata before it is signed into the manifest.
2. *User type:* beginner (confirm), advanced (edit everything).
3. *Layout:* form grouped: Title block (kind segmented movie/series/episode, primary title, original title, aliases, year, end year, genres chips, synopsis, external ids imdb/tmdb/tvdb, poster/background URL optional), Series coordinates (season/episode/episode title when kind=episode), Release block (label, container, size, duration, video resolution/codec/hdr/frame rate, audio tracks list, subtitle tracks list, edition/source/release group).
4. *Components:* fields with provenance chips ("filename", "you", "AI") — provenance comes from `Field<T>.provenance` (`Provenance::Filename|User|AI`-style enum in `mv-meta`).
5. *Primary:* "Looks good" → stage job created.
6. *Secondary:* "Fill gaps with AI" (if enabled) → `ai_extract(filename)` with cache; per-field reset to parsed value.
7. *Inputs:* all TitleMeta/ReleaseInfo fields (exact serde names in K.4 schema).
8. *Defaults:* parsed values; unknown fields blank (never invented).
9. *Loading:* AI call spinner (timeout 30 s default).
10. *Empty:* n/a.
11. *Success:* back to Library/Jobs with staged card.
12. *Error:* AI errors mapped (Section H row E-16); validation of year (i64), sizes (u64).
13. *Advanced:* all fields editable; raw JSON view of the metadata doc.
14. *Backend:* `meta_parse`, `ai_extract_cached`, `stage_add(metadata_json)`.
15. *State deps:* ai.enabled.
16. *Events:* none (synchronous).

**MV-S9 Publish job detail**
1. *Purpose:* the honest state machine view of one upload job (Section F is the normative status spec).
2. *User type:* beginner sees top card; advanced sees everything.
3. *Layout:* header card (release, overall state, big progress), per-object rows (obj-0…, replicas r0/r1), stats section (Advanced), action row.
4. *Components:* determinate bar (bytes uploaded / total encrypted bytes — real numbers from `bytes_uploaded` + `staged_object.encrypted_size`), per-part chips state (`acked`/`in_flight`/`missing` model of §9.4.4 rendered as part grid when Advanced), flood-wait banner when governor is cooling, error card with remedy, buttons Cancel / Retry / Open library.
5. *Primary:* contextual: Cancel (running) → `job_cancel(id)` (FFI token), Retry (failed) → `job_retry(id)` (resets `state='pending', error=NULL, next_part=0` exactly like `jobs retry`).
6. *Secondary:* "Show run stats" (`jobs show` → parts sent / re-sent on resume / retries / flood events / bytes uploaded), "Copy technical detail" (error string `error: code=… kind=… detail=…`).
7. *Inputs:* none.
8. *Defaults:* n/a.
9. *Loading:* n/a (live).
10. *Empty:* n/a.
11. *Success:* "Published — verified on {replica_count} storage channel(s). Catalog snapshot: done. Discovery: done (shard acks n / root acks m)." — each claim only when its engine step returned ok.
12. *Error:* per Section H; integrity errors always carry the engine remedy ("run staging clean and re-add").
13. *Advanced:* part grid, per-replica file_id, next_part, updated_at (all columns of `upload_job`), publish_stats JSON.
14. *Backend:* `job_list/show`, `job_start(job_id)`, `job_cancel`, `job_retry`.
15. *State deps:* `JobEvent` stream (K.5) — the UI never invents states; it renders engine-emitted ones.
16. *Events:* `JobEvent { job_id, release_id, object_id, replica_index, state, next_part, bytes_uploaded, error? }`.

**MV-S10 Jobs list**
1. *Purpose:* all upload jobs with states; resume point after app death.
2. *User type:* both.
3. *Layout:* list grouped by release; state chip + short error.
4. *Components:* rows ("#12 The Wolves — obj-1/r0 — uploading_parts — 62%"), pull-down refresh.
5. *Primary:* row tap → MV-S9.
6. *Secondary:* "Retry all pending" (Advanced; loops `publish_staged(None)` semantics = publish all pending), "Clean finished" (`jobs clean` deletes `verified` rows).
7. *Inputs:* none.
8. *Defaults:* order by id.
9. *Loading:* skeleton rows.
10. *Empty:* "No upload jobs."
11. *Success:* n/a.
12. *Error:* row-level error text from `upload_job.error`.
13. *Advanced:* filter by state; per-row file_id.
14. *Backend:* `job_list`, `job_clean`.
15. *State deps:* `JobEvent`.
16. *Events:* `JobEvent`.

**MV-S11 Nostr (discovery fabric)**
1. *Purpose:* show the fabric identity and publish the signed bootstrap; per-relay health.
2. *User type:* advanced.
3. *Layout:* status card (npub truncated, publisher_id, "shard 7 of 16"), relay list (url, tier shard/root, last ok, fails), action "Publish bootstrap".
4. *Components:* relay rows from `nostr_relay_state`; quorum result line from `publish_fabric` report (`all_ok()` → "fabric publish ok" else "partial (retriable, never fatal)").
5. *Primary:* Publish bootstrap → `nostr_publish()` (also runs automatically after every publish — the UI must show that it is automatic).
6. *Secondary:* copy npub; open relay url (external).
7. *Inputs:* none (relay pool editable in config via FFI).
8. *Defaults:* relay pool = the 6 defaults in `default_relay_pool()` (damus, nos.lol, nostr.wine, primal, nostr.band, offchain.pub).
9. *Loading:* per-relay publish progress.
10. *Empty:* "No relay results yet."
11. *Success:* per-relay ✓/✗ + "ok/partial".
12. *Error:* per-relary ✗ with detail; never blocks publishing (engine contract).
13. *Advanced:* everything (whole screen is Advanced).
14. *Backend:* `nostr_publish`, `nostr_status` (shard, shard/root relay sets, relay states).
15. *State deps:* identity (nostr seed), nostr.enabled.
16. *Events:* `NostrPublishState`.

**MV-S12 Diagnostics (Doctor)**
1. *Purpose:* the self-check surface; mirrors `doctor()` exactly.
2. *User type:* advanced.
3. *Layout:* check list with ✓/✗: crypto KAT, FTS5, verified channels (n), nostr relays tracked (n), disk free, telegram configured.
4. *Components:* rows + "Run again".
5. *Primary:* Run doctor.
6. *Secondary:* export report (text; redaction per Section G).
7. *Inputs:* none.
8. *Defaults:* n/a.
9. *Loading:* KAT ~100 ms.
10. *Empty:* n/a.
11. *Success:* all rows rendered from engine output — the UI adds no interpretation beyond ✓/✗.
12. *Error:* row-level FAIL styling.
13. *Advanced:* whole screen.
14. *Backend:* `doctor()` (K.4 exposes the same checks as a struct).
15. *State deps:* none.
16. *Events:* none.

**MV-S13 Settings tree** — rows per B.1; each leaf screen edits config through `config_get/config_validate/config_save` (full struct, not the CLI whitelist — D4/D10). Every field shows: label, current value, default badge, valid range (from Section E), and "restart publishing required" hint when the value is read at publish start (all publish.* keys) vs live (logging).

### C.2 StreamBridge screens

**SB-S1 Onboarding — Welcome** — mirrors MV-S1 with consumer text ("Stream media from publishers you add. Nothing to join — playback just works."); primary `core.init(data_dir=filesDir/sb-data)`; success → SB-S4 (no session) or Library.

**SB-S2 Telegram sign-in** — identical component flow to MV-S4 (same FFI login API; separate session file per app data dir). After success → "Add your first publisher" (SB-S3).

**SB-S3 Add publisher (import)**
1. *Purpose:* import a signed bootstrap envelope and verify it — `Bootstrap::verify_from_bytes`.
2. *User type:* beginner.
3. *Layout:* bottom sheet with paste field (autofills from share/QR deep link), buttons: Scan QR, Pick file, From URL.
4. *Components:* QR scanner (ML Kit barcode; CAMERA permission requested only when this sheet opens; file-picker image decode alternative always offered), URL field (http/https, 1 MiB response cap — engine `IMPORT_MAX_BYTES`).
5. *Primary:* Import → `publisher_import(bytes)` → success card "Imported publisher {display_name} ({publisher_id})".
6. *Secondary:* "Where do I get this?" inline help (publisher shares an export file/QR from MediaVault).
7. *Inputs:* envelope text/b64, file, URL.
8. *Defaults:* none.
9. *Loading:* verify is local (<100 ms); URL fetch spinner with 15 s timeout (engine reqwest timeout).
10. *Empty:* n/a.
11. *Success:* publisher added (`status='ok'` after first sync; `trust` shown when allowlist gate is on).
12. *Error:* `BadSignature` → "Signature invalid — the code is damaged or not from this publisher"; `UnsupportedMajor/SchemaMismatch` → "This publisher uses a newer app format"; TooLarge; URL >1 MiB → "Response too large" (all Section H).
13. *Advanced:* raw envelope view; import from text with leading/trailing whitespace tolerated (engine trims).
14. *Backend:* `publisher_import`.
15. *State deps:* none for import (verification is offline); sync needs session.
16. *Events:* none.

**SB-S4 Publishers / Discovery**
1. *Purpose:* manage followed publishers and run discovery.
2. *User type:* beginner (list + run), advanced (relays, gate, stale info).
3. *Layout:* publishers list (name, mode chip open/restricted, status ok/stale/failed, last seq), buttons "Check now" (one merged cycle) and per-publisher "Sync".
4. *Components:* fabric card: last cycle result (`records_seen / accepted / rejected, topology ok, root failover used|not`), relay health list, rejected reasons (Advanced, code+detail, max 5 shown like the CLI), stale entries ("newer seq verified previously — keeping last-good state").
5. *Primary:* "Check now" → `discover_and_sync()` (one `run_sync_cycle`: directory scan if enabled → fabric cycle → merge stored bootstraps → parallel sync).
6. *Secondary:* remove publisher (confirm; also `channel leave` Advanced cleanup), "Verify" per publisher (shows mode/status — the CLI's `publisher verify` is the same read).
7. *Inputs:* none.
8. *Defaults:* discovery order `directory-first`, gate `any`.
9. *Loading:* cycle progress lines (directory scanned/accepted; nostr seen/accepted/rejected; per-publisher sync applied count).
10. *Empty:* "No publishers yet. Add one with a publisher code." + primary import button.
11. *Success:* "Sync done — n metadata updates applied, m publisher(s) in Xs" (exact CLI wording).
12. *Error:* per-source, non-fatal: "directory scan failed (retriable)", "fabric cycle unavailable — continuing with stored publishers" (engine wording); publisher failures isolated ("{f} publisher(s) failed (isolated)") — last-good catalog preserved (§18.2).
13. *Advanced:* relay table, allowlist editor, directory channel set, discovery order.
14. *Backend:* `discover_and_sync`, `directory_scan`, `nostr_discover`, `nostr_status`, `publisher_list/remove/verify`.
15. *State deps:* telegram session (sync), nostr.enabled.
16. *Events:* `SyncState { phase, lines[] }`, `LibraryChanged`.

**SB-S5 Library (home)**
1. *Purpose:* browse everything synced; entry to playback.
2. *User type:* beginner.
3. *Layout:* tabs Movies | Series; grid of tiles (no artwork guaranteed — initial-based tile with title + year; poster shown only if a manifest supplies `poster_url` via FFI, D7); search icon → FTS5 search screen; sync status banner ("Library updated 2 min ago • 3 publishers").
4. *Components:* tiles; per-tile badges (resolution from quality: 2160p/1080p/…), sync banner with progress line during a cycle.
5. *Primary:* tile tap → Title detail.
6. *Secondary:* pull-to-refresh = one sync cycle; search (→ `catalog_search(q)`).
7. *Inputs:* search text.
8. *Defaults:* movies+series, sorted by title (engine `ORDER BY primary_title, year LIMIT 100 OFFSET skip` — pagination by 100).
9. *Loading:* skeleton grid.
10. *Empty:* no publishers → import CTA; publishers but empty catalog → "No titles yet — run Check now."; withdrawn-only → they are filtered (`status='active'`).
11. *Success:* n/a.
12. *Error:* DB errors generic; sync failures shown in banner not modal (last-good state).
13. *Advanced:* publisher filter chip row ("All / {publisher names}").
14. *Backend:* `catalog_list(kind, skip)`, `catalog_search(q)`, `sync_state()`.
15. *State deps:* `LibraryChanged`, `SyncState`.
16. *Events:* same.

**SB-S6 Title detail**
1. *Purpose:* everything about one title; entry to Watch.
2. *User type:* beginner.
3. *Layout:* hero row (artwork-or-initial, title, year, runtime if known — engine `runtime` only when `duration_seconds` known, "never invented"), series → episode list (S{n}:E{m} {title}, engine format), movie → quality ladder card.
4. *Components:* stream rows ("MV • {publisher_id}" + description "{resolution} • {codec} • {hdr} • {X.X} GB" — exact `StreamResponse` shape), "Check integrity" (Advanced), publisher attribution line.
5. *Primary:* Watch (single stream) or stream row tap (ladder) → Player.
6. *Secondary:* "Copy stream URL" (Advanced; the loopback `/m/{token}` URL), integrity check → MV-style result card (root match / corrupt records list).
7. *Inputs:* none.
8. *Defaults:* ladder sorted best-first (engine resolution ladder).
9. *Loading:* streams resolve synchronously from DB.
10. *Empty:* title with no active releases → "No playable copies." (withdrawn filtered).
11. *Success:* playback starts (SB-S7).
12. *Error:* stream fetch for missing manifest → 404 semantics; engine offline (no session) → "No Telegram connection — sign in to stream."
13. *Advanced:* integrity report (`verify_release`: record_count, manifest root, computed root, MATCH/MISMATCH verdict, corrupt records); per-release cache actions.
14. *Backend:* `title_detail(title_id)` (meta + episodes), `streams(kind,id)`, `verify_release(release_id)`.
15. *State deps:* manifest_cache rows; session for playback.
16. *Events:* `IntegrityReport`.

**SB-S7 Player**
1. *Purpose:* play a release with real seeking through the engine.
2. *User type:* beginner.
3. *Layout:* standard Media3/ExoPlayer surface; controls overlay; title/episode header.
4. *Components:* player view, buffer indicator, error retry, "Playing via local secure server" caption (Advanced), quality switcher (back to SB-S6 ladder).
5. *Primary:* play/pause/seek (ExoPlayer issues Range requests to `http://127.0.0.1:{port}/m/{token}`).
6. *Secondary:* subtitle button hidden (engine serves none — D7/UNS); "Open in Stremio" (deep-diff: hands the add-on URL to Stremio if installed).
7. *Inputs:* none.
8. *Defaults:* stream chosen = best first.
9. *Loading:* buffering spinner; TTFB metric recorded engine-side.
10. *Empty:* n/a.
11. *Success:* playback.
12. *Error:* ExoPlayer error codes mapped: HTTP 502 → "Couldn't fetch this part of the file (Telegram). Retrying…" (auto-retry with backoff on same range); 404 token expired → re-request streams (new token) seamlessly; 416 → internal error, report.
13. *Advanced:* stats overlay (from Diagnostics feed): mem/disk hits, network fetches, seek latency p50 of last minutes.
14. *Backend:* HTTP `/m/{token}`; `streams()` for token minting (engine `create_session`, TTL `session_ttl_hours` default 12, hard cap 4096 entries).
15. *State deps:* local server running; transport set.
16. *Events:* none (HTTP).

**SB-S8 Connect Stremio**
1. *Purpose:* hand the add-on manifest URL to Stremio and verify.
2. *User type:* beginner.
3. *Layout:* instruction card ("Install this add-on in Stremio"), the URL `http://{advertise_host}:{port}/stremio/manifest.json`, buttons.
4. *Components:* copy button, "Open Stremio" (intent if installed), "Run test" → `stremio_test()` (endpoint + CORS self-check, exact CLI behavior).
5. *Primary:* Copy URL.
6. *Secondary:* Run test (success = "stremio test: all endpoints OK").
7. *Inputs:* none.
8. *Defaults:* advertise_host 127.0.0.1 (LAN users set their device IP in Advanced).
9. *Loading:* test runs ~2 s.
10. *Empty:* server not running → start prompt.
11. *Success:* test all-ok.
12. *Error:* endpoint failure count ("{n} endpoint check(s) failed").
13. *Advanced:* port/bind/advertise host/LAN+token (Section E).
14. *Backend:* `stremio_url`, `stremio_test`.
15. *State deps:* server running.
16. *Events:* none.

**SB-S9 Cache & storage**
1. *Purpose:* disk cache status and control.
2. *User type:* advanced.
3. *Layout:* stats card (disk cache MiB used / quota, memory per-engine share), buttons.
4. *Components:* "Clear cache" (confirm; `DELETE catalog_entry/catalog_fts/catalog_fts_map` = CLI cache clear semantics + disk cache wipe via FFI), "Rebuild search index" (`fts_rebuild`), limits (write config; no hot reload — D4).
5. *Primary:* status view; actions secondary.
6. *Secondary:* as above.
7. *Inputs:* memory/disk MiB fields (validated ranges Section E).
8. *Defaults:* 64/256/1024 MiB per config.
9. *Loading:* clear/reindex spinners.
10. *Empty:* "Cache empty."
11. *Success:* toasts matching CLI wording ("cache cleared", "FTS index rebuilt").
12. *Error:* IO errors inline.
13. *Advanced:* whole screen.
14. *Backend:* `cache_status/clear/reindex`, config save.
15. *State deps:* none.
16. *Events:* none.

**SB-S10 Diagnostics (Doctor / Budgets / Playback)** — three sections in one screen, all Advanced:
- *Doctor:* crypto KAT, FTS5, publishers count, telegram configured, bind address (`{bind}:{port} (lan=…)`).
- *Budgets (§R rule 3):* the exact table the CLI prints — record caches sum ≤ per_engine × engines; download in-flight ≤ workers × part KiB per session; prefetch ≤ head records; disk cache on/off + MiB.
- *Playback (§T):* active engines; cache hits mem/disk; network fetches; duplicate downloads suppressed (singleflight); bytes downloaded/served; prefetch started/aborted (waste); seek latency p50/p95/p99 ms; time-to-first-playable-byte p50. Values only when sampled ("no samples yet" otherwise — engine wording).
Backend: `doctor_struct()` K.4; refresh on demand, never polled faster than 5 s.
## Section D — First-time user walkthroughs

Mandatory steps are **M**; optional are **O**. Each step names the engine operation behind it. No extra onboarding screens exist beyond those listed.

### D.1 MediaVault

**First launch & setup**
1. **M** Launch → Welcome (MV-S1): `init` creates data dir, `config.toml` defaults, `mediavault.db`.
2. **M** Identity create (MV-S2): `identity create` → `pub_…` + fingerprint shown.
3. **M** Back up identity (MV-S3): passphrase → `mv.identitybackup` file via SAF. (Skippable in-session; a persistent banner "Back up your publisher ID" stays until done — identity loss is unrecoverable.)
4. **M** Telegram sign-in (MV-S4): enter api_id/api_hash once (stored in config via FFI), phone → code → 2FA if enabled; `session` file written.
5. **M** Add a metadata channel first (MV-S5): kind=metadata. Engine note: catalog documents and rotation statements are published to the metadata channel.
6. **M** Add ≥1 storage channel (MV-S5): public username or private invite.
7. **O** Verify each channel (`channel verify`) — the publish gate wants verified channels; the UI nudges with a badge, never blocks staging (offline staging needs no transport).
8. **O** Advanced: set copies & spread (`set-policy`, default spread/2).

**Publisher identity restoration (alternative first launch)**
1. **M** Welcome → "I have a publisher backup" → pick file + passphrase → `restore()`.
2. **M** Same Telegram sign-in (session is per-device, not part of the backup).
3. **M** Re-add channels (invites are not in the backup; by-id re-add works for channels the account is still in).

**First publication (end-to-end)**
1. **M** Library → Add media → SAF pick file/folder.
2. **M** Review metadata (MV-S8): parsed fields shown with provenance; edit; confirm.
3. **M** Confirm publish (engine `--yes` equivalent): screen lists channels, copies, estimated encrypted size (`Σ encrypted_size` computable exactly: `record_count × (record_size+16)` minus tail slack) and staging space needed.
4. **M** Watch job (MV-S9): Staging (deterministic) → Uploading (per part) → Verifying (per replica) → Publishing catalog → Discovery. Success card only after each step's engine confirmation (§13.1 ordering: manifest only after replica verification).
5. **O** AI fill-gaps before staging (needs `ai.enabled` + api_key).
6. **O** Prepare-only then publish later from Jobs.

**Interrupted publication recovery**
1. **M** Reopen app after crash/force-stop: Jobs shows the job exactly as journaled (`upload_job` rows survive; sealed objects skip re-encryption — v3.8 §13.1.4 fingerprint skips re-hash).
2. **M** Tap the job → "Resume" → engine re-opens + re-stats each artifact (open/stat always; hash skipped only when the seal fingerprint matches, §13.1.3 rule 4) and retransmits only unacked parts (§9.4.4).
3. **M** If the artifact was modified: engine aborts with an `integrity` error before any transport call; UI shows remedy "staging clean + re-add" (Section H E-6).
4. **O** Advanced: read run stats — resumed parts counted as `resumed_parts_sent`.

### D.2 StreamBridge

**First launch & discovery setup**
1. **M** Welcome → `init`.
2. **M** Telegram sign-in (SB-S2): api_id/api_hash + phone/code/2FA (D3 — implemented in-app via FFI).
3. **M** Add first publisher (SB-S3): scan the publisher's QR, or paste the envelope, or pick the exported file, or URL.
4. **M** "Check now" (SB-S4): discovery + sync; Library fills.
5. **O** Advanced: set directory channel; discovery order; allowlist gate.

**Publisher QR import**
1. **M** Discover → Add publisher → Scan QR (CAMERA permission asked here, first use only).
2. **O** Alternative always offered: "Import from image" (photo picker, decode QR from the image — no camera permission) or paste text.
3. **M** Verified card shows display_name, publisher_id, catalog mode; Import.

**Publisher validation & catalog sync**
1. **M** Automatic at import: 5-step chain in engine (NIP-01 event id → BIP-340 Schnorr → Ed25519 content → key binding → schema checks). Failures show the exact reason class from `FabricReport.rejected` / `verify_from_bytes` errors.
2. **M** Sync applies snapshot + events with publisher-scoped `last_seq`; withdrawn releases disappear from the library.
3. **O** Allowlist mode: newly discovered publishers (not just imported) are accepted only if listed (`accept_publishers="allowlist"`).

**First library browsing**
1. **M** Library tabs Movies/Series; tiles without artwork use initials (D7).
2. **M** Search → FTS5 results.
3. **O** Publisher filter chips (Advanced).

**First stream**
1. **M** Title → Watch → Player. Engine builds a playback engine on demand (LRU-bounded), serves `http://127.0.0.1:{port}/m/{token}`; ExoPlayer seeks trigger real Range requests.
2. **O** Pick a different quality from the ladder (dedup by manifest_hash — §15.6 preserved).

**Stremio setup**
1. **O** Settings → Connect Stremio: copy `http://{advertise}:{port}/stremio/manifest.json`, install in Stremio on the same device, or expose via LAN (Advanced: `lan=true` + token).
2. **O** Run test → "all endpoints OK".

**Streaming recovery**
1. **M** Mid-stream network failure: player surfaces 502 → automatic retry of the same range (engine retry + backoff); UI shows a transient "Reconnecting…" chip, never an error modal unless retries exhaust.
2. **M** App killed mid-stream: reopen → Watch again; new session token minted (old expired by TTL); disk cache makes re-buffering fast (encrypted at rest, key persisted).
3. **M** Publisher offline/channel moved: manifest coordinates fail with refresh errors → stream row marked; integrity check available; sync a fresh manifest (channel migration is handled by manifest-cache freshness — PERF-22).
## Section E — Beginner vs Advanced experience and complete settings mapping

Beginner mode shows only: Telegram sign-in/status, channel add/verify (publisher), add-publisher (consumer), theme, and the primary flows. Everything below is the Advanced surface. Values, ranges and validation are taken verbatim from the config structs (`deny_unknown_fields` in both apps — a typo is a hard config error, so the Android editor must validate before save via the same rules).

### E.1 MediaVault settings (config.toml of the publisher)

Default values come from `DEFAULT_CONFIG` in `apps/mediavault/src/main.rs`; validation from `Config::validate()`.

| Key | What it controls | Default | Valid range / rule | Impact | Restart required? |
|---|---|---|---|---|---|
| `general.data_dir` | where DB/staging/session live | `.` (app sets filesDir/mv-data) | any writable path | relocates all state | app restart |
| `telegram.api_id` | MTProto app id | `0` | integer ≠ 0 | required for any network | restart transport |
| `telegram.api_hash` | MTProto app hash | `""` | non-empty string (secret) | required for any network | restart transport |
| `telegram.session_file` | session file name | `session` | filename | session location | restart transport |
| `publish.record_size_mib` | encryption record size | `1` | **1 \| 2 \| 4** (validate) | bigger = fewer records, larger minimum read; affects every future release | next add (per release) |
| `publish.object_target_bytes` | target encrypted size per object | `1800000000` | > 0; effective target = min(this, upload_part_bytes × 4000) (§9.4.1a) | fewer objects vs Telegram 4000-part cap | next add |
| `publish.distribution_policy` | replica placement | `spread` | `fill-first \| round-robin \| spread` (validate) | how copies spread over channels | next add |
| `publish.replica_count` | copies per object | `2` | ≥ 1 | storage use vs redundancy | next add |
| `publish.upload_part_bytes` | Telegram part size | `524288` | multiple of 1024 that divides 524288 (validate) | parts per object; must not change after staging without re-add (§9.4.1a) | next publish |
| `publish.upload_inflight_parts` | per-object in-flight parts | `3` | **1..=8** (validate) | throughput vs flood risk | next publish |
| `publish.parallel_uploads` | concurrent object streams | `1` | engine treats 1 as the governed path (§13.1.5 rule 2) | >1 is outside the verified envelope — UI pins to 1 with explanation | next publish |
| `publish.upload_global_inflight_requests` | account-wide part sends | `16` | **1..=64** (validate) | central admission budget (§9.6.1) | next publish |
| `publish.upload_channel_inflight_requests` | per-channel part sends | `8` | **1..=16** (validate) | per-channel budget | next publish |
| `publish.verify_full_hash` | full-hash replica verification | `false` | bool | slower, exhaustive verify | next publish |
| `publish.snapshot_interval_events` | events before auto-snapshot | `50` | u64 | catalog snapshot cadence | next publish |
| `publish.keep_staged_days` | staging retention hint | `7` | u64 | staging clean default | on clean |
| `publish.staging_quota_gib` | staging disk quota (MV-101) | `50` | u64, 0 = unlimited | disk bound for staging | next add |
| `nostr.enabled` | discovery fabric publishing | `true` | bool | off = no bootstrap/nostr screens action | immediate |
| `nostr.relay_pool` (+`root_relays`, `shard_count`, `relays_per_shard`, `write_quorum_shard`, `write_quorum_root`, `read/publish_timeout_seconds`, `max_parallel_relays`) | fabric topology | pool = the 6 public defaults; shards/root per engine defaults | URL list (wss:// or mock://) | private deployments pin own relays | next publish/discovery |
| `directory.enabled` / `channel` / `publish_on_release` | Telegram directory registry | `false` / `""` / `true` | channel must be added as kind=directory | extra discovery source | next publish |
| `ai.enabled` … (whole `ai` block) | OpenRouter metadata enrichment | `false`, base_url `https://openrouter.ai/api/v1`, mode `fill_gaps`, timeout 30, retries 2, cache 30 d | strings/u64; `mode` = `fill_gaps \| override` | fills metadata gaps; api_key is a secret | immediate |
| `security.identity_protection` | key file mode | `keyfile` | engine default; treat as fixed in UI v1 | — | — |
| `logging.level` / `redact` | log verbosity / redaction | `info` / `true` | level string | diagnostics detail; redact MUST stay true in UI (Section G) | immediate |

Beginner-visible subset: Telegram sign-in, channel add/verify, theme, backup identity. Everything else sits under Advanced mode.

### E.2 StreamBridge settings (config.toml of the consumer)

Defaults from `Config::default()` impls in `apps/streambridge/src/config.rs`; validation from `validate()`.

| Key | What it controls | Default | Valid range / rule | Impact | Restart required? |
|---|---|---|---|---|---|
| `general.data_dir` | DB + cache dir | `streambridge-data` (app sets filesDir/sb-data) | writable path | — | app restart |
| `telegram.api_id` / `api_hash` / `session_file` | MTProto session | `0` / `""` / `session` | same as MV | required for sync + streaming | restart server |
| `sync.interval_seconds` | watch-loop cadence | `900` | ≥ 60 enforced in watch loop | background refresh frequency | server restart |
| `sync.eager_manifests` | prefetch manifests at sync | `false` | bool | faster first-play vs sync time | next sync |
| `sync.max_publishers_parallel` | parallel publisher fetch pool | `4` | usize (bounded pool) | sync speed vs load | next sync |
| `directory.enabled` / `channel` | directory scan source | `false` / `""` | enabled requires channel (validate) | extra discovery | next cycle |
| `discovery.order` | discovery ordering | `directory-first` | `directory-first \| nostr-first \| nostr-only` (validate) | source priority | next cycle |
| `discovery.refresh_seconds` | (declared) refresh hint | `900` | u64 | — | — |
| `discovery.accept_publishers` | acceptance gate | `any` | `any \| allowlist` (validate) | trust boundary | next cycle |
| `discovery.allowlist` | allowed publisher ids | `[]` | list of `pub_…` | with allowlist mode | next cycle |
| `network.bind` | HTTP bind address | `127.0.0.1` | IP string | loopback default = private | server restart |
| `network.port` | HTTP port | `9750` | u16 free port | player + Stremio | server restart |
| `network.bind_ipv6` | v6 bind | `false` | bool | — | server restart |
| `network.lan` | expose beyond loopback | `false` | **requires `lan_token`** (validate) | security boundary | server restart |
| `network.lan_token` | bearer token for LAN | `""` | non-empty when lan=true (secret) | auth for LAN clients | server restart |
| `network.advertise_host` | host written into stream URLs | `127.0.0.1` | host/IP | what Stremio/player connect to | server restart |
| `download.part_bytes` | Telegram read part size | `524288` | **262144 \| 524288 only** (1 MiB forbidden — MTProto MAX_BODY_SIZE panic, validate) | seek granularity | next engine build |
| `download.workers` | parallel record fetch workers | `4` | **1..=8** (validate) | throughput vs flood | next engine build |
| `download.timeout_seconds` | per-request timeout | `120` | u64 | stall handling | next engine build |
| `playback.head_prefetch_records` | adaptive prefetch cap (0=off) | `2` | u32 | warm-ahead depth; 1 task per release, cancelled on seek (SB-110) | next engine |
| `playback.tail_prefetch_records` | tail warm | `2` | u64 | rewind quickness | next engine |
| `playback.target_buffer_bytes` | buffer target | `33554432` | **≤ 67108864** (validate cap) | startup buffer | next engine |
| `playback.max_concurrent_range_requests` | concurrent range requests | `4` | usize | player parallelism | next engine |
| `playback.session_ttl_hours` | stream token lifetime | `12` | ≥1 enforced | token expiry | server restart |
| `playback.session_idle_timeout_seconds` | idle eviction (declared) | `60` | **[PART] not enforced** — only creation TTL is (D6) | — | — |
| `playback.max_active_engines` | v3.8 LRU engine ceiling | `8` | usize ≥1 | RAM ceiling; evicted engine rebuilds <1 ms (§R) | server restart |
| `cache.memory_mib` | per-engine record cache cap | `64` | usize | per-engine RAM | next engine |
| `cache.memory_total_mib` | v3.8 process-wide cache ceiling | `256` | usize; per-engine = min(memory_mib, total/max_engines) | sum bound (§R rule 1) | server restart |
| `cache.disk_enabled` | encrypted disk record cache | `true` | bool | restart-surviving cache | server restart |
| `cache.disk_mib` | disk cache quota | `1024` | usize (0 disables) | disk usage | server restart |
| `cache.allow_plaintext` | plaintext disk cache | `false` | **never default true (D20)**; startup warning when set | privacy tradeoff | server restart |
| `stremio.addon_id` | Stremio add-on id | `org.mediavault.streambridge` | string | manifest id | server restart |
| `nostr.enabled` | fabric discovery | `true` | bool | discovery source | next cycle |
| `nostr.root_relays` | root relay pool | `[]` = built-in defaults | wss:// URLs | private deployments | next cycle |
| `nostr.trusted_operator` | pin shard-index operator | `""` (accept any with warning) | 64-hex x-only | hardens shard index | next cycle |
| `nostr.shard_relays_override` | pin shard sets | `[]` | list {shard, relays} | fixed deployments (wins over fetched index) | next cycle |
| `nostr.shard_count` | expected shard topology | `16` | u32 | topology check | next cycle |
| `nostr.max_parallel_relays` | parallel relay scans | `8` | usize | discovery speed | next cycle |
| `nostr.read_timeout_seconds` | relay read timeout | `5` | u64 | slow-relay cutoff | next cycle |
| `nostr.max_shard_index_age_secs` | index staleness bound | `2592000` | u64 | freshness gate | next cycle |
| `nostr.subscribe_updates` | persistent SUBs while watching | `true` | bool | instant updates (M11.1) | server restart |
| `nostr.reconnect_overlap_seconds` | SUB reconnect history window | `60` | **1..=3600** (validate) | outage tolerance (SB-105) | server restart |

Beginner-visible subset: Telegram sign-in, add publisher, theme, Connect Stremio. All else Advanced.

Rule for the settings editor: load the TOML through FFI (`config_get` returns the parsed struct + diagnostics), edit fields with the ranges above, save only after `config_validate` passes (the engine's `validate()` is the gate — the UI never writes an invalid file, because `deny_unknown_fields` makes a bad key a load failure on next start).

## Section F — Publishing and streaming status UX (honest states only)

Rule 0: **the UI never fabricates progress and never shows success before the engine confirms it.** Every state, counter and percent below is read from engine state (journal rows, stats snapshots, report structs).

### F.1 MediaVault publish state machine (one job = one object+replica; a release shows all)

| Stage | Engine truth | UI display | Progress source |
|---|---|---|---|
| Preparing | metadata parsed; cutting computed | "Preparing…" indeterminate | stage events |
| Encrypting + staging | `encrypt_and_pack_streaming` per record; object sealed (fsync+0400+tuple) | "Encrypting object k/n — {records_done}/{records_total}" determinate (record counts are exact) | stage events |
| Queued | `upload_job.state='pending'` | "Waiting to upload" | journal |
| Uploading | `state='uploading_parts'`, `next_part`, per-part acks | "Uploading obj k/r m — part x/y • {GB} of {GB}" determinate (bytes from `UploadStatsSnapshot.bytes_uploaded` vs `encrypted_size`) | journal + stats |
| Flood pause | governor cooldown active | amber banner "Telegram rate limit — waiting {s}s (auto)" | stats `flood_events`, governor diagnostics |
| Verifying replica | §9.4.3 size+name+first/last-part hash | "Verifying copy on {channel}…" indeterminate | job events |
| Object verified | `state='verified'` | green check per object/replica | journal |
| Publishing manifest | signed envelope → metadata channel (only after ALL objects verified — §13.1 step 9) | "Publishing catalog…" indeterminate | job events |
| Snapshot + discovery | `publish_snapshot` + nostr bootstrap (automatic) | "Sharing discovery info… {shard acks}/{root acks}" | nostr report |
| Done | all of the above ok | "Published" card with the exact claim list | — |
| Failed | `error` set; state remains for resume | error card per Section H + Retry | journal |

Resumed jobs show "Resuming — {resumed_parts_sent} part(s) already sent were kept".

### F.2 StreamBridge status surfaces

| Area | Engine truth | UI display |
|---|---|---|
| Publisher discovery | `FabricReport` / `DirectoryReport` | line items: "nostr: {seen} seen, {accepted} accepted, {rejected} rejected{, root failover}"; directory: "{scanned} scanned, {accepted} accepted" |
| Catalog sync | per-publisher applied counts; isolated failures; last-good preserved | "Sync done — {n} updates applied, {m} publishers in {t}s"; failures as non-blocking banner |
| Retrieval | record fetches (memory→disk→inflight→network) | player buffering only; per-request detail in Diagnostics |
| Decryption + integrity | AEAD authenticate-before-output per record (§6.3); Merkle triage on demand | no badge during playback (it is inherent); integrity screen shows MATCH/MISMATCH + corrupt record list |
| HTTP streaming | `/m/{token}` 200/206/416/502/404 semantics; HEAD never triggers downloads | player-level states only; 502 → auto retry chip |
| Range retrieval | exact byte ranges, record-aligned fetches, singleflight | Diagnostics: network fetches vs seek count |
| Cache | mem/disk hit counters | Diagnostics counters; never a "cache quality score" |
| Prefetch | adaptive window; aborted on seek | Diagnostics: started/aborted (waste) |
| Replica fallback | shared `ReplicaHealth` (EWMA + circuit breaker) | Advanced: replica states (healthy/cooling/open) |
| Failure & recovery | last-good catalog state on any sync failure (§18.2) | banner "Using last updated library — will retry" |

## Section G — Trust and security UX

| Concept | What the engine actually proves | What the UI may show | What it must NOT show |
|---|---|---|---|
| Publisher identity | Ed25519 key; `publisher_id = pub_ + hex(SHA256(pubkey)[:16])` bound in every bootstrap | publisher name + id prefix (`pub_1234abcd…` truncated), fingerprint match at import | any "trusted/secure" badge merely for having imported |
| Publisher validation | `verify_from_bytes` = signature + key-binding + schema; fabric adds 5-step chain incl. Schnorr + shard topology | "Signature verified" chip with check icon | blanket "verified publisher" after a failed verification |
| Catalog validity | signed Snapshot/Event envelopes; publisher-scoped seq; tombstones | counts + last update time; per-publisher seq | "complete library" claims |
| Media integrity | per-record AEAD authentication before output (wrong bytes never emitted); optional Merkle triage (`verify-release`) | integrity screen verdicts only | a global "integrity verified" badge from mere playback |
| Encryption state | XChaCha20-Poly1305 records; DEK wrapped in manifest envelope; sealed staging artifacts 0400 | "End-to-end encrypted — keys stay on this device" (true by construction: catalog_secret never leaves the device; DEK only in wrapped form) | "zero-knowledge" or similar overclaims |
| Public Telegram storage | objects live in (public or private) Telegram channels; retrieval needs a Telegram session | neutral: "Media is stored on Telegram in encrypted form." | any promise that Telegram "cannot see" content (it sees ciphertext only — say exactly that) |
| Connection status | `is_authorized` (live call), relay states, governor cooldowns | per-surface status chips | inferred "connected" from config alone (D9) |
| Authentication status | session file present + authorized | signed-in as "session •" (no phone number rendering) | displaying phone number |
| Recovery status | journal states; fingerprint skip; ack reconciliation | "Resumed — n parts kept" | "restored completely" before engine verifies |

**Secrets handling (normative for the implementation):**

- Never render: `api_hash`, session contents, identity signing key/catalog secret, DEKs, `lan_token`, AI api_key. Masked fields with reveal-then-rehide; `FLAG_SECURE` on all credential screens (login, api_hash, backup passphrase, LAN token).
- Logs: the engine already redacts (`logging.redact=true` default) — Android logcat must not receive secrets either; FFI layer strips secret fields from any diagnostic string (K.7).
- Diagnostic exports: doctor/report text excludes credential values; exports include config with secrets blanked.
- Notifications: publish notifications show release title + percent, never errors containing credential material; no content on lockscreen beyond "Publishing… {n}%".
- Clipboard: allow copy of public values only (publisher_id, fingerprint, npub, Stremio URL, technical error detail). Never place api_hash/session/passphrase/DEK on the clipboard. Android 13+ clipboard auto-expiry is relied upon, plus a 60 s app-side clear.
- Configuration exports: identity backup is the only export containing key material and it is Argon2id+XChaCha sealed (`mv.identitybackup`); config exports strip `telegram.api_hash`, `ai.api_key`, `network.lan_token`.
## Section H — Errors and recovery (engine-accurate mapping)

Sources: `TelegramError` variants (`crates/mv-telegram/src/error.rs`), `ProtocolError` (`mv-protocol`), pipeline integrity/limit errors (`pipeline.rs`), HTTP status semantics (`mv-http`), config validation strings. "Data safe" means staged artifacts/journal/catalog DB untouched by the failure.

### H.1 Publisher errors

| Engine error | User message | Advanced detail | Data safe? | Progress kept? | Auto recovery | User action |
|---|---|---|---|---|---|---|
| `FloodWait { wait_s }` | "Telegram is rate-limiting. Waiting {wait_s}s, then continuing automatically." | method class, cooldown+jitter, gate shrink; counted separately from retries (not against `max_retries`) | Yes | Yes | engine governor pauses the whole class and resumes | none |
| `SpeedCapped { wait_s }` | "This Telegram account is speed-capped (non-premium). Waiting {wait_s}s." | FLOOD_PREMIUM_WAIT | Yes | Yes | same as FloodWait | none; premium removes cap |
| run exceeds flood budget (64 events, §9.6.2) | warning line "Many rate-limit events this run ({n}) — possible cause: {class}" | persisted in run stats | Yes | Yes | none | consider lowering inflight parts |
| `FileReferenceExpired` | (silent when auto-recovered) | refreshed via `refresh_file_reference` | Yes | Yes | automatic | none |
| `ChannelAccessDenied` | "Telegram denied access to this channel ({label})." | CHANNEL_PRIVATE | Yes | Yes | no | check the channel still exists / account still has access |
| `ChannelJoinLimit` | "This account hit Telegram's channel join limit." | — | Yes | Yes | no | leave unused channels |
| `PartsInvalid` | "Telegram lost the upload session. Restarting this object from part 0 with a new session." | FILE_PARTS_INVALID/FILE_ID_INVALID; idempotent re-send bounds cost ≤ 1 part otherwise (§9.4.4) | Yes | partial (this object restarts; others unaffected) | automatic fresh `file_id` | none |
| `PartMissing { part }` / `UploadPart { code }` / `TruncatedPart` | "Retrying part {p}…" then error card if retries exhausted | per-part retry budget `max_retries` (default 4) under cooldown | Yes | Yes (unacked parts re-sent) | automatic retries | Retry after network restored |
| `NotLoggedIn` | "Telegram session missing — sign in again." | — | Yes | Yes | no | login flow |
| `Network` / `Timeout` | "Network problem — retrying." → error card when exhausted | bounded backoff+jitter | Yes | Yes | retries | check connectivity |
| `Cancelled` | (silent; user-initiated) | — | Yes | Yes | resume anytime | tap Resume |
| Integrity mismatch (§13.1.3 rule 3, before any transport call) | "A prepared file changed after it was sealed. Nothing was uploaded." | on-disk size ≠ staged size / seal tuple changed; zero transport calls | Staging artifacts invalid | job preserved | no | **Staging clean + re-add** (engine remedy string) |
| Part-limit fail-closed (§9.4.1a) | "This file needs more parts per object than Telegram allows (4000). Nothing was uploaded." | `ceil(encrypted_size/upload_part_bytes) > 4000`; names limit + remedy | Yes | no (pre-upload) | no | re-run add (engine remedy: "re-run mediavault add") |
| Validation overflow (cutting arithmetic) | "This file can't be planned with current settings." | checked-arithmetic `Validation` detail | Yes | no | no | adjust record/object settings and retry |
| Storage full / staging quota exceeded (MV-101) | "Not enough space to prepare this file. Free up {needed} or raise the staging quota." | `staging_quota_gib` | Yes | no | no | `staging clean` (dry-run preview) or raise quota |
| Config validation failure | "Setting {key}: {engine message}" | exact `validate()` string | Yes | — | no | fix value in editor (editor prevents this normally) |
| `BadSignature` / `UnsupportedMajor` / `SchemaMismatch` (docs in) | "This publisher file is damaged or from a newer app." | variant detail | Yes | — | no | get a fresh export |
| AI errors (`mv-meta::ai`) | "Metadata service failed: {short reason}" | provider/timeout/HTTP | Yes | — | retry | fix api_key/model or disable |
| Nostr fabric publish partial | "Discovery update partially published — it will be retried automatically and never blocks your release." | per-relay ✓/✗, quorum shard/root, `all_ok()` report | Yes | Yes (manifest already published) | retried by next publish/auto registry update | none (Advanced: relay table) |

### H.2 Consumer errors

| Engine error | User message | Advanced detail | Data safe? | Progress kept? | Auto recovery | User action |
|---|---|---|---|---|---|---|
| No transport (`engine_for`: "no telegram transport") | "Sign in to Telegram to stream." | — | Yes | — | no | login |
| Session token expired (404) | (transparent) new token minted | TTL 12 h; cap 4096 sessions | Yes | — | automatic | none |
| Range 502 (cold-start/mid-range failure) | "Couldn't fetch part of this video. Retrying…" | first-chunk failure → clean 502 before any bytes; mid-range → body abort (never wrong bytes, §16.1) | Yes | playback position kept | player retries same range | none / retry |
| `FileReferenceExpired` during playback | (silent) | refresh path | Yes | Yes | automatic | none |
| `Migrate { dc }` | (silent) | DC migration handled by transport | Yes | Yes | automatic | none |
| `ChannelAccessDenied` during fetch | "This copy is not accessible from your account." | manifest coordinates no longer usable for this session | Yes | — | replica fallback to other locations first | run Check now; verify release integrity |
| All replicas failed | "No copy of this file is reachable right now." | replica health states (EWMA, circuit open-until) | Yes | — | circuit retries after cooldown | try later |
| `SizeMismatch` / corrupt record (AEAD open fails) | "This copy is damaged. Run Check integrity for details." | `IntegrityReport.corrupt_records`; Merkle root match/mismatch | Yes | — | other replicas tried | report to publisher; publisher re-add |
| `MissingMessage { message_id }` | "A piece of this copy is no longer at its original location." | manifest message_id missing on the channel (deleted/moved) | Yes | — | replica fallback to other locations | try another copy; Check now for a fresh manifest |
| Catalog sync failure (any source) | "Library update failed (retrying later) — showing last updated library." | §18.2 last-good; per-publisher isolation | Yes | — | next interval/SUB trigger | none |
| Discovery rejected entry | (Advanced list only) | code + reason, max 5 like CLI | Yes | — | — | none |
| `TooLarge` (envelope >16 MiB; URL >1 MiB) | "That file/URL is too large." | bounds from `MAX_ENVELOPE_BYTES`/`IMPORT_MAX_BYTES` | Yes | — | no | use file import |
| Config validation | same as publisher | — | Yes | — | no | fix value |

### H.3 Never-say-this list (normative)

- Never tell a StreamBridge user to join a channel, open an invite link, or request membership (§0.2, prompt §4.3).
- Never show "Published"/"Verified"/"Synced" before the corresponding engine confirmation.
- Never map an unknown error to "Something went wrong" alone — always attach the engine `detail` string in the expandable technical section (exit-code style `code/kind/detail` retained in Advanced).

## Section I — Performance and diagnostics UX (only real metrics)

### I.1 Publisher (from `UploadStatsSnapshot` + journal + governor diagnostics)

| Metric | Source | Screen |
|---|---|---|
| Parts sent / re-sent on resume / per-part retries / flood events / bytes uploaded | persisted run stats (`publish_stats:{rid}`) | Job detail → Stats (Advanced) |
| Per-object part grid (acked/in_flight/missing) | `upload_job` (`next_part`, `part_acks`) | Job detail (Advanced) |
| Governor cooldown state (flood count, speed-capped count, cooling) | `GovernorDiagnostics` (K.4 exposure) | Job detail banner + Diagnostics |
| In-flight part sends vs budgets (16 global / 8 per channel) | admission counters | Diagnostics |
| Staging usage vs quota (50 GiB default) | staging scan (`staging clean --dry-run` data) | Storage screen |
| Crypto KAT / FTS5 / relays tracked / disk free | `doctor()` | Diagnostics |

### I.2 Consumer (v3.8 §T — `playback_telemetry()` + doctor)

| Metric | Source | Screen |
|---|---|---|
| Active engines (≤ `max_active_engines`=8) | LRU size | Diagnostics |
| Cache hits: mem / disk; network fetches | `RangeStatsSnapshot` | Diagnostics |
| Duplicate downloads suppressed (singleflight followers) | `coalesced_followers` | Diagnostics |
| Bytes downloaded / served | snapshot | Diagnostics |
| Prefetch started / aborted (waste) | snapshot | Diagnostics |
| Seek latency p50/p95/p99 (ms, ring 1024) | `seek_samples` | Diagnostics |
| Time-to-first-playable-byte p50 | `ttfb_samples` | Diagnostics |
| Budget table (§R rule 3): cache sum ceiling; download in-flight ≤ workers × part KiB; prefetch cap; disk cache | doctor computation | Diagnostics → Budgets |
| Relay health per relay (tier, last ok, fails) | `nostr_relay_state` / `nostr::status` | Discover (Advanced) |
| Replica states (EWMA RTT, consecutive failures, circuit open) | `ReplicaHealth` / `replica_health` table | Diagnostics (Advanced) |
| RPC-per-seek ≈ network_fetches / seek samples | derived in-engine wording | Diagnostics caption |

Interface rules: refresh on demand or ≥5 s cadence; every number is engine-sourced; the UI must not offer "boost concurrency" controls beyond the validated ranges (Section E) and must print the engine's clamp/validation message when a user tries an out-of-range value (e.g. workers must stay 1..=8; part_bytes only 262144|524288).

## Section J — Android permission specification (minimum footprint)

### J.1 MediaVault

| Permission/capability | Why | Triggering screen/action | Mandatory? | Alternative without it |
|---|---|---|---|---|
| `INTERNET` | MTProto (Telegram), Nostr relays, OpenRouter | first network op (login) | Mandatory | none |
| `POST_NOTIFICATIONS` (runtime, API 33+) | publish progress/completion notifications | optional toggle in Settings → Notifications on first publish | Optional | app shows progress in-Job screen only |
| `FOREGROUND_SERVICE` + `FOREGROUND_SERVICE_DATA_SYNC` (API 34+ typed) | keep publish upload + `connect` alive while screen is off | starts with the publish job, only while a job runs; notification required | Mandatory for background publishing | publishing only in-foreground (job pauses when app killed — journal makes resume safe) |
| SAF (`OpenDocument`/`OpenDocumentTree`/`CreateDocument`) — **no storage permission** | pick media; save identity backup | Add media; Identity backup | Mandatory action, no permission | none needed (SAF is permissionless) |
| `RECEIVE_BOOT_COMPLETED` | re-attach running job state after device reboot (resume hint, no auto-start of uploads) | boot receiver → Jobs badge only | Optional | none (user opens app) |
| BiometricPrompt (via Keystore, no permission) | optional app lock guarding identity/backup screens | Settings → Security (optional) | Optional | PIN fallback |

Explicitly **not** requested: SMS, Contacts, Call logs, Location, Microphone, broad storage (READ_/WRITE_EXTERNAL_STORAGE, READ_MEDIA_*), Accessibility, Device admin, Camera (no QR in publisher v1), background location, auto-start on boot of uploads.

### J.2 StreamBridge

| Permission/capability | Why | Triggering screen/action | Mandatory? | Alternative without it |
|---|---|---|---|---|
| `INTERNET` | MTProto, relays, local server | login | Mandatory | none |
| `POST_NOTIFICATIONS` (33+) | "local server running" + sync notices | optional; server start | Optional | no persistent notification → server only in-foreground |
| `FOREGROUND_SERVICE` + `FOREGROUND_SERVICE_DATA_SYNC` (34+ typed) | keep the loopback server + watch loop alive during playback/sync | starts with server or sync cycle | Mandatory for background playback/sync | foreground-only usage |
| `CAMERA` (runtime) | scan publisher QR in Add-publisher sheet | only when "Scan QR" tapped, first time | Optional | **Import from image** (photo picker, no permission) or paste/file/URL — always offered |
| SAF (`OpenDocument`) | import bootstrap file | Add publisher → Pick file | no permission | — |
| BiometricPrompt (Keystore) | optional app lock | Settings → Security | Optional | PIN fallback |

Not requested: storage, contacts, location, microphone, SMS, accessibility, device admin. The player needs no permissions (loopback HTTP).

### J.3 Version-specific rules

- API 33+: `POST_NOTIFICATIONS` is a runtime permission; request lazily at first publish/first server start, never at first launch.
- API 34+: foreground services must declare a type (`dataSync` here) and be user-initiated — both services are started only by explicit user actions (Start publish / Start server / sync toggle).
- API 35+ edge-to-edge enforcement: layouts use WindowInsets; no fixed edge paddings.
- Partial photo access (API 34) is irrelevant — SAF `OpenDocument` is used, never the photo library APIs.
## Section K — Rust-to-Android integration requirements

### K.1 Current state (verified)

- No FFI crate exists. The workspace produces two CLI binaries only; libraries (`mv-*`) are ordinary Rust crates.
- `mediavault serve` (publisher JSON API) is an error stub (D5) — Android cannot ride an HTTP API on the publisher side.
- The consumer core already embeds a complete, tested local HTTP server (`mv_http::router`) — the natural player transport on Android.
- Known cross-crate constraint that the FFI layer must respect: **grammers/libsql must initialize SQLite before any rusqlite connection is opened in the same process** (bundled-symbol collision; enforced in every CLI entry point by building the transport first). On Android (single process) this ordering must be guaranteed inside the FFI `init()`.

### K.2 Recommended architecture

One **shared FFI crate `mv-android`** (uniffi or JNI) consumed by both apps, exposing a *core-per-app-instance* model:

```
Kotlin app (Compose UI, SAF, notifications, ExoPlayer)
        │  (UniFFI: async fns + callback interfaces; 1 core object per app)
        ▼
mv-android (new crate)
        ├─ mediavault core: config, identity, telegram staged login, channels,
        │  stage/publish pipeline driver, jobs, staging, nostr, doctor
        └─ streambridge core: config, login, import/sync/discover, serve (mv_http
           on 127.0.0.1), catalog queries, engine/telemetry access, doctor
```

- **Async**: expose `suspend` functions (uniffi async) backed by a dedicated Tokio runtime created inside `init()`; **`run_sync_cycle`-style futures are `!Send`** (they hold a rusqlite `Connection` across awaits) — drive them on a dedicated current-thread runtime via `spawn_blocking`, exactly as `serve --watch` does. This is an engine constraint, not a style choice.
- **Threading**: all SQLite access stays inside Rust (rusqlite `Connection` is `Send` but not `Sync` — the FFI wraps it in a Mutex like `BridgeCore.conn` does).
- **State**: Kotlin holds only view state; durable state stays in the two SQLite DBs + config files + staging dir under the app data dir (process-death safe — K.6).
- **What Kotlin must never implement**: retry, crypto, cutting, caching, prefetch, range logic, governor pacing (constraint 2). Kotlin implements: screens, SAF, notifications, foreground-service lifecycle, player (Media3), QR decode, config editor widgets, deep links.

### K.3 Process/lifecycle model

- Both apps are single-process; the FFI runtime is created in `Application.onCreate()` (after checking the libsql-before-rusqlite ordering inside `init()`).
- The StreamBridge HTTP server runs as a foreground service while enabled (`network.bind=127.0.0.1` default); MediaVault runs a foreground service only while a publish job is active.
- On Android process death: publisher jobs resume from `upload_job` rows (journal) — the UI re-binds job screens from `job_list/show`; consumer catalog/manifests/disk cache persist; playback sessions do not (in-memory) — re-request streams.

### K.4 Required Rust API additions (complete list — nothing here exists yet as FFI)

| # | API (FFI) | Backing (existing or to add) | Notes |
|---|---|---|---|
| A1 | `init(data_dir) -> CoreHandle` | new wiring; enforces sqlite ordering | creates runtime, opens/migrates DB lazily |
| A2 | `config_get/config_validate/config_save` | structs + `validate()` (both apps) | returns parsed struct + per-field errors |
| A3 | `identity_exists/create/show/rotate/backup/restore` | `PublisherIdentity` | rotate returns statement bytes for publishing |
| A4 | `tg_request_code(phone) / tg_sign_in(code) / tg_check_password(pw) / tg_status / tg_logout` | grammers via `LiveTransport` (`request_login_code`/`sign_in`/`check_password` are CLI-only today — **needs a small core addition**: staged-login methods on the transport or a `LoginSession` object) | K.4 gap L1 |
| A5 | `tg_fetch_limits` | `fetch_limits()` | doctor |
| A6 | `channel_add/list/verify/remove/set_policy` + registry-update status | `channel_cmd` logic + `auto_registry_update` | move logic out of CLI main into a lib fn (gap L2) |
| A7 | `meta_parse(filename) -> ExtractedMeta` | `mv_meta::parse_path` | pure function |
| A8 | `ai_extract(filename, no_cache)` | `mv_meta::ai::extract` + cache fn | async |
| A9 | `saf_copy(fd, name, size) -> staging path` | new: copy SAF-provided bytes into the data dir before `stage_path` (pipeline reads real paths) | gap L3 |
| A10 | `stage_add(path, metadata_json?, publish) -> job` / progress events | `pipeline::stage_path` | must emit per-record/per-object progress (today it only prints) — **gap L4: add progress callback channel** |
| A11 | `publish_start(job_id?) / job_cancel(token) / job_retry(id) / job_list / job_show` | `publish_staged`, `CancellationToken`, `jobs_cmd` | `job_show` must return rows + `UploadStatsSnapshot` |
| A12 | `staging_clean(days, dry_run) -> report` | `pipeline::staging_clean` | |
| A13 | `library_list / release_show / catalog_status` | SQL used by CLI | |
| A14 | `withdraw(release_id)` (double-confirm in UI) | `pipeline::withdraw` | |
| A15 | `nostr_publish/status` | `publish_fabric` path, relay states | expose report struct |
| A16 | `directory_publish/status` (publisher) | pipeline fns | |
| A17 | `doctor_mediavault() -> DoctorReport` | `doctor()` — needs **gap L5**: return a struct instead of println strings | |
| A18 | `publisher_import(bytes) / list/show/verify/remove` | `Bootstrap::verify_from_bytes`, `sync::import_bootstrap` | |
| A19 | `discover_and_sync(publisher?) -> cycle report` / event stream | `run_sync_cycle` (**gap L6**: it prints to stdout — refactor into a report struct shared by CLI+FFI) | current-thread runtime |
| A20 | `serve_start(port?, bind?) / serve_stop / serve_status / stremio_url / stremio_test` | `BridgeCore` + `mv_http::router` (move `serve` body into a lib fn) | gap L7 |
| A21 | `catalog_list(kind, skip) / catalog_search(q) / title_detail(title_id) / streams(kind,id)` | store queries + `resolve_streams` | poster read from `manifest_cache` envelope (D7) — **gap L8**: expose `TitleMeta.poster_url` when present |
| A22 | `verify_release(release_id) -> IntegrityReport` | `engine_for` + `verify_release_integrity` | |
| A23 | `cache_status/clear/reindex` | CLI logic + disk-cache wipe (**gap L9**: CLI clear does not touch the disk cache today — FFI must clear both and say so) | |
| A24 | `telemetry_snapshot() -> (RangeStatsSnapshot, alive, seek p50/95/99, ttfb_p50)` | `playback_telemetry()`, `ttfb_p50()` | exists in core |
| A25 | `doctor_streambridge() -> DoctorReport` | doctor body (also println today — same gap L5) | |
| A26 | `governor_diagnostics()` (publisher) | `TelegramGovernor::diagnostics` | needs plumbing to the surface (gap L10) |

### K.5 Event model (FFI → Kotlin)

One callback interface per app core, single subscription, payload structs serializable:

```
MediaVaultEvents {
  JobEvent    { job_id, release_id, object_id, replica_index, state, next_part,
                total_parts?, bytes_uploaded?, error? }         // from journal + engine hooks
  StageEvent  { release_id, object_index, records_done, records_total, sealed }
  RegistryUpdate { phase, shard_acks?, root_acks?, error? }
  TgAuthState { authorized }
}
StreamBridgeEvents {
  SyncState   { phase: idle|directory|fabric|syncing|done|failed, lines[], applied }
  LibraryChanged { }            // after catalog writes
  TgAuthState { authorized }
}
```

Emission points are small additions inside the pipeline/sync loops (gaps L4/L6); they must be additive and never change engine semantics — the CLI behavior stays identical.

### K.6 Durable state vs process recreation (matrix)

| State | Where | Survives process death? | UI consequence |
|---|---|---|---|
| Identity/backup + key | files (0600) | Yes | restore flow only on new device |
| Telegram session | grammers session file | Yes | no re-login after app death |
| Channels | `channel` table | Yes | — |
| Staged objects (sealed 0400) + journal | staging dir + `upload_job` | Yes | Jobs screen resumes; v3.8 fingerprint skips re-hash when unchanged |
| Run stats | `setting` rows | Yes | stats view after crash |
| Publisher DBs / catalog / manifests / disk cache | DBs + cache dir | Yes | library instant after restart |
| Playback sessions | in-memory map | **No** | player re-requests streams (new token) |
| Live engines | in-memory LRU | No (rebuilt <1 ms) | first seek after restart is cold |
| Watch SUB cursors | persisted per relay | Yes | reconnect overlap re-fetches the window (SB-105) |

### K.7 Error mapping across FFI

Every FFI error carries `{ domain, code, kind, detail, retriable }` — mirroring the CLI's `error: code=… kind=… detail=…` contract and exit-code semantics (0 ok / 1 usage / 2 runtime / 3 verification / 4 network / 5 config). Secret-bearing fields are stripped at this boundary (Section G). Section H maps each to UI copy.

## Section L — Visual design and component library

- **Base**: Material 3, dynamic color on Android 12+, with brand fallback: MediaVault accent indigo `#3F51B5`, StreamBridge accent teal `#00897B`; neutral surfaces; no gradients, no oversized illustrations.
- **Typography**: system Roboto; display 28/24 for screens, body 14–16, labels 12–13; tabular figures for byte counters and latencies.
- **Spacing**: 4 dp grid; screen padding 16 dp; card padding 16; list item min height 56.
- **Buttons**: one filled button per screen (primary action); tonal for secondary; text buttons for tertiary; destructive actions in error-colored text buttons inside dialogs only.
- **Cards**: release/tile cards with 8 dp radius; status chips (Staged/Publishing/Published/Withdrawn; ok/stale/failed) with fixed palette (grey/blue/green/red — red only for confirmed failure states).
- **Progress**: determinate linear bars with byte/part labels (publisher); buffering overlay (player); never fake percentages — if no count exists, use indeterminate.
- **Lists**: channel/publisher/job rows with leading icon, two-line text, trailing state chip; FTS5 search results reuse tiles.
- **Empty states**: one icon, one sentence, one action (Section C texts); no marketing copy (§3.3 of the prompt — enforced vocabulary list there).
- **Error components**: inline banner (retryable), error card with expandable "Technical details" (engine `detail` string), dialog only for destructive confirms.
- **Settings controls**: switches for bools, sliders only where a bounded range exists (Section E), text fields with inline validation mirrors of engine rules; every advanced field gets a one-line "what it controls" caption and a "Default" chip.
- **Light/dark**: follow system; both palettes verified for AA contrast (4.5:1 body, 3:1 large).
- **Accessibility**: all interactive elements ≥48 dp; content descriptions for state chips ("Publish job paused, flood wait 30 seconds"); TalkBack order = reading order; no color-only status encoding (chip text always present).
- **Tablet**: Library grids become 3–4 columns ≥600 dp; Title detail becomes two-pane (meta left, episodes/streams right); Settings stays single-pane.
- **Player**: system PlayerSurface (Media3); 16:9 letterbox; overlay auto-hide 4 s; keep screen-on flag while playing.

## Section M — Acceptance criteria (testable)

**Setup**
- A1 Fresh install → Welcome → `init` completes; config.toml + DB exist in app-private dir; no permission dialog shown before a feature needs it.
- A2 Identity create prints `pub_`-prefixed 36-char id and 32-hex fingerprint; backup roundtrip restores to the same publisher_id (wrong passphrase fails with the engine message).
- A3 Telegram login completes phone→code→2FA (2FA screen appears only when the engine reports `PasswordRequired`); session survives app restart (`tg_status` authorized=true without re-login).
- A4 StreamBridge login works without any channel/membership step and the app's copy never contains the words join/invite for consumers.

**Publisher workflow**
- P1 Add file → metadata review shows parsed fields with provenance; editing title/year changes the staged metadata (verify via `library show`).
- P2 Publish of a 1 GB test file: progress bytes shown equal `UploadStatsSnapshot.bytes_uploaded`; per-object/replica rows match `upload_job` states; success card appears only after manifest publish and nostr bootstrap report return ok.
- P3 Kill app mid-upload → reopen → job resumes; UI shows "Resuming — {resumed_parts_sent} part(s) kept"; total re-sent parts ≤ journal missing parts (+1 uncertain part worst case, §9.4.4).
- P4 Mutating a staged artifact mid-publish (test hook) aborts with the integrity message and zero transport calls (§13.1.3 test obligation p01 mirrored in UI test).
- P5 Withdraw requires double confirmation; afterwards Library shows Withdrawn and catalog status counts move.
- P6 Staging clean dry-run lists reclaimable dirs with sizes; clean frees them and never touches jobs in `uploading_parts`.

**Consumer workflow**
- C1 Import publisher by paste, file, URL (success + each failure class of H.2 with exact copy); QR scan path requests CAMERA only on first scan; import-from-image works without CAMERA.
- C2 Check now runs one cycle and Library fills; sync failure keeps last-good library (banner, no data loss).
- C3 Play a synced release: playback starts ≤ first-record time (TTFB recorded); seek produces engine `network_fetches` only for cold records; scrub back into buffered region causes no new network fetch (mem/disk hits increase instead).
- C4 Kill app during playback → restart → Watch again works (new token) without re-login.
- C5 Verify-release on a seeded-corrupt copy reports MISMATCH + corrupt record indices and playback refuses wrong bytes (engine guarantee).
- C6 Local server binds 127.0.0.1 by default; enabling LAN without a token is impossible (editor blocks it — engine validate).
- C7 Cache controls: Clear wipes catalog tables AND the encrypted disk cache (gap L9 closed in FFI); after clearing, a replay of the same title shows network fetches (cache empty), and a second full play of a cold region shows disk hits — the disk cache key survives restart (`disk_cache_key_b64`).

**Role separation / public channels**
- R1 StreamBridge contains no screen, setting, copy or error mentioning channel invites or joining; publisher-side channel UI exists only in MediaVault.
- R2 All playback error copy follows H.2 (no "join the channel" remedies).

**Permissions**
- X1 Manifest requests only: INTERNET, POST_NOTIFICATIONS, FGS+dataSync (+CAMERA for StreamBridge). No READ_MEDIA_*, no storage, no location/contacts/SMS/mic/accessibility.
- X2 POST_NOTIFICATIONS prompted only at first publish/server start; denial degrades to in-app progress without crash.

**Advanced configuration**
- V1 Every setting in Section E is editable in Advanced mode; entering an invalid value shows the engine's validation string before save; `deny_unknown_fields` means the editor never writes unknown keys.
- V2 `download.part_bytes` editor offers exactly 262144/524288; workers slider 1..=8; target buffer slider ≤67108864; record size choices 1|2|4 MiB; part bytes multiple-of-1024-dividing-524288 rule enforced inline.

**Security**
- S1 No secret appears in logcat, exports, notifications, or clipboard (test with automated logcat scan for api_hash/session/token strings).
- S2 Credential screens set FLAG_SECURE; screenshot shows blank in system recents preview.
- S3 Config export strips api_hash/api_key/lan_token; identity backup decrypts only with passphrase.

**Accessibility**
- AT1 TalkBack reads every state chip meaningfully ("Published", "Upload paused, Telegram rate limit, 30 seconds remaining"); all touch targets ≥48 dp; both themes pass AA contrast (4.5:1 body / 3:1 large text); no status is conveyed by color alone (chip text always present).

**Process lifecycle**
- L1 Both apps survive process death with all durable state per K.6; playback session loss is transparent.
- L2 Foreground services stop when their user action ends (publish done / server stopped) — no idle FGS.
## Appendices (required final inventories)

### Appendix 1 — Complete screen inventory

**MediaVault (13):**
| ID | Screen | Mode gate |
|---|---|---|
| MV-S1 | Onboarding / Welcome | both |
| MV-S2 | Identity create | beginner |
| MV-S3 | Identity backup / restore / rotate (rotate: advanced) | beginner+ |
| MV-S4 | Telegram sign-in | beginner |
| MV-S5 | Channels (+ add sheet) | beginner (by-id: advanced) |
| MV-S6 | Library (home) | both |
| MV-S7 | Add media (SAF + ingest) | beginner |
| MV-S8 | Review metadata | beginner (raw JSON: advanced) |
| MV-S9 | Publish job detail | beginner (stats/part grid: advanced) |
| MV-S10 | Jobs list | both |
| MV-S11 | Nostr fabric | advanced |
| MV-S12 | Diagnostics (Doctor) | advanced |
| MV-S13 | Settings tree (publishing/storage/metadata-AI/discovery/telegram) | mixed |

**StreamBridge (11):**
| ID | Screen | Mode gate |
|---|---|---|
| SB-S1 | Onboarding / Welcome | both |
| SB-S2 | Telegram sign-in | beginner |
| SB-S3 | Add publisher (paste/QR/file/URL sheet) | beginner |
| SB-S4 | Publishers / Discovery | beginner (relays/gate: advanced) |
| SB-S5 | Library (home) + Search | beginner |
| SB-S6 | Title detail (episodes / stream ladder / integrity) | beginner (integrity: advanced) |
| SB-S7 | Player (Media3) | beginner (stats overlay: advanced) |
| SB-S8 | Connect Stremio | beginner (LAN/advertise: advanced) |
| SB-S9 | Cache & storage | advanced |
| SB-S10 | Diagnostics (Doctor / Budgets / Playback §T) | advanced |
| SB-S11 | Settings tree (telegram/server/discovery/playback/cache) | mixed |

### Appendix 2 — Rust-to-Android feature mapping (summary of Section A/2)

Every implemented engine capability maps 1:1 to a screen in Appendix 1 via the Section A tables: 30 publisher rows (28 mapped to UI, 2 [PLAN] with no UI by design) and 22 consumer rows (20 mapped, 2 [UNS for now] with mandated no-artwork/no-subtitle states). Advanced-only capabilities preserved: identity rotate, by-id channels, policy settings, admission budgets, prepare-only staging, part grid, run stats, staging dry-run, directory records, relay topology, allowlist gate, LAN token, integrity triage, cache reindex, full §R/§T telemetry. Nothing implemented in the engine is unreachable from the UI; the only intentionally UI-less items are `mediavault serve` (stub, D5) and subtitle assets (nothing populates them).

### Appendix 3 — Permission audit

Final lists (Section J): MediaVault = INTERNET, POST_NOTIFICATIONS (opt), FGS+dataSync, SAF (permissionless), RECEIVE_BOOT_COMPLETED (opt, badge only), BiometricPrompt (opt, permissionless). StreamBridge = INTERNET, POST_NOTIFICATIONS (opt), FGS+dataSync, CAMERA (opt, QR only, image-import alternative), SAF (permissionless), BiometricPrompt (opt). Excluded with reasons: storage APIs (SAF instead), contacts/SMS/call logs (no use), location (LAN setup asks for IP entry, never location), microphone (no voice features), accessibility (no automation), device admin (no MDM features), broad background permissions (FGS dataSync typed, user-initiated only).

### Appendix 4 — Missing FFI/API requirements (consolidated — from K.4)

- **L1** Staged Telegram login (request-code/sign-in/check-password) exposed off-CLI (needed by BOTH apps; StreamBridge has no login command at all — D3).
- **L2** Channel management logic moved from CLI `main.rs` into a callable lib module (incl. `auto_registry_update` status).
- **L3** SAF input ingestion: copy `ContentResolver` stream into the data dir with a size-capped, hash-verified writer before `stage_path`.
- **L4** Progress callbacks from `stage_path`/`publish_staged` (record-level staging, part-level upload) via an event channel; CLI behavior unchanged.
- **L5** Doctor as report struct (both apps) instead of println.
- **L6** `run_sync_cycle` report struct (it currently prints; the serve watch loop needs it too).
- **L7** `serve` start/stop/status as library functions (move `Cmd::Serve` body); graceful shutdown API.
- **L8** Poster/artwork exposure: read `TitleMeta.poster_url`/`background_url` from the cached manifest envelope in `title_detail` (D7: today's `meta()` returns NULLs).
- **L9** Cache clear that also wipes the encrypted disk cache (CLI clear only clears catalog tables today).
- **L10** Governor diagnostics plumbed to the surface for the flood-wait banner.
- Plus every A1–A26 binding itself (UniFFI IDL, Gradle module, CI build for android-aarch64).

### Appendix 5 — Implementation dependencies

| Dependency | Used for | Notes |
|---|---|---|
| Kotlin 2.x, Jetpack Compose, Material 3, Navigation-Compose | all UI | single-activity |
| Media3 / ExoPlayer 3.x | player | Range playback against loopback HTTP |
| UniFFI (or JNI + manual bindings) | FFI | async + callback interfaces |
| Rust toolchain (stable, pinned by `rust-toolchain.toml`) + NDK cross targets (`aarch64-linux-android` etc.) | core build | `--allow-multiple-definition` linker flag REQUIRED for live-telegram builds (rusqlite/libsql sqlite symbol collision — README) |
| grammers (existing dep) | MTProto | session file compat with CLI |
| ML Kit Barcode Scanning | QR decode (StreamBridge only) | optional; zxing-core fallback |
| Coil | any remote artwork if `poster_url` appears (D7) | no local artwork storage |
| DataStore/Preferences | Android-side prefs only (theme, advanced mode, notification opt-in) | never engine config |
| WorkManager | boot badge (MV) | no silent sync scheduling — watch loop lives in FGS |

### Appendix 6 — Prioritized Android development roadmap

| Phase | Scope | Depends on |
|---|---|---|
| A0 (foundation) | `mv-android` FFI crate (A1/A2), Gradle wiring, NDK CI, app skeletons with navigation, theme, advanced-mode toggle | nothing |
| A1 (consumer MVP) | login (L1), import publisher, sync report (L6), Library + Title detail + streams, serve-as-library (L7) + Player — end-to-end streaming from an existing publisher | A0 |
| A2 (publisher MVP) | identity create/backup, staged login, channels (L2), SAF ingest (L3), metadata review, stage+publish with progress (L4), Jobs + resume | A0 |
| A3 (trust + settings) | full Section E editors with validation, Section G hardening (FLAG_SECURE, export scrubbing), notifications, FGS lifecycle polish | A1/A2 |
| A4 (diagnostics) | Doctor structs (L5), Budgets/§T screens, cache screen (L9), integrity triage UI | A1 |
| A5 (discovery depth) | Nostr screens (publisher bootstrap publish + consumer relay health), directory channel config, allowlist gate, Stremio connect + LAN | A4 |
| A6 (hardening) | acceptance suite M sections A1–L2 as automated UI tests, logcat secret scan (S1), TalkBack pass, tablet layouts | all |

### Appendix 7 — Unresolved questions (must be answered before implementation)

- **Q1** Consumer playback reachability: manifest object coordinates (`access_hash`/`file_reference`) were minted by the publisher's account. For **public** channels these resolve for other accounts; for **private** invite channels a consumer who never joined cannot use them (`CHANNEL_PRIVATE`). Decision needed: restrict private-channel publishers to consumers who import+join via the sync path (engine already resolve-or-joins metadata channels), or document that private-channel catalogs are publisher-account-tied. UI copy in this doc assumes public channels work membership-free (matches the tasking prompt) and flags private catalogs as Advanced.
- **Q2** Should StreamBridge's Android package reuse `stremio.addon_id` unchanged (`org.mediavault.streambridge`) so desktop Stremio installs keep working across CLI/app? (Recommended: yes.)
- **Q3** Notification language budget: confirm the exact onboarding copy strings per locale before string freeze (this doc fixes structure, not translations).
- **Q4** Restricted catalogs (bootstrap `catalog.mode="restricted"`): the CLI ignores `--secret` (D8) — secret provisioning must be specced in the core before any restricted-import UI is built. Until then the UI treats restricted mode as import-with-warning "catalog sync unavailable".
- **Q5** Android Keystore wrapping of `identity.key`: the CLI stores a raw keyfile (0600). Wrapping it with Keystore changes the on-disk format — confirm whether identity.key remains CLI-compatible (restore across CLI↔Android) or Android gets a Keystore-only mode with explicit migration.
- **Q6** Battery/doze policy for the watch loop: `sync.interval_seconds` ≥60 is engine-enforced; Android may throttle FGS anyway — accept degraded refresh in doze (interval remains the fallback) or add a user-visible "refresh on app open" guarantee (recommended).
- **Q7** `playback.session_idle_timeout_seconds` is unenforced (D6): either implement idle eviction in core or remove the knob from the Android editor (recommended: remove from editor until enforced).

---

**Final standard restated:** a novice can publish or stream without ever seeing the words manifest, record, DEK, relay, MTProto or part-size; an advanced user can reach every documented engine value, budget, counter and error detail from the two apps above — and nothing in either app claims anything the engine has not confirmed.
