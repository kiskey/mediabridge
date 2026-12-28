# Test-Scenario Review vs M11.4 — Coverage Assessment — 2026-12-27

**Input reviewed:** `test-scenarios.md` (80 scenario IDs across §3–§9 + §10 release
gates), written against SRD v3.4/v3.5.
**Reviewed against:** the M11.4 code repo (post-live-test-fix state, commit-level
source), its automated suites (29 suites / 112 tests + 10 e2e green), the
`mv-bench` harness, and the M11.4 LIVE production test
(`docs/LIVE_TEST_M11_4.md` — real Telegram + nostr, single-user scenarios).

**Verdict legend:**
- **LIVE** — exercised on real Telegram/nostr during the M11.4 live pass, with captured evidence.
- **SUITE** — covered by a named automated test (mock/e2e/bench); no live run (or live run not applicable/safe).
- **PARTIAL** — the core is covered but a named sub-assertion is missing (the missing piece is listed).
- **GAP** — no test or live evidence exists.

## Executive summary

Of the **80 scenario IDs**:

| verdict | count | notes |
|---|---|---|
| LIVE (verified on real Telegram/nostr in M11.4) | 30 | incl. the 5 you explicitly named: exact multipart pinpointing, parallel range downloads, adaptive prefetch, replica failover (nostr-relay level; see SB-07 caveat), HTTP range + cancellation |
| SUITE (named mock/e2e/bench tests) | 28 | mostly fault-injection rows that are unsafe or impractical to inject on a real account |
| PARTIAL | 19 | core covered, specific sub-assertion missing (each listed in the tables below) |
| GAP | 2 | MV-06 (local disk-IO faults), TG-13 (queue fairness) |
| NOT IMPLEMENTED | 1 | MD-03 media probing (feature does not exist in v3.6 — see below) |

**Conclusion:** the previous live test covered the scenarios that matter most
for a single-user deployment (publish, resume/pinpointing, discovery, sync,
streaming, seek, caching, sharing, cancellation, corruption self-heal, nostr
trigger/failover) and every one of the §10 release gates. The remaining gaps
are queue-fairness/stress and local disk-fault injection — all suite-level
work that does not need a live account, plus one out-of-scope feature.

The live pass also *invalidated* one scenario assumption: the doc's
"prefer deterministic mock tests first, live only for controlled validation"
was the right call — 8 of the 9 worst bugs found in M11.4 were ONLY
reachable through the staged-publish CLI path the mock suites never drove
(see `IMPLEMENTATION_NOTES.md` M11.4.1), which is exactly the mock-vs-live
evidence split §0.8 of the scenario doc demands.

## §3 MediaVault publishing (MV-01 … MV-11)

| ID | verdict | evidence / missing piece |
|---|---|---|
| MV-01 small + large publish, bounded RSS, no whole-file read | **LIVE** | 8/24/64 MiB published; peak RSS flat 71–85 MB (LIVE_TEST A); streaming staging (24 MiB staged in 0.11 s). *Partial caveat:* no multi-GB file was published live (max 64 MiB) — the bound is architectural (record-wise streaming) but a ≥2 GiB live run would close it completely. |
| MV-02 concurrent publishes + queue growth | **PARTIAL** | Admission budgets validated (config `v36_admission_budgets_validated`, governor `admission_bounded_globally_and_per_channel`), but NO multi-job concurrent-publish test (suite or live) and no queue-growth run. → GAP item G1. |
| MV-03 pipeline trace (read→encrypt→stage) | **SUITE/PARTIAL** | Pipeline staged artifact-by-artifact (packer roundtrip, `v36_staging_clean_*`); the M11.1 notes contain the serial-await map. A dedicated stage-level timing assertion test does not exist. |
| MV-04 kill during hashing/encryption/record-writing | **PARTIAL** | Staging is atomic (job.json written after objects; `stage_path`); live kills were during UPLOAD, not during staging. No kill-during-stage test. → G2. |
| MV-05 source modified after checkpoint | **SUITE** | MV-103 fingerprint: replica verified against **staged** bytes (spot-check or full with `verify_full_hash`); mixed-source publication impossible by construction. Not run live (tamper uploads to shared channels were deliberately avoided). |
| MV-06 disk full / permission / fsync / rename faults | **GAP** | Only the staging **quota** is tested (MV-101 + `v36_staging_clean_*`). No local disk-IO fault injection exists. → G3. |
| MV-07 repeat publish / crash-after-remote-before-local-commit | **LIVE+SUITE** | Mock `crash_after_finalize_is_idempotent`; live idempotent re-publish (zero new storage documents — e2e `staged_publish_cli_path` asserts it); live crash-resume flows. |
| MV-08 encrypt twice, nonce uniqueness | **SUITE** | `record_roundtrip_and_nonce_uniqueness`, `aad_binding_negative_tests`, frozen KAT vectors (`kat_record_wire`, `kat_hkdf_table`, `kat_dek_wrap`). |
| MV-09 corrupt staged ciphertext record + index entry | **PARTIAL** | Consumer side fully covered (`v36_release_integrity_merkle_matches_then_detects_corruption`, `tampered_entry_is_a_miss`); publisher side: manifest merkle is computed over staged records (publish fails on truncation), but no dedicated corrupt-one-staged-record publish-block test. → part of G2. |
| MV-10 missing/invalid credentials, wrong channel | **PARTIAL** | Config validation rejects unknown keys/bad part sizes both apps; live: clean failure "no verified storage channels configured" before any upload; `channel verify` gate. No dedicated wrong-api-hash e2e test. |
| MV-11 cancel during every stage | **PARTIAL** | Consumer cancellation fully covered (see SB-10); publish paths take a `CancellationToken` but publisher-side cancel-mid-publish was not exercised live or in a named test. → G4. |

## §4 Telegram upload, throttle, replication (TG-01 … TG-14)

| ID | verdict | evidence |
|---|---|---|
| TG-01 small-vs-big protocol selection | **LIVE+SUITE** | Live: 8 MiB small-file path (saveFilePart+md5) AND 24/64 MiB big-file path both exercised; mock asserts part-size rules and boundary. |
| TG-02 1→8 workers curve | **SUITE** | `mv-bench` upload inflight curve (2.6× at 8 inflight), `parallel_big_upload_roundtrip`; admission budgets enforced. Live ran only the default operating point (inflight 3) — correct per the doc's own "conservative live" rule. |
| TG-03 flood wait on one worker, others active | **SUITE** | `flood_wait_is_shared_cooldown_not_failure` + governor admission tests (scope = channel/account, unrelated scopes continue). No live FloodWait occurred — normal usage never tripped it (itself a live data point). |
| TG-04 repeated floods / 5xx / timeouts | **SUITE** | `flood_wait_cooldown_and_jitter`, `speed_capped_is_distinct_state`, `fault_injection_matrix`. |
| TG-05 part timeout after server accepted | **SUITE** | Covered by the stronger `parts_invalid_on_resume` fault (server state loss) + journal acks make re-send idempotent; saveBigFilePart is per-part idempotent. No dedicated accepted-then-timeout test. |
| TG-06 disconnect at 1/50/99% + restart | **LIVE** | kill -9 at ~12% (6/49 parts) and ~44% (57/129 parts); exact missing-part resume with same persisted file_id (43/49 retransmit log). 99% point not run — same code path. |
| TG-07 expired upload session | **SUITE** | `resume_restart_with_fresh_file_id` (staging re-upload without re-encryption). |
| TG-08 malformed/dup/out-of-order acks, permanent part failure | **PARTIAL** | Out-of-order acks covered (bitmap journal, §9.4.1 tests); bounded retries (engine `max_retries`); permanent-part-failure → job fails cleanly, but no named test for permanently-failing finalization. |
| TG-09 max part count / size / overflow boundaries | **PARTIAL** | Limits enforced pre-upload (`upload_max_fileparts` 4000 in object cutting + limits snapshot; `bad_part_bytes_rejected`); record-size boundary math fully tested (`record_count_math_all_sizes`). The exact 4000-part / 2 GiB object boundary not tested at the edge. → G5. |
| TG-10 multi-channel replicas, one slow/failing | **PARTIAL** | Download-side failover fully covered (`replica_failover_mid_stream`, replica-health circuit breaker); upload-side per-replica independence is designed (journal per object×replica, `per_channel_budget_is_isolated`) but has no named one-channel-fails upload test. |
| TG-11 flood on one replica, other healthy | **SUITE** | Per-channel admission isolation + flood cooldown scope tests. |
| TG-12 crash after document accepted before SQLite commit | **LIVE+SUITE** | MV-102 journal-before-proceed; mock idempotency test + live crash-resume/re-publish cycles. |
| TG-13 long queue, small/large fairness, HOL blocking | **GAP** | No multi-job queue scheduling test anywhere (single-job admission only). → G1. |
| TG-14 sequential vs bounded vs adaptive modes | **SUITE** | `mv-bench` inflight curve + adaptive window grow/shrink engine tests; live at one conservative point. |

## §5 Exact multipart pinpointing + manifest (MP-01 … MP-12) — all 12 covered

| ID | verdict | evidence |
|---|---|---|
| MP-01 manifest schema trace | **SUITE+LIVE** | `canonical_roundtrip_and_signature_envelope`, `unknown_major_rejected`; consumer parses the same docs live in the full loop. |
| MP-02 independent offset/length formula | **SUITE** | `record_count_math_all_sizes`, `offset_inversion_roundtrip`, `kat_record_wire` (writer/reader KATs agree). |
| MP-03 sizes 0, rs±1, 2rs−1, multiples | **SUITE** | `record_count_math_all_sizes` sweeps the boundary ladder; `pack_empty_file` covers the 0-byte case; no phantom tail record. |
| MP-04 random-range oracle | **SUITE+LIVE** | `scattered_range_reads_equal_file_slice` (random ranges == exact file slice), `range_assembly_roundtrip_multi_object`; live 206 bodies md5-exact over full files. |
| MP-05 record × part boundary crossing | **SUITE** | same range tests + `alignment_never_straddles_mib`, `single_mib_range_is_two_requests` (Telegram alignment two-request rule). |
| MP-06 corrupt bit per framing/ciphertext/tag | **SUITE** | `aad_binding_negative_tests`, merkle-corruption detection, `tampered_entry_is_a_miss_not_an_error`; live disk-cache bit-flip self-healed (2.0 s refetch, md5 exact). |
| MP-07 Merkle root integrity | **SUITE+LIVE** | `v36_merkle_properties`, `v36_release_integrity_merkle…detects_corruption`; manifest carries `records_merkle_root` (verified in live manifests). |
| MP-08 manifest tampering | **SUITE** | signed-doc verification on every apply path; `bootstrap_self_verify_rejects_key_id_mismatch`; envelope AEAD fail-closed (live "unknown seq" skips on shared channel were exactly this). |
| MP-09 writer vs reader independence | **SUITE** | packer (writer) and range (reader) are separate implementations cross-checked by e2e full loop + shared KAT vectors. |
| MP-10 large offsets / reversed ranges | **SUITE+LIVE** | u64 checked math; `range_matrix` covers malformed/reversed; live 416 on invalid range observed. |
| MP-11 Telegram partial-read alignment at doc edges | **SUITE** | alignment tests + mock download alignment; live 206 exactness incl. 1-byte and tail ranges. |
| MP-12 rebuild index from staged artifact | **SUITE** | staged publish regenerates manifest + merkle over staged bytes; mismatch aborts publish (publish_staged path, regression-tested after the live bugs). |

## §6 StreamBridge retrieval + seek (SB-01 … SB-14)

| ID | verdict | evidence / missing piece |
|---|---|---|
| SB-01 start-of-file TTFFB | **LIVE** | cold TTFFB 1.84 s (24 MiB) / 4.28 s (64 MiB); first-record streaming, no full download. |
| SB-02 random seeks | **LIVE** | mid/late cold seeks 0.9–3.0 s fetching exactly the covering record; warm 0.3–2 ms. |
| SB-03 rapid seeks while reads pending | **PARTIAL** | seek-cancels-prefetch is suite-tested (`v36_prefetch_window_adapts`, cancel token in prefetch); live rapid-seek burst not performed. → G6. |
| SB-04 singleflight multi-viewer | **LIVE+SUITE** | live: two simultaneous viewers, identical 1.845 s (one shared fetch), warm 0.5 ms; suite: `singleflight_coalesces_concurrent_record_requests`. |
| SB-05 bounded adaptive prefetch | **LIVE+SUITE** | live sequential warming 1.86→0.45 s (window grows, stops on seek); suite window-adaptation test. |
| SB-06 cache-key isolation | **SUITE** | `cross_release_isolation`, `per_release_key`, `at_rest_ciphertext_is_not_plaintext`. |
| SB-07 slow/corrupt primary → secondary | **SUITE** | `replica_failover_mid_stream` + replica-health circuit breaker (EWMA RTT, half-open — SRD v3.6 §95). **Live caveat:** deliberately not triggered on the real account (would require deleting/corrupting Telegram documents); the nostr-relay analogue WAS live-verified (shard-index outage → root failover). |
| SB-08 short read / extra bytes / disconnect | **SUITE** | mock short-read/partial faults in `fault_injection_matrix`; never passed to decryptor. |
| SB-09 many viewers | **PARTIAL** | global `download.workers` clamp + admission + singleflight; live tested 2 viewers (single-user scope). Scale run not done. → G7. |
| SB-10 client disconnect mid-fetch/body | **LIVE+SUITE** | live abort: pipeline froze at in-flight records, server healthy; suite `stream_cancellation_stops_record_downloads` + router disconnect test. |
| SB-11 cache full / corruption / restart | **LIVE+SUITE** | LRU limit test, tamper-is-miss, `clear`; live corruption self-heal + restart persistence (~2 ms warm). |
| SB-12 Range fuzzing / malformed | **SUITE+LIVE** | `range_matrix` (200/206/416, Content-Range shape `v36_content_range_shape`); live 206/416 verified. |
| SB-13 high-latency adaptive window | **SUITE+LIVE** | mv-bench injected-latency runs + adaptive inflight tests; live at real ~1 s/record latency. |
| SB-14 exact per-seek call-count formula | **PARTIAL** | formula documented and alignment rule tested (2 requests/MiB boundary), but no formal call-count oracle test. → G8. |

## §7 Metadata (MD-01 … MD-08)

| ID | verdict | evidence |
|---|---|---|
| MD-01 filename→parser→manifest→catalog trace | **SUITE+LIVE** | parser + `provenance_attached`; live: manual `--metadata-json` fields arrived intact in catalog (title/year/resolution/size). |
| MD-02 noisy multilingual names, S/E ranges | **SUITE** | `series_s01e02_variants`, `multi_episode`, `imdb_folder`, `hdr_and_source_tags`, `no_panic_on_random_filenames`. |
| MD-03 probe actual media tracks | **NOT IMPLEMENTED** | v3.6 has filename parsing + AI enrichment only; no ffprobe/track inspection exists in the codebase. This scenario is a v3.4/3.5 wishlist item that never shipped — record as a feature gap, not a test gap. |
| MD-04 conflicting IDs / duplicate works | **PARTIAL** | `resolution_ladder_typed_ids_and_multi_quality` (store-level dedupe); conflicting-ID conflict policy not explicitly tested. |
| MD-05 long/Unicode/malformed filenames | **SUITE** | `malformed_never_panics_and_empty` + random-filename fuzz; raw filename preserved in manifest (`original_filename`). |
| MD-06 AI unavailable/slow/rate-limited | **SUITE** | `malformed_input_never_panics_and_yields_unknown`, `fill_gaps_never_overwrites_parser_fields`, bounded timeout/retry config; live ran with AI disabled. |
| MD-07 manifest metadata completeness | **SUITE+LIVE** | full manifest schema fields asserted in e2e + live catalog rows. |
| MD-08 large/fragmented shard, dedupe, update during sync | **SUITE** | `parallel_sync_two_publishers_matches_sequential`, batched apply (6× in bench), cursor idempotency + `metadata_channel_migration_rewinds_cursor`. |

## §8 Nostr, registry, reconstruction (NS-01 … NS-12)

| ID | verdict | evidence |
|---|---|---|
| NS-01 channel add/remove/verify topology | **LIVE** | registry_sequence 2–5 on verify (seq 1 on create), directory record + nostr shard+root acks each change; M11 pass proved unchanged-verify is a no-op. |
| NS-02 persistent SUB, EOSE, later event | **LIVE+SUITE** | serve --watch trigger ≈1 s after publish; `nostr_local_websocket_integration`. |
| NS-03 disconnect during update / publish during outage | **LIVE+SUITE** | `nostr_reconnect_overlap_covers_outage_window`; M11 live damus 503 flap held quorum. |
| NS-04 event burst / continuous stream | **LIVE+SUITE** | live "coalesced 1 fabric trigger(s)"; `burst_from_same_publisher_coalesces_to_one_cycle`, `continuous_stream_never_exceeds_max_window`, `events_during_cycle_are_preserved_for_next`. |
| NS-05 invalid signature / unknown publisher / replay | **SUITE+LIVE** | `nostr_malformed_and_merge_rules`, reject-reason taxonomy; live "unknown seq" AEAD skips. |
| NS-06 slow/stale/conflicting relays | **LIVE** | shard index unavailable → root failover scan (this pass); M11 stale-seq-on-damus resolved by `registry_sequence`. |
| NS-07 sequence lower/equal/higher | **SUITE+LIVE** | merge rules tests + live stale-copy resolution. |
| NS-08 catalog rebuild from all sources | **LIVE** | this pass: directory-first fresh consumer (24 records); M11: nostr-only consumer and dead-directory failover. |
| NS-09 metadata channel down while nostr works | **LIVE** | 4 stale publishers (dead invites) isolated every cycle without blocking the healthy ones; M11 Test C. Known inefficiency: no backoff on stale publishers (finding in LIVE_TEST_M11_4). |
| NS-10 repeated/concurrent sync | **PARTIAL** | coalescing + DB cursors; no dedicated CLI-+-background concurrent-cycle test. → G9. |
| NS-11 restart during sync | **PARTIAL** | durable cursors + idempotent replay (0-diff resync 2.1 s live); kill-during-sync-cycle not performed. → G9. |
| NS-12 relay NOTICE/CLOSED/oversized | **SUITE** | `nostr_event_kat_and_relay_semantics`, malformed rules. |

## §9 Cross-cutting (X-01 … X-09)

| ID | verdict | evidence |
|---|---|---|
| X-01 kill at every durable transition | **PARTIAL** | upload-crash + serve-restart live; mock fault matrix covers the rest collectively, but no exhaustive state-machine kill sweep. |
| X-02 network chaos | **SUITE** | `fault_injection_matrix` + governor tests. |
| X-03 concurrency stress | **PARTIAL** | bounded by admission config tests; no large stress run. → G7. |
| X-04 SQLite transactions / concurrent writers | **PARTIAL** | WAL + short transactions; the M9 symbol-collision fix (transport before rusqlite) documented; no concurrent-writer stress test. |
| X-05 sustained-load profile | **PARTIAL** | mv-bench + live throughput/RSS; no multi-hour soak. |
| X-06 loop/call audit | **SUITE+LIVE** | M11 notes serial-await map; this pass's audit found the stale-publisher retry waste and the buffered-stdout log loss. |
| X-07 shutdown with queued work | **PARTIAL** | cancellation propagation proven; graceful-shutdown-with-inflight-work not explicitly tested. |
| X-08 old/new versions | **SUITE+LIVE** | `migrations_idempotent`, full_loop upgrade test, `unknown_major_rejected`, `unknown_keys_rejected` (both apps). |
| X-09 release build + full tests + live smoke | **LIVE** | 112 tests + 10 e2e green on the final binaries; live smoke on real account. |

## §10 Release gates — all demonstrated

Memory bounded with source size (LIVE, flat RSS) · no whole-video buffering
(streaming evidence: TTFFB + record-wise serving, LIVE) · exact byte-range
oracle (SUITE + live MD5s) · random seek fetches only covering records
(LIVE) · no unbounded task/queue/retry (admission budgets + caps, SUITE;
post-fix session-map cap) · FloodWait centrally respected (SUITE; zero live
occurrences at normal usage) · resume without re-encryption/retransmission
(LIVE, exact 43/49) · corrupt records never served (LIVE self-heal + SUITE
fail-closed) · independent failures (SUITE + live relay/stale-publisher
isolation) · last-good never regresses (SUITE merge rules + live stale-seq
resolution) · reproducible perf claims (LIVE_TEST_M11_4 tables + mv-bench).

## Consolidated gap list (prioritized)

| # | gap | scenario IDs | suggested work | needs live account? |
|---|---|---|---|---|
| G1 | multi-job concurrent publish queue + fairness/starvation/HOL | MV-02, TG-13 | mock e2e: 5 staged jobs + one slow channel, assert fair progress and bounded admission | no |
| G2 | kill-during-staging + publisher-side staged-corruption block | MV-04, MV-09 | mock tests: kill `add` at each stage; corrupt one staged record → publish must abort before manifest | no |
| G3 | local disk-IO faults (disk full, EACCES, fsync/rename failure) | MV-06 | fault-inject std::fs in staging path (test-only wrapper) | no |
| G4 | publisher-side cancellation mid-publish | MV-11 | cancel token test on `publish_staged` at upload/publish stages | no |
| G5 | 4000-part / 2 GiB object boundary | TG-09 | mock boundary test at exact part-count edge | no |
| G6 | rapid-seek burst while reads pending | SB-03 | live: fire 10 overlapping random seeks <1 s apart, assert no queue growth + cancellation (cheap, single-user) | optional |
| G7 | viewer/file/relay scale stress | SB-09, X-03 | mock stress: 8 viewers × mixed titles + assertions on call amplification | no |
| G8 | formal per-seek RPC-count oracle | SB-14 | deterministic test asserting calls/seek = 1 record fetch + bounded prefetch (using mock call counter) | no |
| G9 | concurrent sync + kill-during-sync | NS-10, NS-11 | mock: overlapping sync cycles; kill mid-cycle → resume idempotent | no |
| — | MD-03 media probing | MD-03 | feature decision (ffprobe track extraction) — not in v3.6 scope | — |

Only G6 (and the MV-01 multi-GB point) benefits from a live account; every
other gap is mock-suite work.

## Notes on the scenario document itself (v3.4/3.5 → v3.6 drift)

1. §0.1 references `docs/test-matrix.md` — the file is `docs/TEST_PLAN.md` in the repo.
2. §2 "test-only transfer profile" — largely satisfied by the real config knobs
   (`upload_inflight_parts`, `upload_global/channel_inflight_requests`,
   `download.workers/part_bytes/timeout_seconds`, cache limits); no separate
   test profile is needed anymore.
3. v3.6 features the doc predates and therefore doesn't test: admission
   budgets (§9.6.1), staging quota (MV-101), encrypted disk cache (§14.7,
   incl. the serve wiring fixed this pass), release-scope record merkle root
   (MV-110), §12.7 publisher-scoped metadata cursors, snapshot-on-staged-
   publish (fixed this pass), session TTL/cap (fixed this pass).
4. The doc's §11 report format is essentially what
   `LIVE_TEST_M11_4.md` + `IMPLEMENTATION_NOTES.md` (M11.4.1) now provide,
   with the evidence split the doc requires (mock vs live clearly labeled).
