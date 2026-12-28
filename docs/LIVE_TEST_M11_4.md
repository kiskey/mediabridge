# M11.4 LIVE Production Test Report — 2026-12-27

Binaries: M11.4 release builds (`live-telegram,live-nostr`), final md5s:
mediavault `27467bc3b08b695d94fc02a27f7ca3c2` (default `8a3a4f9830ec1219809ba3367236cfdd`),
streambridge `3ba5fb29af712b3378f2a4238afaa576`, mv-bench `afe72c28b5c3ec8fb7b21d3930f1de80`.

Environment: real operator Telegram session (uploaded for this pass, purged from
the sandbox after), real channels (`@mjtestcatalog` meta, `@mjcatalog_test` +
`@mjmanifest_test` storage, `@mjdirectory_test` directory), real nostr relays
(primal/damus/nos.lol/wine via the default pool). **No mocks.**
Scope: NORMAL single-user scenarios only (one publisher, one consumer; 2–3
concurrent uploads, one viewer seeking/streaming) — no flooding.

## Samples

Three deterministic files (md5 recorded at creation):
`m114_small_8m.bin` (8 MiB, 480p) · `m114_med_24m.bin` (24 MiB, ×2 releases) ·
`m114_big_64m.bin` (64 MiB, 2160p). All published through `add` + `publish`
(the staged CLI path, exercising the code m113 never tested live).

## TEST A — publisher: publish + crash-resume + exact multipart pinpointing ✅

| run | wall | peak RSS | notes |
|---|---|---|---|
| publish 24M (49 parts × 2 replicas) | 47.3 s | 71.4 MB | ~1.0 MB/s effective incl. verify+manifest+directory+nostr |
| publish 64M, **kill -9 at t=13s** | — | — | journal: 57/129 parts acked, replica 0 `uploading`, file_id persisted |
| publish 64M resume | 81.8 s | 84.5 MB | same file_id; retransmitted ONLY the missing parts |
| publish 24M "Pinpoint", **kill -9 at t=4s** | — | — | journal: 6/49 parts acked, file_id persisted |
| resume (with RUST_LOG) | 46.8 s | 71.1 MB | **engine log: `resume: file_id -130931513006998635, retransmitting exactly 43 of 49 part(s) (6 already acked in the durable journal; never re-encrypting)`** |
| publish 8M (small-file saveFilePart path) | 37.8 s | 71.4 MB | no resume by design (md5 path) |

Findings verified live:
- **Exact multipart pinpointing** (recovery row "Telegram connection drops →
  Retry missing parts"): mathematically exact — 43 = 49 − 6; no re-encryption
  (staging reused), no re-upload of acked parts, same persisted file_id.
- **Publishing memory bounded independently of source size** (target):
  peak RSS 71–85 MB for 8/24/64 MiB sources — flat.
- **Upload recovery without re-encryption** (target): verified above.
- Directory records seq 6→11 auto-published after every publish and channel
  mutation; nostr fabric acked every publish (1 shard + 1–2 root relays; some
  relays flap, quorum holds — consistent with M11's observations).
- Single-replica upload throughput observed 1.6–2.7 MB/s (inflight=3 × 512 KiB);
  effective end-to-end ~1.0–1.3 MB/s. **No FloodWait occurred at any point**
  (normal usage never trips the governor — the admission budgets held).

## TEST B — consumer: discovery → sync → catalog ✅

- Fresh consumer (`streambridge init`, directory-first): first sync scanned 24
  directory records, accepted 2 publishers (ours + the M11-era one), applied
  36 metadata docs in 81.7 s (cold, first-ever enumeration).
- After the BUG-5 fix (see Findings): the snapshot published by `publish`
  landed and **all 4 M11.4 releases entered the consumer catalog** (active,
  correct title/year/resolution/size per release).
- Note (not a bug): 4 STALE publishers from earlier sessions fail every sync
  cycle (`INVITE_HASH_INVALID` — dead test channels). They are isolated and
  skipped, but they are re-fetched EVERY cycle with no backoff — a wasted
  ~4 resolve attempts + warnings per cycle. Recommendation: per-publisher
  circuit breaker / exponential backoff on repeated discovery failures.

## TEST C — serve: streaming, seeking, caching, sharing, cancellation ✅

All numbers are live Telegram range pulls through the M11.4 STREAMED HTTP
bodies (first byte after the first record, not the last):

| metric | value | notes |
|---|---|---|
| cold full-file GET 64M (fresh session) | TTFFB **4.28 s**, total 50.0 s, 1.34 MB/s | **md5 == source, byte-exact** |
| cold full-file GET 24M | TTFFB 1.84 s, total 19.2 s | **md5 == source** |
| warm seek (memory hit) | **0.3–0.5 ms** | after first read |
| warm seek after serve restart (disk cache, post-BUG-6 fix) | **~2 ms** | was a full ~1–3 s live refetch before the fix |
| cold record fetch | 0.9–3.0 s | 1 MiB record over live Telegram |
| sequential playback 60→63 | 1.86 → 0.92 → 0.92 → 0.45 s | **adaptive prefetch warming works** (window grows, capped at `head_prefetch_records=2`) |
| concurrent viewers, same uncached record | both **1.845 s** (identical) | **singleflight: one fetch served both viewers**; warm re-read 0.5 ms |
| client abort mid-body (Range 16–23M, killed at t=6s) | cache grew +4 records then **froze** | **disconnect propagation works**: pipeline stopped after abort, no runaway fetching, server stayed healthy (0.2 ms responses) |
| corrupted disk-cache record (1 flipped byte) | re-fetched in 2.0 s, **md5 exact**, cache rewritten | corruption self-heal verified live |

Observations (tuning, not bugs):
- With `head_prefetch_records = 2` and ~1 s/record live latency, a sequential
  reader still stalls ~0.5–0.9 s per record — the prefetch cannot outpace the
  reader. For smooth single-user playback raise it to 3–4 records (or raise
  `download.workers`), trading Telegram bandwidth for smoothness.
- `?search=` as a QUERY STRING is not the Stremio protocol — see BUG 7; the
  canonical `/catalog/movie/top/search=q.json` path now returns correct FTS
  results live (pinpoint → 1 hit; sintel → 3 quality variants; m11_4 → 4).

## TEST D — nostr fabric: SUB trigger → sync ✅

`serve --watch` (persistent SUB on the default relay pool):
- Publish completed ~08:50:10Z → fabric trigger coalesced 08:50:11Z
  (`watch: coalesced 1 fabric trigger(s) for 1 publisher(s)`) → sync cycle
  fetched the new manifest+snapshot (2 docs) and finished 08:50:29Z.
- **Publish → consumer catalog updated in ≈19 s end-to-end** (vs 900 s
  interval fallback): "near-real-time when connected" target MET.
- One relay's shard index was unavailable → root failover scan kicked in
  exactly as designed; redundancy held.

## Recovery & corruption matrix (live vs suite)

| failure scenario | required recovery | verified |
|---|---|---|
| MediaVault crashes during encryption | resume from checkpoint | suite (staging is atomic, per §13.1) |
| Disk interruption | validate staged records | suite (staged_object sha + resume verify) |
| **Telegram connection drops** | **retry missing parts** | **LIVE (kill -9 mid-upload; exact 43/49 retransmit)** |
| Telegram staging expires | re-upload from encrypted staging | suite (`parts_invalid_on_resume` fault) |
| FloodWait | pause affected scheduler scope | suite (governor tests; NOT triggered live — normal usage is far below limits) |
| Telegram document finalization fails | retry finalization | suite (engine max_retries) |
| Secondary channel fails | retry only that replica | suite (per-object×replica journal + replica_failover_mid_stream) |
| Manifest generation fails | regenerate from metadata+records | suite (staged publish is fully journaled; re-run verified live) |
| Directory publication fails | retry registry publication | suite + LIVE-adjacent (auto_registry_update retriable, hash kept on failure) |
| Nostr relay unavailable | continue other relays | **LIVE** (nos.lol/wine flapped; quorum held; root failover in watch) |
| Nostr event acked by some relays only | retry missing acks | **LIVE** (1–2 of 4 relays acked per publish; retried next publish) |
| **StreamBridge crashes during sync** | **resume from last-good DB** | **LIVE** (consumer resyncs are cursor/idempotent; 0-diff re-sync in 2.1 s) |
| **Downloaded record corrupted** | **retry from another replica / refetch** | **LIVE** (disk-cache corruption self-heal; replica retry suite) |
| Source file changes | reject stale publication checkpoint | suite (MV-103: replica verified against staged bytes, spot or full) |

## Performance targets (live results)

| target | result |
|---|---|
| Publishing memory bounded independently of source size | **MET** (flat 71–85 MB RSS for 8–64 MiB) |
| Encryption incremental | MET (stage 24 MiB in 0.11 s; staging is streamed) |
| Telegram upload adaptive parallel transfer | MET (inflight grows on acks; 2.6× at 8 inflight in mv-bench) |
| Upload recovery — no re-encryption of completed records | **MET LIVE** (exact 43/49) |
| Retry granularity — individual failed parts | **MET LIVE** |
| Catalog sync bounded parallel publisher processing | MET (parallelism 4, failures isolated) |
| Nostr update detection near-real-time | **MET LIVE** (~19 s) |
| Stream startup — minimize time to first playable byte | MET (cold TTFFB 1.8–4.3 s = first-record latency; warm 0.3–2 ms) |
| Seeking — fetch only required records | **MET LIVE** (cold seek fetches exactly the covering record(s)) |
| Concurrent viewers share cached records + in-flight requests | **MET LIVE** (identical 1.845 s singleflight + 0.5 ms warm) |
| Corruption recovery — retry individual records from replicas | **MET LIVE** |

## Findings — bugs found, fixed, regression-tested (all discovered LIVE)

1. **`mediavault publish` was completely broken** (rusqlite "Got 2, needed 1"):
   `publish_staged` passed 2 params to a 1-placeholder query. The staged-publish
   CLI path had ZERO test coverage (all tests use `publish_path`). Fixed;
   `staged_publish_cli_path` e2e regression added.
2. **`ExtractedMeta` could not roundtrip JSON**: `Serialize` skipped `None`
   fields but `Deserialize` demanded every field — staged `job.json` could
   never be read back (and `--metadata-json` required all 17 fields). Fixed
   with `#[serde(default)]` container attribute.
3. **`publish` with multiple staged releases built a cross-release
   franken-manifest**: all releases' objects under the FIRST release's
   DEK/job bundle — corrupt-key manifest. Also journal keys `ob_{index}`
   collided across releases (every release's first object is `ob_0`),
   enabling wrong-document reuse and journal clobbering. Fixed: one
   `Prepared` per release + release-scoped journal keys; multi-release
   regression test added.
4. **`streambridge init` wrote a config the app itself rejects**
   (`mirrors_fallback` in deny_unknown_fields `[discovery]`; dangling
   `[mirrors]`): every fresh install failed on first command. Fixed.
5. **`publish` never published the catalog snapshot/event**: releases were
   cached by consumers (`manifest_cache`) but NEVER entered
   `catalog_entry` — undiscoverable by search/streams. `add --publish` did
   publish it; the staged path forgot. Fixed + snapshot assertion added.
6. **serve never wired the encrypted disk cache** (§14.7): `[cache]
   disk_enabled` was silently ignored (engines used `EngineConfig::default()`,
   memory LRU only) — every restart lost the whole cache. Also
   `cache.memory_mib` and `download.workers` config values were ignored.
   Fixed: disk cache built with a persisted key, all engine knobs wired.
   Verified live: ~2 ms post-restart warm seeks (was 1–3 s live refetch).
7. **Stremio search 404'd for real clients**: the router's 2-segment catalog
   route cannot match the canonical `/catalog/{type}/{id}/search=Q.json`
   URL; the query-string form is not the addon protocol (and was silently
   unfiltered — M11's "search works" claim was a false positive). Fixed with
   `{*rest}` + parsing; live-verified (pinpoint/sintel/m11_4 all correct).
8. **Unbounded session-token map**: every `/stremio/stream` call minted a
   token; `session_ttl_hours`/`session_idle_timeout_seconds` were never
   enforced — a slow leak for long-running serve. Fixed: TTL on insert and
   lookup + hard cap 4096 with oldest-eviction.

Non-bug observations: stale publishers retried every cycle without backoff
(recommend a circuit breaker); publish stdout is block-buffered so a killed
publish loses its log output; no per-part progress line during long uploads;
no explicit log line on mid-body cancellation (evidence was cache-growth
behavior); prefetch default (2) is small relative to live record latency
(see tuning note above).

## Suite status after all fixes

`cargo test --workspace` — **29 suites, 112 tests, 0 failures**;
`cargo test -p e2e-tests --features live-nostr` — **10 tests green**;
`mv-bench` — upload 2.6× parallel speedup, download 10.2→80.8 MiB/s
(workers 4), batched sync-apply 6× (mock, unchanged).

No hangs, no crashes (post-fix), no FloodWait/throttling, no runaway
resource use observed in any normal scenario.
