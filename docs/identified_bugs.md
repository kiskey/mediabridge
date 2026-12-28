# identified_bugs.md — M11.4 test-pass findings → v3.7 (M11.5) resolution — 2026-12-27

**Original scope:** test suites only (gap-coverage suite, 11 tests, G1–G9 of
`TEST_SCENARIO_REVIEW_M11_4.md`). The three defects below were found by running
those tests against the m114 sources.
**Resolution pass (this document, updated):** all three defects are **FIXED** in
the v3.7 (M11.5) pass, with regression tests; normative text in
`docs/SRD-v3.7.md` (§9.4.1a, §13.1.2, §9.4.2 rule 3a extension). No unfixed
issues remain from the test pass.

**Final verification (post-fix):** full workspace `cargo test --workspace` →
30/30 test binaries ok, **123 passed / 0 failed / 0 ignored** (includes the
previously-ignored BUG-1 evidence test, now unignored and passing);
`cargo test -p e2e-tests --features live-nostr` → 6 passed. Zero regressions.

---

## BUG-1 (major) — FIXED in v3.7 — Objects with >4000 parts published successfully (SRD §9.4/TG-09 violation)

- **Where it was:** `apps/mediavault/src/pipeline.rs` (object cutting) and
  `crates/mv-engine/src/layout.rs` (`cut_objects`) — `cut_objects()` cut ONLY by
  `publish.object_target_bytes`; the 4000 value existed only as a passive field
  in the manifest's `PublishConfigSnapshot` (pipeline.rs:608 in m114).
- **Reproduction (test-pass evidence):** `publish.upload_part_bytes = 1024`,
  `object_target_bytes = 2_097_152_000`, 4.5 MiB source → single object with
  4395 parts → `publish_staged` succeeded with an active manifest.
- **Fix (SRD v3.7 §9.4.1a):**
  1. `mv_protocol::TELEGRAM_UPLOAD_MAX_FILEPARTS = 4000` is now the single
     normative constant; the manifest snapshot carries it (no more literal).
  2. `prepare_release` caps the effective object byte target at
     `min(object_target_bytes, upload_part_bytes × 4000)` before
     `encrypt_and_pack`/`cut_objects`, so cutting produces ≤4000-part objects.
  3. Fail-closed check in `upload_objects` BEFORE any transport call:
     `ceil(encrypted_size / upload_part_bytes) > 4000` → error naming the limit
     and the remedy (`re-run mediavault add`), zero transport calls. Covers
     staging produced by older binaries or a part-size config change after `add`.
- **Regression test:** `g5_part_count_limit_enforced_by_cutting_and_fail_closed_at_publish`
  (unignored, passing): 4.5 MiB @ part 1024 → ≥2 objects, all ≤4000 parts,
  publish OK; part-size shrink after staging → pre-upload failure, zero calls.

## BUG-2 (minor) — FIXED in v3.7 — Staged artifact integrity not re-checked before upload starts

- **Where it was:** `publish_staged_one`/`upload_objects` never re-verified the
  staged files against the persisted `object_sha256`/`encrypted_size`; truncated
  or unreadable artifacts aborted only DURING upload (after ~5–7 transport
  calls began).
- **Fix (SRD v3.7 §13.1.2):** `upload_objects` now verifies EVERY staged
  artifact (streaming SHA-256 + size vs the staged_object rows) BEFORE any
  transport call. Mismatch/unreadable → abort with an `integrity`-naming error
  and the remedy (`mediavault staging clean` + re-add); zero transport calls.
  Replica-side §9.4.3 verification is unchanged and complementary.
- **Regression test:** `g2b_truncated_or_unreadable_staged_artifact_aborts_publish`
  (tightened): both cases now assert ZERO transport calls and `integrity`
  error text (previously accepted mid-upload aborts as document-level
  fail-closed).

## BUG-3 (minor) — FIXED in v3.7 — Completed publish re-run re-sent aux documents (2+ transport calls)

- **Where it was:** `finish_publish` unconditionally rebuilt + re-uploaded the
  manifest doc (`journal.reset_for_fresh_publish("manifest", 0)`), and
  `publish_snapshot` re-sealed + re-uploaded the snapshot on every call. Root
  causes of non-determinism: fresh `created_at`/`published_at` timestamps AND
  `wrap_dek`'s RANDOM wrap nonce on every call (a rebuilt manifest was never
  byte-identical), plus the §11 hash-convention subtlety (the release row
  stores the DECLARED hash — signed manifest with the hash field still empty —
  not the post-embedding envelope hash).
- **Fix (SRD v3.7 §9.4.2 rule 3a extension):**
  1. On a completed re-run (`release.status='active'`), the rebuilt manifest
     reuses the STORED `published_at` and STORED `dek_envelope` → byte-identical
     manifest → same declared `manifest_hash` → the manifest upload is SKIPPED
     (zero transport calls); `insert_release` runs idempotently. A genuinely
     changed manifest re-publishes as before. Crypto untouched (no deterministic
     nonce; the same DEK is carried in its original envelope).
  2. `publish_snapshot` skips via a catalog-state fingerprint (SHA-256 over the
     snapshot entries, seq excluded), stored in `setting 'snapshot_state_hash'`
     ONLY after a successful upload, and bound to the CURRENT metadata-channel
     invite — a channel migration (§12.7 MIGRATION RULE) always re-publishes to
     the new channel. The skip runs BEFORE `next_seq()`, so skipped re-publishes
     never burn a catalog seq.
- **Regression tests:** `g4_cancel_mid_publish_resumes_incrementally` (tightened
  to ZERO upload calls + no new documents on the completed re-run) and the
  existing `metadata_channel_migration_rewinds_cursor` (caught the first, naive
  skip that ignored channel migration — fixed by the invite-bound fingerprint;
  the migration test is green again).

## Verified-good areas (from the test pass; unchanged by the fixes)

- Concurrent multi-job admission + fairness (G1), concurrent sync cycles (G9a),
  batch atomic rollback (G9b), cancellation + incremental bitmap resume (G4),
  per-seek RPC oracle (G8), 8-viewer concurrency (G7), rapid-seek burst (G6),
  kill-during-staging fail-closed + orphan reclaim (G2a), staging IO faults (G3).

## Remaining out-of-scope items (per operator decision / review triage)

- Live-only runs (need an operator Telegram session): MV-01 ≥2 GiB live publish;
  G6 live rapid-seek variant. Recorded as operator-scheduled in SRD v3.7 §0.2.
- MD-03 media probing: permanently OUT OF SCOPE (operator decision, 2026-12-27);
  not scheduled, no SRD requirement.
