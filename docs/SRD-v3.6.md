# MediaVault + StreamBridge v3 — Enhancement Specification (M11.2)

**Document:** `mediavault-streambridge-requirements-v3.6.md`
**Version:** 3.6 — an ENHANCEMENT PASS on top of v3.5. This file is normative for everything it restates; for all other sections `SRD-v3.4.md` (as amended by `SRD-v3.5.md`) remains the source of truth. Where this file conflicts with v3.4/v3.5, **this file wins**.
**Status:** Implemented and unit/integration-tested (see `IMPLEMENTATION_NOTES.md`, 2026-12-27). Live-protocol verification of the SB-105 reconnect path runs under the `live-nostr` local-websocket integration test; a live Telegram session was deliberately not re-used this pass (credentials were purged by operator request). M11.4 (2026-12-27) closes the §0.2 remainder: true streamed HTTP bodies + client-disconnect propagation.
**Scope:** the transfer-engine, publish-recovery and discovery-responsiveness recommendations from the v3.5 architecture review (`MediaVault_StreamBridgev3.5_SRD_reviews.md`). No frozen v3.4/v3.5 decision is weakened; every rule below tightens or extends §9.4/§9.6/§8.7.6/§14.6/§16.1.

---

## §0 Review disposition matrix (normative summary)

The review's gap IDs map to v3.6 status as follows. "Certified" means the guarantee already existed and is restated as normative; "implemented" means new code + tests landed in this pass; "scheduled" means this SRD records the requirement but no code yet (see §0.2).

| ID | Review recommendation | v3.6 status |
|---|---|---|
| MV-101 | staging quota + cleanup | **implemented** (§13.1.1) |
| MV-102 | duplicate publishing after crash | **implemented** (§9.4.2) |
| MV-103 | source fingerprint validation | **implemented** (§9.4.3, spot-check default + opt-in full) |
| MV-104 | Telegram staging expiration | **implemented** (§9.4.2; fresh-session rule existed, now paired with bitmap retransmit) |
| MV-105 | independent replica state machines | **implemented** (journal is per object×replica; reuse path re-verifies each replica independently) |
| MV-106 | manifest integrity | certified (per-record AEAD + signed manifest + object hashes; unchanged) |
| MV-107 | central adaptive scheduler | **implemented** (§9.4.1 + §9.6.1) |
| MV-108/109 | metadata schema / AI never overrides manual | **certified** (audit: `ExternalId` imdb\|tmdb\|tvdb, extended `ExtractedMeta` fields, per-track technical metadata, and the `Provenance::PublisherConfirmed` guards all existed with tests — no code change) |
| MV-110 | record integrity index | **implemented** (§11.1: `records_merkle_root` + `verify-release` triage) |
| SB-101 | download scheduler | **implemented** (§14.4.1: parallel chunks + parallel record fetch) |
| SB-102 | shared in-flight request dedup | **implemented** (§14.4.2: singleflight + concurrent viewers; true streamed HTTP bodies remain scheduled §0.2) |
| SB-103 | adaptive bounded prefetch | **implemented** (§14.8) |
| SB-104 | authenticated replica failover | certified + **implemented** hardening (§14.6.1) |
| SB-105 | overlapping reconnect cursors | **implemented** (§8.7.6 rule 5) |
| SB-106 | coalescing sync scheduler | **implemented** (§8.7.6 rule 6) |
| SB-107 | per-relay health/timeouts | certified (§8.7.7, unchanged) |
| SB-108 | bounded DB writer | **implemented** (§12.7.1: one transaction + one cursor write per publisher batch) |
| SB-109 | global memory/in-flight budgets | **implemented** for upload (§9.6.1); download side scheduled |
| SB-110 | cancellation propagation | **implemented** for prefetch/seek (§14.8); HTTP client-disconnect propagation remains scheduled §0.2 |

### §0.1 Response to the reviewer's five non-negotiables

1. **One central transfer scheduler per account** — §9.6.1: the governor owns global + per-channel in-flight upload budgets; flood-wait cooldown is a per-class shared state, never per-worker.
2. **Durable encrypted staging** — certified (§13.1 staging directory survives crashes; §9.4.2 makes recovery reuse it instead of re-encrypting).
3. **Independently verifiable records** — certified: per-record XChaCha20-Poly1305 AEAD; the record→object→ciphertext-offset mapping is computable from the signed manifest (`record_first`, `record_count`, `record_wire_size`); no whole-file hash recomputation is needed to verify one record. A Merkle root over record digests is scheduled as a *diagnostic* extra only (§0.2).
4. **Immutable publication generations** — certified: manifest envelopes are hash-addressed and never mutated; a re-publish produces a new manifest hash and a new chained registry event (§8.2/§12.6). The upload_job doc-reuse path (§9.4.2) makes the publisher-side generation switch atomic.
5. **Streaming must be demand-driven** — certified for reads (only covering records are fetched, §14.4); §14.8 adds bounded adaptive prefetch and obsolete-work cancellation.

## §9.4.1 Parallel adaptive multipart transfer (restated; review §2A)

The upload engine is a SINGLE bounded worker pool shared by every object, replica and channel (one implementation; transports expose only part-level primitives `begin_upload` / `send_upload_part` / `finalize_upload`):

1. Parts are read from the staged source strictly in ascending order, skip-reading across already-acked parts; memory is bounded by (in-flight parts + 2) × part size. Never whole-file in RAM.
2. In-flight part sends are bounded by the adaptive gate: start at min(2, `upload_inflight_parts`), grow +1 per 4 acked successes, halve (min 1) on FLOOD_WAIT / FLOOD_PREMIUM_WAIT. `upload_inflight_parts` (1..=8, default 3) is the MAX in-flight, per review's "4–8 initial tuning" note.
3. Every in-flight part holds BOTH admission permits of §9.6.1 for exactly one `upload.save*FilePart` call.
4. Retries are PER PART (individual failed parts, up to `max_retries`), never the whole document. A permanent error aborts the upload and preserves already-acked parts in the journal.
5. Small sessions (≤ 10 MB) use `upload.saveFilePart` + md5 over all bytes (md5 computed in read order by the pipeline); they always run all parts (no resume). Big sessions use `upload.saveBigFilePart` and resume per §9.4.2.
6. The final document coordinates are journaled (`note_uploaded`) BEFORE the engine returns — closing the review's "Telegram has the file but MediaVault crashed before recording the reference" window.

## §9.6.1 Central admission control (restated; review §2B)

The `TelegramGovernor` gains upload ADMISSION CONTROL on top of the §9.6 flood-wait cooldowns:

- `publish.upload_global_inflight_requests` (1..=64, default 16): account-wide in-flight upload-part budget.
- `publish.upload_channel_inflight_requests` (1..=16, default 8): per-channel budget (isolated per channel id).
- A FLOOD_WAIT sets a SHARED cooldown on the whole `UploadWrite` class (all workers pause via `acquire`), halves the adaptive gate, and respects Telegram's requested delay plus the existing jitter — workers never retry independently into the same wall.
- One governor instance is created per publish run and shared across every object and replica of that run.

## §9.4.2 Durable multipart checkpoints + crash-idempotent publish (restated; review §2C/§3, MV-102/104/105)

1. `upload_job.part_acks` is a durable BITMAP, written on every ack (parts ack out of order under §9.4.1). `next_part` keeps the contiguous-prefix view for CLI diagnostics only.
2. On resume, the engine asks the sink for the MISSING parts (`resume_missing_parts`) and retransmits exactly those, ascending, from the durable staging file — never re-encrypting, never re-uploading acked parts.
3. `upload_job.uploaded_doc` (new column) persists the finalized document coordinates. A re-run of a crashed publish: (a) returns the stored document with ZERO transport calls if present; (b) re-verifies the stored replica (head/tail, or full bytes with `publish.verify_full_hash = true`) before trusting it; (c) on verification failure, resets the journal row and re-uploads from staging.
4. Server-side staging loss (mock fault `parts_invalid_on_resume`): `begin_upload` hands back a fresh file_id; the engine detects the id change and retransmits ALL parts from the durable local staging artifact (review §2C: "never re-encrypt an entire video").
5. Upload-session identifiers are persisted per (object, replica) and survive process restarts (`resume_file_id` is DB-backed).

## §9.4.3 Source fingerprint validation (restated; MV-103)

`publish.verify_full_hash = true` (default false) upgrades replica verification from the §9.4 head/tail spot check to a full byte comparison of the staged artifact. The staged object's SHA-256 and size are persisted in `staged_object`/`job.json` at stage time; the verify path compares the downloaded replica against exactly those staged bytes, so a source change mid-publish cannot slip through as a "verified" replica.

## §8.7.6 Consumer fabric discovery — v3.6 additions (SB-105, SB-106)

**Rule 5 (overlapping reconnect cursor).** The persistent root-relay SUB of rule 2 no longer reconnects with `since = now`. Instead:

- On every reconnect the REQ carries `since = now - nostr.reconnect_overlap_seconds` (1..=3600, default 60). Events published during the outage window are therefore re-requested, never silently lost.
- The consumer persists, per relay, the timestamp of the last VERIFIED+followed event it processed (`setting` key `nostr_cursor:<relay_url>`), monotonic (never regresses). The FIRST connect after a restart resumes from `cursor - overlap`, bounding replay while still covering downtime.
- Duplicate suppression is by EVENT ID at two layers: inside each listener task (bounded 8192-entry set) and across relays in the watch forwarder (`SeenEvents`, shared). A re-delivered event triggers nothing.
- The cursor is persisted BEFORE the sync trigger fires, so a crash between trigger and cycle still resumes from that event.

**Rule 6 (coalescing sync scheduler).** The fixed 2-second debounce is replaced by a coalescer (`streambridge::coalesce`):

1. Wait for the first trigger; then extend the window on every new trigger (trailing edge) up to a hard cap of 10 s total (anti-starvation: a continuous stream of updates can never postpone a cycle indefinitely).
2. Triggers carry the affected publisher id; a burst of hundreds of updates coalesces into ONE cycle with the publisher set deduplicated and reported (`watch: coalesced N trigger(s) for M publisher(s)`).
3. Triggers arriving DURING a cycle are preserved for the next cycle (they stay queued; the trigger channel is capacity 64 and forwarders apply backpressure, so no trigger is dropped).
4. The cycle remains the FULL merged discovery+sync (correctness first); SUB delivery stays a latency optimization and `sync.interval_seconds` stays the fallback.

## §14.6.1 Health-aware replica selection (SB-104 hardening)

- ONE `ReplicaHealth` table is shared by every lazy per-release engine in the serving process (a replica failing for one release's viewers is immediately deprioritized for every other release).
- Candidate order is (open-circuit-penalty, consecutive failures, EWMA RTT, manifest order): an expired open circuit becomes a live HALF-OPEN probe (tried, but after never-failed replicas); otherwise the FASTEST replica wins — never a static first-in-manifest order.
- Auth failure still opens the circuit immediately (§14.6 unchanged).

## §14.8 Adaptive bounded prefetch + cancellation (restated; review §7B/§7E, SB-103/SB-110)

1. After a served range, the serving path warms the LRU record cache with the NEXT records behind a cancellable token.
2. The window is adaptive: a request that CONTINUES the previous one (start == previous end) grows the window by one; a seek resets it to 1. Bounded by `playback.head_prefetch_records` (0 = disabled).
3. At most ONE background prefetch task per release; a NEW seek cancels the in-flight prefetch token immediately (an abandoned request never keeps consuming Telegram bandwidth; the engine checks the token between records).
4. Prefetch NEVER blocks a foreground range: the token is cancelled before the next foreground request takes the engine lock.

## §16.1 Correction — 206 Content-Range header (bug fix)

The 206 response's `Content-Range` value was emitted as `bytes s-e-n` (a stray second dash) instead of `bytes s-e/n`. Fixed; a shape test pins the exact wire form.

## §A Config additions (v3.6)

`mediavault` `[publish]`:

```toml
# v3.6 §9.6.1: central admission budgets (in-flight upload parts).
upload_global_inflight_requests = 16   # 1..=64
upload_channel_inflight_requests = 8   # 1..=16
# v3.6 §9.4.3: full staged-artifact comparison on replica verify.
verify_full_hash = false               # (existed; now honored)
```

`streambridge` `[nostr]`:

```toml
# v3.6 §8.7.6 rule 5: reconnect cursor overlap window.
reconnect_overlap_seconds = 60         # 1..=3600
```

`streambridge` `[playback]`:

```toml
# v3.6 §14.8: adaptive prefetch window cap (records); 0 disables prefetch.
head_prefetch_records = 2             # (existed; now honored as the cap)
```

Unknown fields remain denied; v3.4/v3.5 configs load unchanged.

## §B DDL addition (v3.6)

`upload_job.uploaded_doc TEXT NULL` (mediavault; idempotent `ALTER TABLE` migration, no user_version bump). The `nostr_cursor:<relay>` keys live in the existing `setting` table (streambridge). `fabric_seq_hint` moves unchanged.

## Verification obligations (v3.6)

1. `mv-telegram` tests: parallel big upload round-trip; flood-wait absorbed as shared cooldown (upload still completes); bitmap resume retransmits ONLY missing parts (transport-call delta == missing + finalize); crash-after-finalize re-run makes ZERO transport calls; fresh-file-id staging loss retransmits all parts. (All landed.)
2. `mv-telegram` governor tests: global budget bounds cross-channel in-flight; per-channel budgets isolated. (Landed.)
3. `streambridge` tests: coalescer (single trigger window, 300-trigger burst → 1 publisher, max-window cap under a continuous stream, mid-cycle arrivals preserved, closed channel); prefetch window rule (grow/cap/reset/disable). (Landed.)
4. `mv-engine` tests: replica candidate ordering with EWMA + half-open. (Existing failover suite stays green.)
5. `mv-http` test: 206 `Content-Range` exact shape `bytes s-e/n`. (Landed.)
6. `live-nostr` integration: outage-window event is recovered on reconnect with the overlapping cursor, and the re-delivered event is suppressed by id dedup. (Landed: `nostr_reconnect_overlap_covers_outage_window`.)
7. E2E `full_publish_sync_serve_loop` and `parallel_sync_two_publishers_matches_sequential` stay green on the new engine. (Landed.)

## §0.2 Scheduled requirements (remaining after M11.3)

Implemented in M11.3 and removed from this list: MV-101, SB-101, SB-102 (singleflight +
concurrent viewers), SB-108, MV-110, the §11 mock-latency benchmark harness
(`mv-bench`). MV-108/109 were audited and CERTIFIED as already implemented.

Implemented in M11.4 and removed from this list:

- **True streamed HTTP bodies** (SB-102 remainder): `media_handler` streams the
  assembled records to the client AS THEY COMPLETE via an axum
  `Body::from_stream` body — `RangeSource::read_plaintext_range_stream` yields
  each covering record's slice in order (bounded `download.workers` pipeline
  ahead), the FIRST chunk is awaited before the response (cold-start failures
  still return a clean 502), and memory is bounded by the in-flight records
  rather than the whole range. The `ServerCore::read_range_stream` trait method
  defaults to the old materialized path, so non-streaming backends keep
  working. Mid-range failures abort the body (§16.1: never wrong bytes).
- **HTTP client-disconnect propagation** (SB-110 remainder): the response body
  carries a cancel-on-drop guard — hyper drops the body when the client
  disconnects, the guard cancels the read token, and the engine's in-flight
  transport calls stop (the engine already checks the token between records
  and between chunks). An abandoned request never keeps consuming Telegram
  bandwidth, and it never warms the prefetch cache (the adaptive prefetch now
  fires when the LAST record is yielded, so a disconnected client cancels
  instead).

Still scheduled: **none.** The §11 LIVE acceptance runs were executed on
2026-12-27 with an operator-provided session (see docs/LIVE_TEST_M11_4.md):
live MB/s, cold TTFFB, seek cold/warm, memory-bounded publishing, cache-hit
behavior, flood-wait frequency (none at normal usage), singleflight sharing,
mid-body cancellation, corruption self-heal and nostr trigger latency were
all measured on the real Telegram + nostr fabric, and the eight defects that
live pass exposed were fixed with regression tests (IMPLEMENTATION_NOTES,
M11.4.1). The session was purged from the sandbox afterwards.

## §13.1.1 Staging quota + cleanup (restated; MV-101, review §2C)

- `publish.staging_quota_gib` (default 50; 0 = unlimited): `add --stage` fails
  with a clear error when the staging directory would exceed the quota (the
  artifacts are KEPT — the operator decides what to reclaim).
- `mediavault staging clean [--days N] [--dry-run]`: a staged release dir is
  reclaimable when it is PUBLISHED (`release.status='active'`), older than
  `--days` (job.json mtime), or orphaned (no job.json — interrupted staging
  debris). Dry-run lists; the real run deletes staged_object rows with the dirs.

## §14.4.1 Parallel download path (restated; SB-101, review §7A)

1. `download_range_with_retry` precomputes each chunk's contributing interval
   statically (the sequential delivered_end cursor dedup is replaced by
   up-front plan trimming) and fetches the aligned 256/512 KiB chunks with
   BOUNDED parallelism (`download.workers`, 1..=8), assembling IN OFFSET
   ORDER — byte-exactness never depends on completion order. Each chunk keeps
   its own retry + file-reference-refresh loop.
2. `read_plaintext_range` fetches the covering RECORDS with the same bounded
   parallelism (order-preserving `buffered`), so record k+1's download no
   longer waits for record k's assembly.

## §14.4.2 Concurrent viewers + singleflight (restated; SB-102, review §7C)

1. ALL `RangeSource` methods take `&self`; the record LRU and the in-flight
   map are internally synchronized. The serving path NO LONGER serializes
   viewers behind a per-release `tokio::sync::Mutex`.
2. SINGLEFLIGHT: concurrent requests for the same (release, record) share ONE
   download — the first caller becomes the leader; followers subscribe to the
   leader's broadcast result (a subscriber always receives, because the
   leader's send and its deregistration happen under the same map lock that
   the subscriber joined under). Cache hits still short-circuit first.

## §11.1 Record integrity index (restated; MV-110, review §10 "manifest integrity")

- The manifest gains an ADDITIVE optional field `records_merkle_root`
  (hex SHA-256 Merkle root over the per-record CIPHERTEXT digests in manifest
  order; tree rule: SHA-256(left‖right), odd node duplicated with itself,
  single leaf = root, zero records hash the empty string — `mv_protocol::merkle`).
  Auth/integrity remains per-record AEAD; the root is a DIAGNOSTIC that works
  WITHOUT the DEK.
- The publisher computes the root from the staged ciphertext before signing
  (`compute_record_merkle_root`).
- The consumer runs `streambridge verify-release <release_id>`: every record's
  ciphertext is fetched (parallel, disk-cache accelerated), the tree is
  rebuilt and compared against the manifest root; records whose AEAD open
  fails are pinpointed individually. Non-zero exit on mismatch.

## §12.7.1 Batched sync apply (restated; SB-108, review §10)

`apply_publisher_messages` wraps the WHOLE publisher batch in ONE SQLite
transaction with ONE final cursor write (`last_seq`/`last_cursor`/`status`) —
the per-document UPDATE storm collapses to a single commit, and a failed
apply rolls back the batch atomically instead of leaving the publisher
half-updated. Verification (envelope seq scan + signature check) still runs
before any DB write; replay safety is unchanged.

## §B Verification obligations (M11.3 additions)

8. `mv-telegram` mock: `part_delay_ms` / `download_delay_ms` fault knobs for
   deterministic engine benchmarking. (Landed.)
9. `mv-engine`: singleflight coalescing test (two concurrent viewers of one
   record trigger exactly ONE download); release-integrity test (intact
   release matches the root; a corrupted record breaks the root and is
   pinpointed as record 0). (Landed.)
10. `mv-protocol`: Merkle property tests (determinism, order sensitivity,
    odd-dup rule, single-leaf, empty). (Landed.)
11. `mediavault`: staging-clean policy tests (expired/orphaned reclaimed,
    fresh unpublished kept, dry-run deletes nothing, byte accounting). (Landed.)
12. `mv-bench`: upload inflight=1 vs 8 (2.5x at 20 ms/part), download
    workers=1 vs 4, sync-apply batched vs per-row commit (4x). (Landed.)

## §B Verification obligations (M11.4 additions — §0.2 remainder)

13. `mv-engine`: streamed range read — `read_plaintext_range_stream` output
    equals `read_plaintext_range` byte-for-byte (unaligned multi-record range
    AND full file), yields exactly one non-empty chunk per covering record,
    first/last chunks are correctly sliced. (Landed:
    `streamed_range_matches_buffered_and_yields_one_chunk_per_record`.)
14. `mv-engine`: stream cancellation — cancelling the token mid-stream stops
    further record downloads (transport call count freezes). (Landed:
    `stream_cancellation_stops_record_downloads`.)
15. `mv-http`: streamed body over real HTTP — first chunk arrives after ONE
    record delay (TTTFB), not after the whole body; full-body and 206 range
    bytes intact; `Content-Range` shape `bytes s-e/n` pinned on the wire.
    (Landed: `streamed_body_reaches_client_chunk_by_chunk`,
    `range_206_content_range_and_bytes_streamed`.)
16. `mv-http`: client disconnect mid-body cancels the read token within
    seconds of abandoning the transfer. (Landed:
    `client_disconnect_cancels_read_token`.)
17. e2e `full_publish_sync_serve_loop` runs with `E2E_HTTP=1` on the streamed
    handler (full-file byte equality + 206 matrix + cache-hit path).
    (Landed, green.)
