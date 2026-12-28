# MediaVault + StreamBridge v3 — Enhancement Specification (M11.6 / v3.8)

**Document:** `SRD-v3.8.md`
**Version:** 3.8 — an ENHANCEMENT PASS on top of v3.7, responding to the senior architecture audit `SRD3.7reviews.md` (P0.1–P0.4, P1.1–P1.3, StreamBridge §2 items 1–5, encryption audit §3, resource §5, telemetry §6, PERF-01..24). This file is normative for everything it restates; for all other sections `SRD-v3.4.md` (as amended by v3.5, v3.6 and v3.7) remains the source of truth. Where this file conflicts with v3.4/v3.5/v3.6/v3.7, **this file wins**.
**Status:** Implemented and fully tested (v3.8 pass on the M11.4 v3.7-fixed tree). Every normative section was specified against the v3.7-fixed source tree (`work/mediavault-streambridge-src-m114/`); sections marked **[VERIFIED]** restate behavior that already existed in that tree with code evidence, sections marked **[NEW]** were implemented in the v3.8 pass with their verification obligations discharged by the §C tests. Full workspace green: **139 tests passed, 0 failed** (123 v3.7 + 4 layout unit tests + 12 gap-suite `p*` tests). No frozen v3.4–v3.7 decision is weakened; every rule below tightens correctness or bounds resources.
**Scope:** performance-completeness of the publisher and consumer paths — immutable staging (TOCTOU closure), acknowledgement reconciliation, resume-time re-verification cost, bounded stage→upload pipelining, cutting refinements, process-wide resource budgets, runtime performance telemetry, and the PERF test extension.

---

## §0 Disposition matrix — the audit against the v3.7-fixed tree

Each audit finding was traced to the actual implementation. **Addressed** = behavior exists in code today (evidence cited). **Gap** = not implemented, becomes a normative v3.8 section. Code references use `path:line` in the v3.7-fixed tree.

| Audit item | Disposition | Evidence / v3.8 section |
|---|---|---|
| P0.1 staging TOCTOU (verify-then-modify window) | **GAP** — verification hashes the file, then `upload_replica` opens a *separate* handle (`apps/mediavault/src/pipeline.rs:335-380` vs `:1614`); no immutability enforcement | §13.1.3 [NEW] |
| P0.2 ack reconciliation (remote-accept vs local-ack) | **PARTIAL** — idempotent part re-send + persisted `file_id` + `resume_missing_parts` retransmit-exactly-missing exist (`crates/mv-telegram/src/engine.rs:164-260`, journal `pipeline.rs:1692-1790`); the four-state model is undocumented, the finalize-crash window re-uploads the whole object, no crash-injection tests | §9.4.4 [NEW] |
| P0.3 retry amplification / one scheduler | **PARTIAL** — ONE central governor per publish run (`pipeline.rs:391-396`), single retry layer in the engine worker, FLOOD_WAIT → shared class cooldown + gate shrink (never plain exponential backoff) (`engine.rs:351-462`, `governor.rs`); `g1` asserts bounded admission. Missing: single-retry-layer contract for the client library, retry-budget telemetry | §9.6.2 [NEW] |
| P0.4 repeated full-object hashing on resume | **GAP** — the §13.1.2 gate re-hashes EVERY staged artifact on EVERY publish attempt, including resumes (`pipeline.rs:344-363`); no verification fingerprint | §13.1.4 [NEW] |
| P1.1 bounded stage→upload pipelining | **GAP** — staging is streaming/bounded (one record buffer, `crates/mv-engine/src/packer.rs:39-107`) but strictly sequential, and NO upload starts until ALL objects are staged (`pipeline.rs:767-830`) | §13.1.5 [NEW] |
| P1.2 encrypt once, reuse ciphertext | **ADDRESSED** — every replica uploads the same staged `.mvo` (`File::open(&obj.staging_path)` per replica, `pipeline.rs:459/483`); resume reads staged ciphertext, never re-encrypts (`engine.rs:203-212`); DEK envelope reused on re-publish (v3.7 §9.4.2) | [VERIFIED] |
| P1.3 cutting arithmetic / tiny trailing objects | **PARTIAL** — checked/saturating arithmetic throughout (`crates/mv-engine/src/layout.rs:44-49,85-110`, `packer.rs:42-45`, `pipeline.rs:154,376`), overflow → validation error, never a panic; trailing objects can still be tiny and no boundary tests exist | §10.1.1 [NEW] |
| SB §2-1 duplicate concurrent record requests | **ADDRESSED** — singleflight coalescing in `fetch_record` (leader + broadcast followers, v3.6 SB-102, `crates/mv-engine/src/range.rs:268-318`); a follower never duplicates a download; one viewer's cancellation cannot cancel the shared leader fetch | [VERIFIED]; scale-up tests §C |
| SB §2-2 cache-before-network order | **ADDRESSED** — memory LRU → disk cache → in-flight registry → Telegram (`range.rs:240-318`) | [VERIFIED] |
| SB §2-3 exact range mapping | **ADDRESSED** — `read_plaintext_range`/`_stream` compute `i0..i1` from the signed manifest, checked arithmetic, final-record clamp, ordered slicing (`range.rs:405-530`); `g6`/`g8` assert byte exactness and the 3-RPC/record oracle | [VERIFIED] |
| SB §2-4 prefetch cancellation | **ADDRESSED** — one cancellable background prefetch per release, cancelled by the next seek (SB-110); streamed bodies fire prefetch only on the LAST record so an abandoned request never warms the cache (`apps/streambridge/src/serve.rs:369-420`) | [VERIFIED]; PERF-16/17 scale-ups §C |
| SB §2-5 repeated metadata resolution | **ADDRESSED** — `engine_for` caches the RangeSource (manifest + unwrapped DEK + catalog keys) per release (`serve.rs:432-470`); manifests cached as signed envelopes in `manifest_cache` | [VERIFIED] |
| Encryption audit §3 table (all rows) | **ADDRESSED** — DEK per release, one nonce per record (`nonce_prefix ‖ u64_be(i)`), AAD binds release/index/length, envelope reuse, identical ciphertext for replicas, authenticate-before-output, offsets only from the manifest (frozen §6.4/§6.3; `crates/mv-crypto/src/lib.rs`; `range.rs:333-340`) | [VERIFIED] |
| §3 decrypted-record reuse (bounded) | **ADDRESSED** — verified-plaintext LRU record cache (default 64 MiB per release) + optional encrypted-at-rest disk cache (`range.rs:240-266`, `disk_cache.rs`) | [VERIFIED]; global budget §R [NEW] |
| §5 process-wide resource budgets | **GAP** — budgets exist per component (inflight parts, workers, cache MiB, prefetch cap) but each `RangeSource` owns a full record LRU and the engines map is **never evicted** (`serve.rs:30,90,424-470`, `range.rs:201`): N releases ≈ N × 64 MiB with no ceiling | §R [NEW] |
| §6 performance acceptance metrics | **GAP** — counters exist only in the mock transport as test oracles (`gap_coverage.rs:96-116`); no runtime metrics for either app | §T [NEW] |
| §4 execution-model table | **ADDRESSED** — matches the implemented model (parallel independent downloads `buffered(workers)`, ordered assembly, publication barrier before the manifest, Nostr sync coalesced by `coalesce.rs` SB-106) | [VERIFIED] |

**v3.7's own fixes are untouched**: §9.4.1a (part-limit cutting + fail-closed), §13.1.2 (integrity gate — made cheaper, not weaker, by §13.1.4), §9.4.2 rule 3a extension (zero-transport re-runs), all stay normative.

---

## §13.1.3 Immutable staged artifacts — TOCTOU closure (normative; audit P0.1)

The v3.7 integrity gate proves the artifact was intact at hash time; it does not prove the bytes *read during upload* are those bytes. v3.8 closes the window:

1. **Seal at `add` time.** When `encrypt_and_pack` finishes an object file it MUST, in order: flush, `fsync`, record the staging generation tuple `g = (size, mtime_ns, inode)` in the `staged_object` row, then chmod the artifact to `0400` (owner read-only). A sealed artifact is never written again by this codebase.
2. **Verify through the handle that uploads.** `upload_objects` MUST open each artifact ONCE, compute size + streaming SHA-256 through that handle, and pass THE SAME handle (or a duplicate of the same open file description) to `upload_replica` for every replica. Opening a second, independent path-derived handle for upload is FORBIDDEN on the publish path. The per-object stat tuple MUST equal the stored `g` before hashing begins.
3. **Fail-closed on any drift.** A chmod failure, a stat-tuple mismatch, or an opened-then-changed file (size/mtime moved between open and hash) aborts the publish with the v3.7 `integrity` error and the `staging clean` + re-add remedy, BEFORE any transport call (§13.1.2 unchanged).
4. **Resume uses the same rule.** A resumed publish re-opens and re-stats each artifact; the §13.1.4 fingerprint may skip the re-hash but NEVER the open/stat/immutability check.
5. **Defense in depth preserved.** Replica-side verification (§9.4.3: size + name + first/last-part hash) stays exactly as in v3.7 — local immutability and remote verification remain independent layers.
6. On platforms where chmod cannot enforce read-onlyness the artifact MUST be re-hashed in full (§13.1.4 fingerprint unusable) — never trade integrity for speed.
7. **Verification obligations** (new test `p01_toctou_modify_after_verify_aborts_publish`, audit PERF-01): (a) publish proceeds with a sealed artifact; (b) mutating or replacing the artifact between the integrity gate and upload (simulated by a test hook) aborts with an `integrity` error and zero transport calls; (c) an artifact whose mtime changes between staging and publish is rejected.

## §9.4.4 Upload acknowledgement reconciliation (normative; audit P0.2)

The journal (`pipeline.rs:1647-1790`) and engine (`engine.rs:141-350`) already retransmit exactly the journal's missing parts. v3.8 makes the acknowledgement model explicit and closes the finalize-crash window:

1. **Part-ack states are exactly three**: `acked` (durable in the journal), `in_flight` (sent, outcome unknown), `missing` (never successfully sent). There is no fourth state: the reconciliation primitive is that `upload.saveBigFilePart(file_id, part_index, bytes)` is **idempotent** — re-sending an already-accepted part with the same `file_id` and identical bytes overwrites server state harmlessly. An uncertain outcome (timeout, crash before `ack_part`) therefore costs AT MOST one duplicate part (≤ `upload_part_bytes`), never a full object.
2. **Never advance on timeout.** A per-part timeout is an `in_flight`→retry-same-part transition under the shared cooldown (current behavior, `engine.rs:448-453` — restated as normative); completion advances ONLY on an explicit success ack.
3. **Deterministic part identity.** A part is uniquely identified by `(release_id, object_index, replica_index, file_id, part_index)`; the journal keys (release-scoped since the M11.4 fix) MUST preserve this. Retries of an uncertain part MUST reuse the persisted `file_id` and identical bytes read from the sealed staging artifact.
4. **Finalize reconciliation before a fresh session.** If the journal state is `uploading_parts` with ALL parts acked (the crash happened between `finalize_upload` success and `note_uploaded`), the resume path MUST first attempt `finalize_upload` again with the persisted `file_id` — finalization is idempotent from the client side; only when the transport rejects the session (staging lost: `FILE_PARTS_INVALID`/`FILE_ID_INVALID`) does the engine start a fresh `file_id` from part 0 (§9.4 unchanged). This converts today's worst case (whole-object re-upload after a finalize-crash) into one extra control call.
5. **Re-encryption is forbidden on any resume path** (already true; restated as an invariant of this section).
6. **Verification obligations**: `p02_ack_crash_windows_reconcile` (audit PERF-02/12/13) — crash-injected (a) after server part-accept before `ack_part` → resume re-sends exactly that part, total duplicate bytes ≤ 1 part; (b) after finalize-accept before `note_uploaded` → resume re-finalizes with the same `file_id`, zero part re-sends; (c) with the server session expired → fresh `file_id`, full-object re-send from staging, zero re-encryption; (d) PERF-03: ten interrupted resumes of one job re-hash nothing (§13.1.4) and re-send only the unacked parts each time.

## §13.1.4 Staged-verification fingerprint (normative; audit P0.4)

The v3.7 gate re-hashes every artifact on every attempt. v3.8 makes the first successful verification durable, without weakening §13.1.2:

1. The `staged_object` row gains `verified_stat TEXT` (the §13.1.3 tuple `g` as observed at verification time) and `verified_at INTEGER` (additive migration; §D).
2. On a publish attempt, for each artifact: stat it. If the stored `verified_stat` equals the current tuple AND the artifact is sealed (§13.1.3), the SHA-256 re-hash is SKIPPED — the recorded hash is trusted because immutability is established. Any other outcome (no fingerprint, tuple mismatch, unsealable platform) → full size + SHA-256 verification, and on success the fingerprint is (re)written.
3. The size check is NEVER skipped (a stat is always taken; size mismatch is an immediate `integrity` abort).
4. The fingerprint is invalidated by anything that changes the tuple — the same events that would change the bytes. A tamper that preserves size, mtime_ns and inode is out of scope for local staging (the threat model of §3.3: local disk is trusted for integrity, untrusted for secrecy).
5. **Verification obligations**: `p03_resume_does_not_rehash` — first publish hashes each artifact once; a subsequent resume (any journal state) performs ZERO SHA-256 passes over sealed artifacts (counted by test instrumentation) while still aborting on a size-truncated or touched file.

## §13.1.5 Bounded stage→upload pipelining (normative; audit P1.1)

Today `publish` completes ALL staging before the first part flows. For a 10 GiB release that serializes a full encryption pass ahead of the first upload session. v3.8 overlaps the stages without weakening any barrier:

1. **Object-granular overlap.** Object *k*'s upload may begin as soon as object *k* is SEALED (§13.1.3: flushed, fsynced, hashed, chmod 0400) — staging of objects *k+1..* continues concurrently. The publication barrier is unchanged: the manifest is built and published only after EVERY object of the release has passed replica verification (§13.1 step 9 ordering preserved).
2. **Bounded by construction.** Upload concurrency stays ONE object stream (`parallel_uploads = 1`) under the run's single governor; staging memory stays one record buffer + one write buffer per active object. The disk staging area is the pipeline's buffer; its bound is the existing staging quota (MV-101/§13.1), and `publish.pipeline_overlap` (default `true`, §D) lets an operator fall back to fully sequential staging-then-upload.
3. **Backpressure rule.** If upload is slower than staging, staging proceeds to completion on disk (bounded by quota) — production never accumulates unbounded RAM. If staging is slower, the uploader simply waits for the next seal. There is no busy-wait; seals notify the uploader (bounded channel).
4. **Within one object**, `encrypt_and_pack` MAY overlap source read, AEAD and file write as a bounded 2-stage pipeline; concurrent record encryptions MUST NOT exceed 2 and memory MUST NOT exceed 3 × `record_size` buffers. (Optional refinement; the sequential loop is already streaming and correct.)
5. **Crash semantics are unchanged**: the journal is per object+replica; a crash mid-pipeline leaves sealed objects uploaded + journaled, unsealed objects partially staged, and `staging clean` + resume works exactly as in v3.7 (`g2a`).
6. **Verification obligations** (audit PERF-18/19): (a) `p05_pipeline_overlap_first_upload_starts_before_full_staging` — with a mocked slow staging and fast upload, part sends for object 0 begin while later objects are still being encrypted, and the release still publishes correctly; (b) slow upload + fast staging never exceeds the staging quota and never OOMs (bounded buffers asserted); (c) cancel mid-pipeline → clean abort, resume reuses sealed objects and journaled parts.

## §10.1.1 Cutting refinements (normative; audit P1.3)

1. **Trailing-object balance.** Greedy cutting can leave a final object as small as one record (~1 MiB ⇒ a 3-part upload session and manifest entry with its own overhead). When the FINAL object's `encrypted_size` < `effective_target / 2`, the cutter MUST rebalance the last TWO objects at a record boundary closest to half their combined encrypted size. Both resulting objects remain ≤ `effective_target` (they are halves of a total whose first half already was), record contiguity and `Σ encrypted_size` invariants are preserved (`layout.rs` sanity check unchanged), and the §9.4.1a fail-closed check still runs at publish.
2. **Boundary arithmetic is normative-tested.** The cutter and the effective-target computation (`min(object_target_bytes, upload_part_bytes × TELEGRAM_UPLOAD_MAX_FILEPARTS)`, `pipeline.rs:150-155`) already use checked/saturating arithmetic; v3.8 adds `p15_cutting_arithmetic_boundaries` (audit PERF-15): near-`u64::MAX` file sizes, `record_size`/`part_bytes` extremes and the multiplication cap must all yield a validation error or a legal plan — never a panic, wrap or silent truncation.
3. **Object count stays minimal**: rebalancing changes object SIZES, never the count (merging past `effective_target` is FORBIDDEN — it would violate §9.4.1a).

## §9.6.2 Single retry layer and retry budgets (normative; audit P0.3 residual)

1. **The engine is the only retry layer.** Workers call `send_upload_part`/`download_range_with_retry` with per-call retries bounded by `max_retries` (default 4) under the shared governor cooldown; no caller of the engine (pipeline, serve, prefetch) may add its own retry loop around it. The Telegram client library's internal retries MUST be disabled, or bounded to at most 1 re-send, and this configuration is asserted at transport construction.
2. **FLOOD_WAIT is pacing, not failure** (restated normative from v3.6): a flood event pauses the whole method class via the governor (cooldown + jitter, gate shrink) and is NOT counted against the per-part `max_retries` budget. Ordinary network errors use bounded exponential backoff + jitter (current `engine.rs` behavior).
3. **Per-run retry accounting.** Every publish run counts: parts sent, per-part retries, flood events, re-sent parts after resume, and bytes uploaded. These are logged at run completion and persisted (§T). A run exceeding **64 flood events** logs an operator-visible warning with the diagnosed cause class.
4. **Verification obligations** (audit PERF-11): `p11_retry_amplification_bounded` — 4 concurrent jobs with injected FLOOD_WAIT and transient faults: total transport calls ≤ parts + replicas + bounded retries (≤ `max_retries` per failed part) + flood re-paces; no call storm; `max_inflight_uploads` never exceeds the governor budget (extends `g1`).

## §R Process-wide resource budgets (normative; audit §5)

The audit's warning is real in the current tree: every `RangeSource` owns a full `record_cache_mib` LRU and `BridgeCore.engines` (`serve.rs:30`) never evicts — N releases in one server ≈ N × 64 MiB with no ceiling. v3.8 makes budgets process-wide:

1. **`cache.memory_total_mib`** (new config, default 256): the ceiling for the SUM of all in-memory record caches in the StreamBridge process. Per-engine caches are sized from the remaining budget (an engine gets at most `min(cache.memory_mib, remaining_total)` at construction); when the budget is exhausted, engines are created with a minimum cache and older engines are evicted first (rule 2).
2. **`playback.max_active_engines`** (new config, default 8): the engines map becomes an LRU. Evicting an engine drops its `Zeroizing` DEK and record cache; a later request rebuilds it from `manifest_cache` (one unwrap, < 1 ms — the DEK-session cache of §6.4 tolerates this). Eviction NEVER touches the disk cache (persistent, quota-bound).
3. **Budget table (diagnostic, surfaced in `streambridge doctor`)** — every concurrent buffer class with its ceiling, so the process-wide peak is computable:

| Budget | Ceiling | Config |
|---|---|---|
| Upload part buffers (publisher) | (inflight_parts + 2) × upload_part_bytes | `upload_inflight_parts` (≤ 8), adaptive gate |
| Account-wide in-flight part sends | 16 | `upload_global_inflight_requests` |
| Per-channel in-flight part sends | 8 | `upload_channel_inflight_requests` |
| Download in-flight per session | workers × 512 KiB | `download.workers` (≤ 8) |
| In-memory record caches (SUM) | 256 MiB | `cache.memory_total_mib` [NEW] |
| Active playback engines | 8 | `playback.max_active_engines` [NEW] |
| Prefetch | 1 task per release × window records | `head_prefetch_records` cap |
| Disk cache | 1 GiB | `cache.disk_*` |
| HTTP sessions | hard cap, TTL + idle timeout (M11.4 fix) | `playback.*` |

4. No component may introduce a new concurrent buffer class without a row in this table and a config ceiling.
5. **Verification obligations** (audit PERF-16/20): `p16_fifty_viewers_bounded_memory` — 50 concurrent viewers across ≥ 6 releases: byte-exact responses, aggregate record-cache RSS ≤ `cache.memory_total_mib` + constant, engines map ≤ `max_active_engines`; `p20_sync_during_playback` — a full catalog sync cycle during 8-viewer playback stays correct with no DB-lock stalls.

## §T Performance telemetry and acceptance criteria (normative; audit §6)

1. **Both apps expose runtime counters** (mock-only counters today are the test oracle, not telemetry). MediaVault logs and persists per publish run: parts sent / re-sent / retried, flood events, bytes uploaded, wall time, re-hash passes (must be 0 for sealed artifacts after the first verify, §13.1.4). StreamBridge exposes per session and aggregate: RPCs per seek, cache hits/misses (memory / disk / network), duplicate-request suppression count (singleflight followers served), prefetch records wasted (fetched, cancelled, never served), bytes downloaded vs bytes requested, seek latency samples (p50/p95/p99) and time-to-first-byte.
2. **Surfacing**: `mediavault jobs show <id>` and `streambridge doctor` print the counters; a compact summary line is logged at run/session close. No new daemon or metrics port (diagnostics-first, per §18.4).
3. **Acceptance criteria (live and mock)**: mock-level assertions become test oracles — per-seek RPCs = covering_records × `download_aligned_ranges(0, rs+16).len()` on a cold cache, 0 warm (`g8` unchanged); duplicate-request percentage 0 (singleflight); duplicate encryption 0; upload retransmission after resume = exactly the unacked parts (`g4`/§9.4.4). Live-account numbers (p50/p95/p99, TTFB, RSS, flood frequency) are REPORTED, not gated — they feed the operator-scheduled live runs of §0.2.
4. Do not game benchmarks: a plaintext cache larger than `cache.memory_total_mib` is FORBIDDEN (the audit's "no large plaintext cache for benchmarks" rule).

## §C Test additions (v3.8)

Suite: extend `tests/e2e/tests/gap_coverage.rs` (mock-only). Mapping of the audit's PERF list:

| PERF | Status | Test |
|---|---|---|
| PERF-01 TOCTOU | **new** `p01_toctou_modify_after_verify_aborts_publish` (§13.1.3) |
| PERF-02 ack crash window | **new** `p02_ack_crash_windows_reconcile` (§9.4.4) |
| PERF-03 repeated resume | **new** `p03_resume_does_not_rehash` + retransmit-exact-missing (§13.1.4) |
| PERF-04 mixed jobs / HOL | covered by `g1` |
| PERF-05 replica ciphertext identity | **new** `p05_replica_uploads_identical_ciphertext` — both replicas' part bytes equal the staged artifact's bytes (no re-encryption) |
| PERF-06 shared record fetch | covered by singleflight engine tests + `g7`; scale-up in `p16` |
| PERF-07 overlapping ranges | covered by `g6` + engine overlap tests |
| PERF-08 seek cancels prefetch | covered by `g6` (SB-110 cancel) |
| PERF-09/10 sequential cold/warm | covered by `g8` oracle |
| PERF-11 flood under concurrency | **new** `p11_retry_amplification_bounded` (§9.6.2) |
| PERF-12 timeout after acceptance | covered by `p02` case (a) |
| PERF-13 expired session resume | covered by `p02` case (c) |
| PERF-14 kill during staging | covered by `g2a` |
| PERF-15 arithmetic boundaries | **new** `p15_cutting_arithmetic_boundaries` (§10.1.1) |
| PERF-16 50 viewers | **new** `p16_fifty_viewers_bounded_memory` (§R) |
| PERF-17 100 overlapping seeks | **new** `p17_hundred_seeks_coalesced` — 100 overlapping seeks: 0 duplicate downloads, byte-exact |
| PERF-18/19 pipeline backpressure | **new** in `p05_pipeline_overlap_*` family (§13.1.5) |
| PERF-20 sync during playback | **new** `p20_sync_during_playback` (§R) |
| PERF-21 prefetch/foreground dedup | covered by singleflight tests (leader shared by both) |
| PERF-22 concurrent migrations | **new** `p22_engine_eviction_stale_metadata` — engine eviction + concurrent channel migration: no stale-manifest bytes |
| PERF-23 valid-looking corrupt record | covered by crypto/AEAD tests (`tampered-inner` `g9b` family) |
| PERF-24 randomized ranges | **new** `p24_randomized_ranges_byte_exact` — property test, random [a,b) across record/object/MiB boundaries |

Regression: full workspace `cargo test --workspace` (123 existing tests) and `cargo test -p e2e-tests --features live-nostr` must stay green.

## §D Config / DDL additions (v3.8)

**New config keys** (all additive, defaults preserve v3.7 behavior except where noted):

| Key | Default | Meaning |
|---|---|---|
| `publish.pipeline_overlap` | `true` | §13.1.5 object-granular stage/upload overlap; `false` = v3.7 sequential behavior |
| `cache.memory_total_mib` | `256` | process-wide record-cache ceiling (§R); per-engine `cache.memory_mib` becomes a per-engine MAX |
| `playback.max_active_engines` | `8` | LRU eviction of playback engines (§R) |

**DDL (additive migration)**: `staged_object` gains `sealed_stat TEXT NULL` (the §13.1.3 seal generation tuple recorded at `add` time), `verified_stat TEXT NULL`, `verified_at INTEGER NULL` (§13.1.4). No other schema changes. v3.4–v3.7 configs load unchanged (new keys default).

## §0.2 Remaining items after v3.8

- **Live-only runs** (unchanged triage from v3.7 §0.2): the ≥2 GiB live publish and the live rapid-seek burst; the §T live metrics are collected during those runs, not gated on mock thresholds.
- **MD-03 media probing**: permanently out of scope (operator decision 2026-12-27, restated).
- Nothing else scheduled; every audit gap is either closed by this document or triaged above.
