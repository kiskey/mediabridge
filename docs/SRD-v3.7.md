# MediaVault + StreamBridge v3 — Enhancement Specification (M11.5 / v3.7)

**Document:** `mediavault-streambridge-requirements-v3.7.md`
**Version:** 3.7 — an ENHANCEMENT PASS on top of v3.6. This file is normative for everything it restates; for all other sections `SRD-v3.4.md` (as amended by v3.5 and v3.6) remains the source of truth. Where this file conflicts with v3.4/v3.5/v3.6, **this file wins**.
**Status:** Implemented and fully tested (2026-12-27). Baseline: the M11.4 source tree + the M11.4 test-suite pass (gap-coverage suite, 11 scenarios). All three defects found by that pass (BUG-1/2/3 in `identified_bugs.md`) are fixed in this pass with regression tests. Full workspace green: 30/30 test binaries, **123 tests passed, 0 failed, 0 ignored** (112 pre-existing + 11 gap-coverage), plus the feature-gated `live-nostr` suite (6 tests) green.
**Scope:** publisher-path correctness hardening only. No frozen v3.4/v3.5/v3.6 decision is weakened; every rule below tightens §9.4.1/§9.4.2/§13.1.

---

## §0 Disposition matrix (normative summary)

The M11.4 test pass (`TEST_SCENARIO_REVIEW_M11_4.md` gaps G1–G9 + `identified_bugs.md`) maps to v3.7 status as follows. "Fixed" means code + regression tests landed in this pass; "covered" means the scenario had no missing sub-assertion left in the automated suites.

| ID | Finding (M11.4 test pass) | v3.7 status |
|---|---|---|
| BUG-1 | Objects with >4000 parts published successfully (SRD §9.4/TG-09 violation; limit existed only as a passive manifest snapshot field) | **Fixed** (§9.4.1a) |
| BUG-2 | Staged artifact integrity (size + SHA-256) not re-checked before upload; truncated/unreadable artifacts aborted only mid-upload, after transport calls began | **Fixed** (§13.1.2) |
| BUG-3 | Completed publish re-run re-sent the manifest and snapshot aux documents (non-zero transport calls; §9.4.2 rule 3a covered objects only) | **Fixed** (§9.4.2 rule 3a extension) |
| G1–G9 | Concurrency/fairness, kill-during-staging, disk-IO faults, publisher cancellation, 4000-part boundary, rapid-seek burst, 8-viewer scale, per-seek RPC oracle, concurrent sync + batch rollback | **Covered** (mock suite `tests/e2e/tests/gap_coverage.rs`, 11 tests — all green) |
| MV-01 live variant (≥2 GiB live publish), G6 live variant (rapid-seek burst on a real account) | remain **operator-scheduled** — they require a live Telegram session (same triage as the M11.4 review; see §0.2) |
| MD-03 media probing | **OUT OF SCOPE by operator decision (2026-12-27).** Not a v3.6/v3.7 feature; no requirement is created for it and none is scheduled. |

## §0.1 Response to the M11.4 test pass's findings

1. **The Telegram hard limit is enforced where the data is shaped** — at object cutting (§9.4.1a), not merely recorded in the manifest.
2. **Fail-closed means fail before the first transport call** — the publisher verifies staged bytes against the hashes it persisted at staging time (§13.1.2) before resolving any channel.
3. **Idempotent means zero transport calls, for every document** — objects, manifest and snapshot (§9.4.2 rule 3a extension). The manifest's only non-deterministic inputs (timestamps, DEK wrap nonce) are sourced from the stored release row on a re-run, and the snapshot is skipped by a catalog-state fingerprint bound to the current metadata-channel invite.

## §9.4.1a Object cutting respects the Telegram part limit (normative; BUG-1)

1. `mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS = 4000` is the single normative constant for Telegram's hard multipart limit. The manifest's `PublishConfigSnapshot.telegram_limits_at_publish.upload_max_fileparts` carries this constant (it is no longer a hard-coded literal).
2. `prepare_release` computes the EFFECTIVE object byte target:
   `effective_target = min(publish.object_target_bytes, publish.upload_part_bytes × TELEGRAM_UPLOAD_MAX_FILEPARTS)`
   and cuts objects at record boundaries with that target. An object with encrypted size `E` uploaded with part size `P` occupies `ceil(E / P)` parts, so an object cut under the effective target never exceeds 4000 parts. The CONFIGURED `object_target_bytes` remains what the manifest snapshot records (it is the operator's stated intent; the cut is what honors the limit).
3. **Fail-closed check at publish** (defense in depth): `upload_objects` verifies, BEFORE any transport call, that every staged object satisfies
   `ceil(encrypted_size / upload_part_bytes) ≤ TELEGRAM_UPLOAD_MAX_FILEPARTS`.
   A violation (e.g. the part-size config changed between `add` and `publish`, or the staging was produced by an older binary) aborts the publish with an error naming the limit and the remedy (`re-run mediavault add`). ZERO transport calls may happen in that case.
4. Verification obligations: `g5_part_count_limit_enforced_by_cutting_and_fail_closed_at_publish` — (a) a 4.5 MiB source at part size 1024 (byte cap 4,096,000/object) cuts into ≥2 objects, every object ≤ 4000 parts, publish succeeds; (b) staging at part size 4096 and publishing at 1024 fails pre-upload with a part-limit error and zero transport calls.

## §13.1.2 Staged artifact integrity gate (normative; BUG-2)

1. Before ANY transport call in a staged publish, `upload_objects` verifies EVERY staged artifact against its `staged_object` row: on-disk size must equal `encrypted_size`, and the streaming SHA-256 must equal `object_sha256`.
2. Mismatch or unreadable artifact → the publish aborts with an error that (a) names the staged artifact, (b) says `integrity`, and (c) names the remedy (`mediavault staging clean` + re-add). ZERO transport calls may have been made.
3. This complements (never replaces) the §9.4.3 replica-side fingerprint verification: staging-time hashes guard the PUBLISHER's local bytes; replica verify guards what Telegram actually holds.
4. Verification obligations: `g2b_truncated_or_unreadable_staged_artifact_aborts_publish` — truncated ciphertext and artifact-shadowed-by-directory both abort with `integrity`-naming errors and ZERO transport calls (fail-closed at the TRANSPORT level, not merely at the document level).

## §9.4.2 rule 3a (extension) — fully idempotent completed publish (normative; BUG-3)

A re-run of a COMPLETED publish (`release.status = 'active'`) must make **zero transport calls** and return the stored publication — for the object documents AND the metadata-channel aux documents:

1. **Object documents** (v3.6, unchanged): journal `uploaded_doc` reuse after §9.4.3 verification.
2. **Manifest document**: the rebuilt manifest must be byte-identical to the published one. Its only non-deterministic inputs are:
   - `created_at` / `published_at` — on a re-run these are taken from the stored release row (`published_at`);
   - `encryption.dek_envelope` — `wrap_dek` seals with a RANDOM nonce on every call; on a re-run the manifest reuses the stored `dek_envelope` instead of re-wrapping the DEK (crypto unchanged; the same DEK is simply carried in its original envelope).
   The publish path then compares the recomputed DECLARED manifest hash (§11 convention: SHA-256 of the signed manifest with the hash field still empty, before the hash-embedding re-sign) with the release row's `manifest_hash`; when equal, the manifest upload is SKIPPED (log: `skipping manifest re-upload (§9.4.2 rule 3a)`) and `insert_release` runs idempotently. A genuinely changed manifest (different staged objects/config) re-publishes exactly as before.
3. **Snapshot document**: the catalog STATE (snapshot entries with `seq` excluded) is fingerprinted (SHA-256 over the canonical entries JSON). The skip condition is: the `upload_job` row for `snapshot` is `verified` AND the stored fingerprint setting (`snapshot_state_hash`, value = `<metadata_invite>:<entries_hash>`) matches the current one. The fingerprint is bound to the CURRENT metadata-channel invite: a channel migration (§12.7 MIGRATION RULE) changes the invite and therefore always re-publishes the snapshot to the new channel. The setting is written only AFTER a successful upload, so a failed publish stays a retriable §18.2 state.
4. The snapshot skip runs BEFORE `next_seq()` (which persists the seq increment), so a skipped re-publish never burns a catalog seq.
5. Verification obligations: `g4_cancel_mid_publish_resumes_incrementally` — cancel after 3 part sends aborts; resume retransmits exactly the missing parts from durable staging (never re-encrypting); a further completed re-run makes ZERO upload calls and no new documents on any channel. Existing `metadata_channel_migration_rewinds_cursor` stays green (migration re-publishes the snapshot to the new channel).

## §C Test additions (v3.7)

Suite: `tests/e2e/tests/gap_coverage.rs` (11 tests, mock-only, no live account). Test-only dependency additions in `tests/e2e/Cargo.toml`: `async-trait = "0.1"`, `bytes.workspace = true`.

| Test | Gap / bug | Asserts (summary) |
|---|---|---|
| `g1_concurrent_jobs_fair_progress_and_bounded_admission` | MV-02/TG-13 | 4 concurrent jobs, ONE governor: global inflight ≤ budget; fast jobs not HOL-blocked behind a slow-channel job; all complete |
| `g2a_kill_during_staging_orphan_reclaimed_and_restage_publishes` | MV-04 | job.json missing → publish fail-closed (zero transport calls); `staging clean` dry-run lists / real run reclaims; re-stage publishes |
| `g2b_truncated_or_unreadable_staged_artifact_aborts_publish` | MV-09, BUG-2 | truncated + unreadable artifacts abort with `integrity` errors, ZERO transport calls |
| `g3_staging_path_io_faults_fail_cleanly` | MV-06 | staging occupied by a file → `add` errors clearly; MV-101 quota keeps artifacts |
| `g4_cancel_mid_publish_resumes_incrementally` | MV-11, BUG-3 | mid-publish cancel → incremental bitmap resume (12 MiB big path); completed re-run = ZERO upload calls, no new docs |
| `g5_part_count_limit_enforced_by_cutting_and_fail_closed_at_publish` | TG-09, BUG-1 | cutting respects 4000 parts; post-staging part-size shrink fails pre-upload, zero calls |
| `g6_rapid_seek_burst_byte_exact_with_cancellable_prefetch` | SB-03/SB-110 | 10 overlapping seeks byte-exact; abandoned prefetch cancels promptly |
| `g7_eight_concurrent_viewers_two_releases` | SB-09/X-03 | 8 viewers × 2 releases: byte-exact, parallel yet bounded |
| `g8_per_seek_rpc_count_oracle` | SB-14 | calls/seek = covering_records × `download_aligned_ranges(0, rs+16).len()` (=3 for 1 MiB records); warm = 0; prefetch = 2 × per_record |
| `g9a_overlapping_sync_cycles_converge` | NS-10/X-04 | two concurrent `sync_publisher` cycles on one db: both succeed, catalog intact, cursor monotonic |
| `g9b_tampered_batch_rolls_back_atomically_then_clean_replay_applies` | NS-11/SB-108 | opens-with-correct-key/tampered-inner envelope fails the batch → rollback, cursor/catalog unchanged; clean replay applies |

Regression obligations (existing suites stay green): full workspace `cargo test --workspace` (123 tests) and `cargo test -p e2e-tests --features live-nostr` (6 tests).

## §0.2 Remaining items after M11.5

- **Operator-scheduled live-only runs** (need a real Telegram session, as triaged by the M11.4 review): the ≥2 GiB live publish (closes MV-01's multi-GB caveat completely) and the live rapid-seek burst (G6 live variant). The engine-level behaviors they would exercise are already covered by the mock suite (g6; record-wise streaming boundedness).
- **MD-03 media probing: permanently out of scope** (operator decision 2026-12-27). It is not a defect, not scheduled, and no SRD section requires it.
- Still scheduled otherwise: **none.**

## §D Config / DDL additions (v3.7)

None. No new configuration keys, no schema changes; the `snapshot_state_hash` fingerprint lives in the existing `setting` table (mediavault db), and `TELEGRAM_UPLOAD_MAX_FILEPARTS` is a code constant. v3.4/v3.5/v3.6 configs load unchanged.
