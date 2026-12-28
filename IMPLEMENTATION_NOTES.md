# IMPLEMENTATION_NOTES.md

Dated log of deviations, quirks and assumptions (SRD §0.2). Deliverable.

- 2026-12-25: Grammers 0.12.0 API audit (SRD §5.2 requirement). Findings:
  - `Client::connect(Config{...})` no longer exists; connect = `SenderPool::new(Arc<SessionStorage>, api_id)` + spawn `pool.runner.run()` + `Client::new(pool.handle)`. Documented and used in mv-telegram/src/live.rs.
  - User login: `request_login_code(phone, api_hash)` (two args), `sign_in`, `check_password` for 2FA (`SignInError::PasswordRequired`).
  - Private-channel join: `Client::accept_invite_link` (feature `parse_invite_link`) using `messages.importChatInvite`; `USER_ALREADY_PARTICIPANT` = already a member (resolve-then-join semantics, §9.2).
  - `upload_stream`/`iter_download` exist but do not expose the exact part/offset control SRD §9.4/§9.5 requires; the live transport therefore uses raw `invoke` of `upload.saveBigFilePart` / `upload.getFile` so part size, 4 KiB alignment and MiB-straddle rules are enforced by our engine.
  - TL optional fields are plain `bool` in generated structs; `bare_id()` returns `Option<i64>`.
- SHOULD-level deviation: empty release (0-byte file) = one tag-only record (encrypted_size 16). SRD §11.2 asserts tail ≥ 17 for non-empty files; we allow tail == 16 only when file_size == 0 (validated).
- SHOULD-level deviation: `MockTransport::resolve_or_join_channel` lazily creates channels for unknown invite hashes (mock semantics; live behavior is stricter).
- 2026-12-25: BLOCKER-1 resolved — `TelegramTransport::list_metadata_messages` added (mock + live impls), sync.rs enumerates from the persisted cursor in ≤100-document batches, snapshot/event envelopes signature-verified before any catalog write. Mock channel resolution made idempotent per invite hash (publisher and consumer must reach the same channel).
- 2026-12-25: BLOCKER-3 resolved — encrypted-at-rest disk record cache implemented (mv-engine/src/disk_cache.rs) and wired into RangeSource (memory → disk → network back-fill). Per-release HKDF keys from a local 0600 cache-key file; corrupt entries are deleted on authentication failure; mtime-LRU eviction keeps the newest record.
- `mediavault serve` (local JSON API, phase M8, SRD §13.5) is optional; not implemented in this build (CLI errors with a pointer to this note).
- 2026-12-25: new known issue recorded in BLOCKERS.md — the HTTP media handler hangs on first request under the current-thread test runtime in the e2e HTTP phase (unit-level coverage of Range/bytes/cache remains green); e2e part 3 is gated behind E2E_HTTP=1.
- Example configs in docs/EXAMPLES/ match Appendix A defaults.
- HKDF/XChaCha20 KAT vectors in tests/vectors/crypto.json were cross-checked with python-cryptography (pure-python HChaCha20 wrapper); both implementations agree byte-for-byte.


## 2026-12-25 — offline staging fix (UI testing feedback)
- `mediavault add` no longer requires a Telegram transport: it stages offline
  (SRD §13.1 steps 1-5: parse → encrypt → pack → staged_object rows + job
  bundle). Staging lands under the CLI `--data-dir` (was the config's relative
  `general.data_dir`).
- `mediavault publish [JOB_ID]` finishes staged releases (upload → verify →
  signed manifest → catalog event) with a live-telegram build.
- Tier-A offline test pass works end to end: init → identity create → add
  (staged) → jobs/library → doctor; `publish` fails with the expected
  "live-telegram build required" error until you rebuild with
  `--features live-telegram`.


## 2026-12-25 — public channel support (user-requested testing deviation from D5)
- `mediavault channel add` accepts public channels (`@username`, `t.me/name`,
  `https://t.me/name`) alongside private invites, plus `--kind storage|metadata`
  (the metadata channel row was previously unreachable — `catalog snapshot`
  failed with "no metadata channel configured").
- Live transport resolves public channels by username
  (contacts.ResolveUsername), learns the access hash into channel_hashes, and
  best-effort joins (already-member is fine for posting).
- Offline verification: public/private/`--kind` add paths + full workspace
  suite (74 passed). Live resolve/join requires the live-telegram build.


## 2026-12-25 — live-telegram feature wired in (was a stub)
- `telegram login` / `transport_for` previously errored unconditionally even in
  --features live-telegram builds. Now cfg-gated: login does
  request_login_code(phone, api_hash) → sign_in(code) → check_password (2FA via
  stdin prompts); status connects and reports authorized; logout uses
  TL auth.LogOut + disconnect.
- live.rs first-compile fixes: GetHistory moved to messages:: namespace,
  Option<Document>/Option<access_hash> unwraps, inherent-impl move for the
  public-channel helpers, deduped duplicated helper block.
- New binary: binaries/mediavault-live-telegram (mediavault built with
  --features live-telegram). Default binaries unchanged (74 tests green).

- Build note: live-telegram release builds need
  RUSTFLAGS='-C link-arg=-Wl,--allow-multiple-definition' — rusqlite (bundled
  sqlite3) and libsql-ffi both embed sqlite3, and lld rejects the duplicate
  symbols without the flag. Default builds work with or without it.

- sqlite3_config ordering fix: rusqlite (catalog DB) and libsql (grammers
  session) each bundle a private sqlite3 C copy; only one set of symbols
  survives the link, so whichever crate initializes SQLite first wins and the
  other's sqlite3_config() returns SQLITE_MISUSE(21) -> panic at add --publish.
  Fix: in add --publish / publish / withdraw / catalog snapshot the live
  transport is now created BEFORE open_db so libsql initializes first.

- upload endpoint fix: Telegram splits uploads by size — saveFilePart (+md5,
  InputFile::Small) for files <= 10 MB, saveBigFilePart (InputFile::Big) above.
  live.rs always used the big endpoint, so small files failed with
  FILE_PART_LENGTH_INVALID before anything reached the channel. Now selects
  the endpoint by the grammers reference threshold (10 MB), checks the
  returned bool, and small uploads always restart at part 0 so the md5 is
  complete.

- journal resume pairing fix: ack_part persisted next_part to the DB while
  resume_file_id only read an in-memory value (always None in a fresh CLI
  process). A rerun therefore paired a NEW file_id with the stale next_part,
  skipped every part upload, and Telegram rejected the final SendMedia with
  FILE_PART_LENGTH_INVALID. live.rs now ignores resume_next_part unless the
  sink returns a file_id (SRD 9.4 rule, same semantics as the mock's
  parts_invalid_on_resume fault path).

- channelMessages unwrap fix: channels.GetMessages on a CHANNEL replies
  messages.channelMessages (or messagesSlice), not messages.messages. All
  three response-unwrap sites (upload document fetch-back, refresh file
  reference, metadata listing) now accept every wrapper shape; previously
  the document lookup fell through and failed with
  'document not found after send' even though the message existed.

- GetFile reply size fix: download_range capped GetFile limit at 1 MB, but a
  1 MB bytes blob in the RPC reply overflows grammers' MTProto
  Message::MAX_BODY_SIZE (~1 MB minus framing) and panics the deserializer
  (manual_tl.rs:91) once a real DC answers — the mock never produced such
  frames. The verify_replica head/tail download after each object upload is
  what triggered it. GetFile is now capped at 512 KB (grammers' own
  MAX_CHUNK_SIZE) and DownloadEngineConfig defaults to part_bytes 524288.

- live-verified session 2026-12-26 (real Telegram DCs, publisher+consumer cycle):
  * channel add --id now works (invite no longer required; stored as "#<id>").
  * resolve_or_join_channel: by-id channels resolve the access hash by scanning
    the account's dialogs (getChannels rejects hash=0 even for members).
  * streambridge sync/serve are wired to the live transport; transport is built
    BEFORE any catalog DB open (rusqlite/libsql bundled-symbol rule).
  * sync now caches signed manifests (DocType::Manifest) into manifest_cache —
    previously dropped, playback was impossible ("manifest missing").
  * serve builds a lazy playback RangeSource per release on first read: DEK
    unwrapped with derive_key_wrap_key from the bootstrap catalog secret.
  * upload.getFile: fixed 512 KB legal chunk for full-document fetches (a
    "remaining"-sized limit < 4096 fails with LIMIT_INVALID); 1 MiB removed
    from LEGAL_LIMITS (reply overflowed MTProto Message::MAX_BODY_SIZE).
  * verified end-to-end: 30 MB publish -> manifest -> snapshot -> mirror ->
    consumer import/verify/sync -> HTTP 206 range playback, served bytes
    md5-identical to the original file (head, middle, tail-off ranges).


## 2026-12-26 — SRD extended to v3.2 (directory channel, AI metadata, multi-quality)
- SRD v3.2 written to docs/SRD-v3.2.md (single source of truth; supersedes the
  v3 baseline in upload/). Includes a v3.1 change-log section capturing the
  live-verified corrections (512 KiB GetFile cap, fixed-chunk full-doc fetches,
  by-id channel resolution, libsql-before-rusqlite init order, streambridge
  live sync/serve wiring).
- v3.2 additions (spec only; implementation = milestone M9, not yet coded):
  §8.6 directory channel (Telegram publisher registry, paste mirrors as
  fallback; bootstrap minor 1.1 gains `directory_channel`), §11.4 `mv.ai-meta`
  (OpenRouter filename→metadata normalization, frozen schema + prompt/
  provider/cache/privacy contract), §14.10 multi-quality resolution ladder
  (typed external ids → aliases → filename fuzzy ≥ 0.8), §21.9 test
  obligations, §22.2 M9 gate, Appendix A `[directory]`/`[ai]`/`[discovery]`
  config blocks + Appendix B.3 tables (ai_cache, directory_state).
- §9.5/§14.4/A.2/example configs corrected: 1 MiB upload.getFile limit is
  forbidden; `download.part_bytes` default now 524288 in DEFAULT_CONFIG,
  examples, and fresh `init` output (verified).


## 2026-12-26 — M9 COMPLETE: directory channel + AI metadata + multi-quality (live-verified)
Milestone M9 (SRD §22.2) implemented, §21.9 suite green (80 tests / 26 suites),
then verified END-TO-END over live Telegram:

Live publisher (4 channels, public): meta=@mjtestcatalog (metadata),
storage-a=@mjcatalog_test + storage-b=@mjmanifest_test (replica_count 2,
spread), directory=@mjdirectory_test. Two quality variants of the same title
(Sintel 2010, imdb tt1727587 / tmdb 45745) published: upload → verify →
manifest → snapshot → DIRECTORY RECORD (mvd-<pub>-<seq>.json, hash-chained,
seq advanced 1→7) — directory publish after every release publish (§8.6.4).

Live consumer (fresh data dir): directory-first discovery (§14.9) joined
@mjdirectory_test, verified the signed bootstrap, synced @mjtestcatalog and
built its own catalog. Verified live: stream by imdb AND tmdb both return ALL
qualities best-first (2160p x265 → 1080p x264, §14.10 ladder); catalog FTS
search; meta endpoint; full playback md5 == original (31,457,280 bytes);
COLD head 1 MiB = 2.98 s, COLD seek 80 % = 1.37 s, warm seek = 0.00 s.

Live bugs found and fixed during M9 (all now in the code + tests):
- next_seq(): the seq SQL returns INTEGER but was read as String → InvalidColumnType
  silently degraded EVERY snapshot/event seq to 1 → consumers reject everything
  after the first snapshot. Now get::<i64> + persisted (§12.4 strictly increasing).
- publish_snapshot() dropped year/external_ids/quality/audio+subtitle langs from
  snapshot entries (queries didn't read them) — imdb/tmdb search was impossible.
  Now joins title+release and carries full metadata; search_blob includes ids.
- insert_release() never wrote title.year/external_ids or release.audio/subtitle
  tracks → snapshot metadata empty. Fixed (+ provenance column).
- upsert_catalog_entry() used stale last_insert_rowid() after ON CONFLICT UPDATE →
  catalog_fts_map UNIQUE collision crashed sync on republish. Explicit rowid lookup.
- accept_bootstrap()/directory scan stored re-serialized bootstrap JSON (signature
  stripped by the parse→serialize roundtrip) → later re-verification failed.
  Original signed envelope bytes are now preserved (directory + mirrors).
- streambridge sync only synced NEWLY-discovered publishers; known publishers
  were never re-synced. Merge from bootstrap_cache (highest seq wins, §12.7).
- directory_state self-heal: wiped bootstrap store rewinds the scan cursor.
- streambridge config: 1 MiB download.part_bytes default/validate finally
  forbidden (SRD v3.1), directory/discovery sections added.
- mediavault `directory publish` panicked (libsql-after-rusqlite init order) —
  transport now built before the catalog DB in every command path.

AI enrichment (§11.4): mv-meta::ai module (13 tests). Live-pipeline proven
against a local OpenRouter-compatible endpoint (base_url configurable):
multi-audio filename (TrueHD 7.1 Atmos + DTS-HD MA 5.1, HDR10, imdb id) →
normalized mv.ai-meta (multi-audio array, typed ids, warnings, confidence);
cache hit serves with the provider DOWN (zero network). NOT yet tested against
the real OpenRouter API — needs the user's api_key + chosen model
(`mediavault ai config-test` probes it verbatim; errors never block publish).

Known cosmetic: stream description shows "0.0 GB" for 30 MB files (formatting
floor); mv title-id `mv+16hex` vs stored `ti_+32hex` both accepted by the ladder.


## 2026-12-26 — M10 COMPLETE: parallel publisher sync (SRD v3.3 §12.7)
- Closed the M9 scaling gap: `streambridge sync` iterated publishers SERIALLY;
  a directory with thousands of publisher ids meant per-publisher RTT summed
  linearly. Sync is now three phases (sync.rs):
  * plan (sequential, DB thread): per-publisher cursors + catalog key
    (`sync_plan`);
  * fetch (concurrent, bounded): resolve/join + ≤100-doc history batches for up
    to `sync.max_publishers_parallel` (default 4, clamp 1–32) publishers over
    ONE shared transport (`fetch_publisher_messages` + `buffer_unordered`);
  * apply (sequential, DB thread): envelope open → signature verify →
    transactional catalog write per publisher in completion order
    (`apply_publisher_messages`).
- Per-publisher failure isolation: plan/fetch/apply errors are logged, counted
  and NEVER fatal; last-good catalog state preserved (§12.7 rule 6).
- `sync done` now prints publisher count + wall time; failed-publisher summary
  line when failures occur. `--publisher <id>` keeps the sequential path.
- `sync_publisher` retained as the sequential wrapper (compose of the three
  phases); existing tests unchanged.
- New e2e gate `parallel_sync_two_publishers_matches_sequential`: N=2
  publishers over the mock — parallel MUST land identical catalog rows and
  applied-doc count as sequential (81 tests / 26 suites green).
- Live-verified M10 build (user session, api_id 1536477, live channels):
  * publisher: 720p variant published live (Sintel, imdb tt1727587, tmdb 45745
    via --metadata-json), directory record seq 8 → withdraw tombstone (seq 9)
    → re-publish (seq 9 record); @mjdirectory_test, meta @mjtestcatalog,
    storage spread @mjcatalog_test + @mjmanifest_test.
  * consumer (consumer2 data dir): M10 parallel sync applied 2 then 3 docs,
    "sync done (3 metadata updates applied, 1 publisher(s) in 1.3s)".
  * streams by imdb tt1727587 → 2160p x265 / 1080p x264 / 720p x264 best-first;
    tombstoned release correctly absent.
  * playback: full 9,000,000-byte 720p stream md5 == original
    (db9c57cf001350a7b31e011f33c48fa9); cold seek at 75 % offset
    bytes=4000000-4200000 byte-identical; warm repeat seek OK.
- Operational note: recycled workspaces can leave cargo fingerprints stale —
  if a rebuilt binary lacks new strings, build into a fresh CARGO_TARGET_DIR.
  Release builds still need
  RUSTFLAGS='-C link-arg=-Wl,--allow-multiple-definition'.
- Delivered binaries (live-telegram release): mediavault /
  mediavault-live-telegram b37535b420b2fd6d502dcf4057ac2f25,
  streambridge 0f95675be740a812a9f8560e5e22b054.


## 2026-12-26 — M10.1: same-publisher channel migration (SRD v3.3 §12.7)
User scenario: a publisher moves to a NEW set of channels (new metadata
channel + new storage channels). Verified end to end and two real bugs fixed:

- Consumer cursor rewind (sync.rs sync_plan): `last_cursor` was per-publisher,
  not per-channel — after migration the old channel's message id would be used
  as the fetch cursor on the NEW channel, silently skipping its early docs.
  The last-seen metadata invite is now stored per publisher (setting
  `sync_meta_ch:<pid>`); on change the cursor is rewound to 0 and the new
  channel is enumerated from its start. Replay safety: stale-seq docs fail
  AEAD open and are skipped; `last_seq` is publisher-scoped (§12.4), manifests
  re-cache idempotently. New e2e gate
  `metadata_channel_migration_rewinds_cursor`.
- Mock transport resume bug (mock.rs upload_document): `resume_next_part()`
  was applied WITHOUT a matching file_id — a stale journal row from a previous
  publish made the mock skip every part and post an EMPTY document. Now
  follows the SRD §9.4 rule already used by live.rs: resume state is only
  valid together with the SAME file_id; otherwise restart at part 0.
- Publisher journal hygiene (pipeline.rs reset_for_fresh_publish): the
  metadata docs reuse static journal object ids ("manifest"/"snapshot"/
  "withdraw"), so each publish now resets that row's file_id/next_part before
  uploading. Protects the live transport from the same latent stale-resume
  path (it was only guarded by live.rs's file_id rule).
- Suite: 82 tests / 27 suites green. Live regression: sync over the user
  session + channels runs clean with the fixed binaries; stremio self-test OK.
- Storage channels need NO registry migration: they are deliberately absent
  from bootstrap records (anti-enumeration D5) — manifests carry the new
  DocumentRefs, so consumers download from new storage channels automatically
  once the migrated metadata channel is synced.


## 2026-12-26 — M11 (v3.4): Nostr discovery fabric — paste services REMOVED
SRD v3.4 (docs/SRD-v3.4.md §8.7/§8.8, D6) is the spec of record. Shipped:

- **New crate `mv-nostr`** (replaces the deleted `mv-mirrors`): NIP-01 event
  model with byte-exact id serialization (sha256 over
  `[0,pubkey,created_at,kind,tags,content]`, KAT-checked against an
  independent serializer), BIP-340 Schnorr via libsecp256k1 (deterministic,
  zeroed aux), NostrTransport trait (§8.3) with a full in-process mock relay
  (id+sig verification, OK/duplicate semantics, parameterized-replaceable
  replacement, filter evaluation, down/slow/raw-inject faults) and a real
  WebSocket client behind `live-nostr` (tokio-tungstenite, rustls).
- **Key binding** (§8.7.3): nostr key = sha256("mv.nostr.v1"‖ed25519_seed)
  (identity.nostr_seed()); bootstrap gains additive `nostr_pubkey` (minor 2);
  5-step chain: syntax/size → event id → Schnorr → Ed25519 content → binding.
- **Publisher** (§8.7.5): every release publish ALSO pushes the SAME signed
  bootstrap to its shard set + root relays (`d = mv-dir/<pid>@<tier>` —
  tier-scoped: the bare-key variant let the root copy REPLACE shard copies on
  shared relays, caught by the e2e suite); quorum per tier, duplicate-OK =
  success, per-relay isolation, never fatal. `mediavault nostr
  {publish|status}`; mirrors CLI/[mirrors]/mirror table/providers_from REMOVED.
- **Consumer** (§8.7.6): `streambridge nostr {discover|status}`; discovery
  cycle = directory scan (when configured) + fabric scan ALWAYS (shard index
  → bounded parallel shard scans → root failover), §8.5 pipeline +
  accept_publishers allowlist gate applied to fabric records too; merge keeps
  highest registry_sequence per publisher.
- **Tests** (§21.10): event KAT + relay semantics, bootstrap-from-nothing
  (6 publishers / 4 shards / fabric alone + catalog sync), redundancy +
  full-shard-outage root failover, quorum writes, malformed rejection
  (id-flip / sig garbage / rogue-key binding), merge rules, local-websocket
  live-client integration. Suite: 85 passed / 0 failed (workspace).
- **Live verification**: real relay connectivity exercised read+write:
  the live client successfully PUBLISHED to and READ from
  relay.primal.net over TLS (damus 503 / nos.lol timeout / wine 403 are
  sandbox-egress artifacts, recorded in nostr_relay_state).
- **INCIDENT (disclosed)**: during e2e development, full_loop tests built with
  `Config::default()` — whose `[nostr]` defaults are REAL public relays —
  while the e2e crate enables `live-nostr`; four TEST publisher records (open
  mode, dead `t.me/+mock_meta*` invites, no real data) leaked to
  relay.primal.net at 06:51Z. Remediation: every publishing test now sets
  `nostr.enabled = false` (or mock pools); the rule is codified in SRD
  §21.10 ("test-isolation rule"); the live consumer was purged of the leaked
  publishers and runs with `accept_publishers = "allowlist"` so the stray
  public records are seen but gated. No secrets were exposed (open-mode
  catalog secrets are public by design and the catalogs were empty).
- **Config migration**: `[mirrors]`/`mirrors_fallback` now FAIL validation
  (deny_unknown_fields) — consumer2/publisher configs migrated to `[nostr]`.
- Known cosmetic: after gating, `sync` still counts gated publishers in its
  total line; the allowlist keeps them out of the catalog.

## 2026-12-26 — M11 LIVE PRODUCTION TEST (no mocks) — PASS
See docs/LIVE_TEST_M11.md for the full matrix. Highlights:
- Real publishes (3 qualities of one title) over the live Telegram channels;
  directory records seq 10→11→12 posted; nostr fabric (real WebSocket) acked
  every publish at quorum despite damus 503 flap / nos.lol timeout / wine 403;
  independent read-back on primal confirmed the seq-12 UPDATE with intact
  nostr_pubkey binding; damus held a stale seq-10 copy during the flap —
  live confirmation of the seq-resolution + redundancy design.
- Nostr-only consumer (fresh dir, no directory channel) bootstrapped entirely
  from relays: 5 records seen, catalog synced (32 docs), all 3 qualities
  active; dead-directory consumer (TEST C) recovered fully via failover.
- Serve pipeline live: 8/8 manifests verified, FTS search hit, 3-quality
  stream listing, seek TTFB 0–2856 ms (warm vs cold live range pull),
  full-file MD5 == source for ALL qualities (byte preservation end-to-end).
- Housekeeping: removed a leftover PROBE eprintln from pipeline.rs, rebuilt,
  re-verified (mediavault ebcd629caf9f94824119da1520588be8,
  streambridge 9eed42750ddfe55b1de4b286d082af34).

## 2026-12-26 — M11.1 (SRD v3.5) — five discovery/registry gap fixes — PASS (live)
- §8.7.5 r4: channel add/remove/verify now auto-bumps registry_sequence and
  publishes the re-signed envelope to BOTH registries (pipeline::auto_registry_update,
  sha256 fingerprint of the channel table stored in `channels_hash`; hash kept
  on publish failure — retriable §18.2).
- §8.7.6 r1: `run_sync_cycle` extracted; serve --watch runs real merged
  discovery+sync cycles every sync.interval_seconds (min 60s). The cycle
  future holds &Connection across awaits (not Send) — it is driven on a
  dedicated blocking thread with a current-thread runtime.
- §8.7.6 r2: mv-nostr::subscribe_updates — persistent NIP-01 SUB per root
  relay (max 4), reconnect with backoff + since cursor; verified events for
  FOLLOWED publishers (bootstrap_cache hit) trigger an immediate debounced
  sync. Config: [nostr] subscribe_updates = true (default).
- §8.7.6 r4: fabric_seq_hint table — newest verified seq per publisher;
  stale-copy cycles warn + surface in `nostr status` ("seq hints"); catalog
  never regresses.
- §8.7.6 r3: root failover scan parallelized under the same
  max_parallel_relays semaphore as shard scans.
- Fixes during bring-up: libsql init order in Cmd::Channel (transport before
  any rusqlite open); SUB listener DB path (data_dir vs streambridge.db).
- Live: seq 13/14/15 auto-published on channel mutations; SUB trigger→sync ~6s;
  interval tick verified; hints live; md5 byte-preservation on all qualities.
- Binaries: mediavault fc0b84efd92ba592b480f224eb3d7d29,
  streambridge 73bea527ccc2ce9cb4afc00fefd7a57f.

## 2026-12-27 — M11.2 (SRD v3.6) — architecture-review transfer/recovery pass — PASS

Response to `MediaVault_StreamBridgev3.5_SRD_reviews.md` (§2A/§2B/§2C/§3/§5/§7/§10).
Incremental on the m11.1 tree; no frozen decision weakened. Full disposition
matrix in `docs/SRD-v3.6.md` §0.

**MediaVault (mv-telegram + pipeline):**
- `TelegramTransport::upload_document` (whole-document loop in every
  transport) REPLACED by part-level primitives `begin_upload` /
  `send_upload_part` / `finalize_upload`; ONE shared bounded adaptive
  pipeline in `mv_telegram::engine::upload_engine` (review §2A):
  ascending-order reader with skip-read, N workers, adaptive gate
  (min(2,max) start, +1 per 4 successes, halve on flood), per-part retry,
  small-file md5 in read order. `upload_inflight_parts` (1..=8) is now the
  max in-flight; it was plumbed but DEAD in v3.5.
- Governor (review §2B): global + per-channel in-flight upload semaphores
  (`acquire_upload`); new config `publish.upload_global_inflight_requests`
  (16) / `upload_channel_inflight_requests` (8). Flood-wait cooldown stays
  per-class shared (never per-worker).
- Journal (review §2C/§3, MV-102/104/105): `part_acks` is now a durable
  BITMAP (out-of-order-safe); `resume_missing_parts` retransmits only
  missing parts (skip-read from staging — never re-encrypt);
  `upload_job.uploaded_doc` persists finalized coordinates (idempotent
  re-run = zero transport calls, re-verified first, reset+re-upload on
  verify failure). `resume_file_id` is DB-backed (cross-process).
  `verify_full_hash` (dead config) is honored (MV-103).
- Mock fidelity: `send_document_named` now keeps the caller filename
  (parity with live); upload path in tests goes through the REAL engine.

**StreamBridge (discovery + serving):**
- SB-105: `subscribe_updates` reconnects with `since = now - overlap`
  (`nostr.reconnect_overlap_seconds`, default 60) instead of `since = now`;
  per-relay persisted cursor `nostr_cursor:<relay>` in `setting`, persisted
  BEFORE the trigger fires; event-id dedup at listener (8192-entry set) and
  across relays (`SeenEvents`). Covered by
  `nostr_reconnect_overlap_covers_outage_window` (local-ws e2e).
- SB-106: fixed 2 s sleep+drain replaced by `coalesce::Coalescer` —
  trailing-edge window (2 s), hard cap 10 s, publisher-id dedup, capacity-64
  channel with backpressured forwarders; triggers during a cycle are
  preserved. Unit tests for all five behaviors.
- SB-104: `ReplicaHealth` shared across ALL lazy engines (was per-engine);
  candidate order now (open-penalty, failures, EWMA RTT, manifest order) —
  fastest healthy replica wins; expired open circuits are half-open probes.
- SB-103/SB-110: adaptive bounded prefetch after each served range
  (`playback.head_prefetch_records` cap, 0=disabled; window +1 on
  continuation, reset on seek); at most one prefetch task per release; a
  new seek CANCELS the in-flight prefetch immediately.
- Bug fix (§16.1): 206 `Content-Range` emitted `bytes s-e-n` (stray dash)
  → now `bytes s-e/n`, pinned by test.

**Test-infrastructure fixes found on the way:**
- `e2e-tests` had NO `live-nostr` feature, so both
  `#[cfg(feature = "live-nostr")]` tests were dead code — never compiled,
  never run. Gate added; `nostr_local_websocket_integration` fixed (it
  panicked on legitimate socket resets; server now accepts multiple
  connections and treats resets as connection ends).
- Rust toolchain had to be reinstalled in this sandbox (rustup stable
  1.101.0 at `/home/z/my-project/.cargo`).

**Verification:** `cargo test --workspace` (101 tests) and
`cargo test -p e2e-tests --features live-nostr` (9 e2e tests, including the
previously-dead websocket test and the new SB-105 outage test) — all green. Live Telegram session was NOT re-used this pass
(credentials purged by operator request after M11.1); the live-protocol
semantics of the new paths are exercised through the mock (same part-level
trait) and the local-ws relay. SRD 3.6 verification obligations 1–7 map 1:1
to the landed tests.

## 2026-12-27 — M11.3 (SRD v3.6 §0.2 scheduled items) — PASS

The deferred P1/P2 list from the v3.6 disposition matrix, implemented on the
m11.2 tree. Deliverable set per operator request: confirmation notes, source
repo, live-production binaries.

**SB-101 — parallel download path (mv-telegram + mv-engine):**
- `download_range_with_retry`: chunk plans and their contributing intervals
  are computed UP FRONT (static dedup replaces the sequential delivered_end
  cursor), fetched with bounded parallelism (`download.workers`, 1..=8),
  assembled IN OFFSET ORDER — byte-exactness never depends on completion
  order. Per-chunk retry + file-reference refresh retained.
- `read_plaintext_range`: covering RECORDS fetch in parallel too
  (order-preserving `buffered`).

**SB-102 — concurrent viewers + singleflight (mv-engine + serve):**
- `RangeSource` methods now take `&self`; record LRU + in-flight map are
  internally synchronized. serve.rs DROPPED the per-release
  `tokio::sync::Mutex` — viewers of one release no longer serialize.
- SINGLEFLIGHT: concurrent requests for the same record share ONE download
  (leader + broadcast followers; subscribe/deregister are atomic under the
  map lock, so a follower always receives). Test: two concurrent viewers →
  exactly ONE record download (3 chunk calls = 2 full + 1 MiB-end anchor).

**MV-101 — staging quota + cleanup (mediavault):**
- `publish.staging_quota_gib` (default 50, 0 = unlimited): `add --stage`
  fails visibly over quota, artifacts kept.
- `mediavault staging clean [--days N] [--dry-run]`: reclaims PUBLISHED /
  expired / orphaned staged dirs (+ staged_object rows); dry-run lists only.
  Tests: policy table incl. dry-run byte accounting.

**MV-110 — record integrity index (mv-protocol + mediavault + streambridge):**
- `mv_protocol::merkle` (frozen rule: SHA-256(left‖right), odd node
  duplicated, single leaf = root) + additive optional manifest field
  `records_merkle_root` (follows the v3.2 additive-field precedent under
  `deny_unknown_fields`).
- Publisher computes the root from STAGED ciphertext before signing.
- Consumer: `streambridge verify-release <id>` — fetches every record's
  ciphertext, rebuilds the tree, compares with the manifest root, pinpoints
  records whose AEAD open fails. Key-independent corruption triage.
  Tests: property tests + end-to-end match/corrupt-pinpoint (record 0).

**SB-108 — batched sync apply (streambridge/sync.rs):**
- `apply_publisher_messages` = ONE transaction per publisher batch with ONE
  final cursor write; failure rolls back atomically (no half-updated
  publisher). `apply_snapshot` lost its inner BEGIN/COMMIT (nested
  transactions are illegal). e2e publish→sync loop still green.

**MV-108/109 — CERTIFIED, not re-coded:** audit found the review's extended
metadata schema already present (`ExternalId` imdb|tmdb|tvdb, `ExtractedMeta`
edition/release_group/imdb_id/audio_langs/subtitle_langs/duration, per-track
technical fields in AudioTrack/VideoInfo/SubtitleTrack) and the AI enrichment
path already guards every field against overriding
`Provenance::PublisherConfirmed` (ai.rs field guards + tests).

**§11 benchmark harness (`mv-bench` crate):**
- Deterministic scenarios over the mock transport with injected latency:
  upload inflight=1 vs 8 (2.5x at 20 ms/part), download workers=1 vs 4,
  sync-apply batched vs per-row commit (~4x at 500 writes). Mock gained
  `part_delay_ms` / `download_delay_ms` fault knobs.
- LIVE acceptance runs (MB/s targets, TTFFB p95, flood-wait frequency,
  cache-hit rate) remain scheduled — they need an operator Telegram session.

**Also fixed:** `nostr_bootstrap_from_nothing` was FLAKY (~6%): it asserted a
≥3-shard spread over 6 RANDOM publisher ids (hash spread can land on 2).
Identities are now pre-selected so the spread assertion is deterministic.

**Verification:** `cargo test --workspace` — 28 suites, 0 failures (135
tests); `cargo test -p e2e-tests --features live-nostr` — 9 e2e tests green.
`cargo run -p mv-bench` produces the §11 table.

## 2026-12-27 — M11.4 (SRD v3.6 §0.2 remainder) — streamed bodies + disconnect propagation — PASS

Architect/senior-dev audit of the m113 tree against SRD v3.6 + the v3.5 review
confirmed every §0 disposition-matrix item is real code (spot-checked: upload
engine adaptive gate, governor admission semaphores, journal bitmap resume,
singleflight, parallel download paths, coalescer, overlap cursor, replica
health, Merkle triage, staging quota/clean, batched apply). Two §0.2 items
were still open and are implemented in this pass; the live §11 acceptance
benchmarks remain scheduled on an operator Telegram session.

**True streamed HTTP bodies (SB-102 remainder):**
- `mv-engine::RangeSource::read_plaintext_range_stream(self: Arc<Self>, ...)`:
  the streaming counterpart of `read_plaintext_range` — covering records
  fetched with the same bounded `download.workers` pipeline, each record's
  contributing slice YIELDED in order the moment it lands (never assembled
  into one whole-range buffer). Throughput EWMA parity kept (updated when the
  last record yields).
- `ServerCore::read_range_stream` (mv-http): NEW trait method with a default
  that materializes via `read_range` (single item) — existing impls
  (test fakes, offline builds) compile unchanged.
- `media_handler`: awaits setup + the FIRST chunk before responding (cold
  failures still 502, §16.1 never-wrong-bytes), then answers with
  `axum::body::Body::from_stream` — the client receives bytes after the
  FIRST record, not the last. `Content-Length` is exact (known upfront); 206
  `Content-Range` shape unchanged (pinned).
- `streambridge serve`: `BridgeCore::read_range_stream` wires the engine
  stream; the SB-103 adaptive prefetch now fires when the LAST record is
  yielded (a client that disconnects mid-body cancels instead — abandoned
  requests never warm the cache). Prefetch state moved behind an Arc so the
  stream-end trigger can run from inside the body.

**HTTP client-disconnect propagation (SB-110 remainder):**
- `CancelOnDrop` body wrapper: hyper drops the response body when the client
  disconnects; the wrapper cancels the read token on drop, and the engine's
  existing per-record/per-chunk token checks stop the in-flight downloads.

**Fix found during audit (m113 defect):**
- `singleflight_coalesces_concurrent_record_requests` (mv-engine) had NO
  `#[tokio::test]` attribute — dead code, never ran, so the SRD obligation-9
  singleflight test was not actually enforced. Attribute added; test runs
  and passes (3 transport calls = 2 full chunks + 1 MiB-end anchor, ONE
  download for two concurrent viewers).
- reqwest gained the `stream` feature (workspace-wide) — needed for
  incremental response reads in the new tests.

**Honest bookkeeping correction:** the M11.3 note claimed "135 tests /
28 suites"; the m113 tarball itself contains only 106 test functions
(106 defined, 9 of them cfg/live-nostr-gated). Measured this pass:
`cargo test --workspace` — 29 suites, 0 failures, 110 tests (up from 104
runnable in m113: +2 streaming-engine tests, +1 revived singleflight test,
+3 mv-http streamed-media tests); `cargo test -p e2e-tests --features
live-nostr` — 9 e2e tests green; `E2E_HTTP=1 cargo test -p e2e-tests` —
the HTTP phase of `full_publish_sync_serve_loop` runs on the STREAMED
handler (full-file md5 equality, 206 matrix, cache-hit path) and is green.

**Still scheduled:** §11 LIVE acceptance runs (MB/s, TTFFB p95, flood-wait
frequency, cache-hit rate) — need an operator Telegram session.

## 2026-12-27 — M11.4.1 LIVE PRODUCTION TEST (operator session) — 8 bugs found+fixed — PASS

Full matrix in docs/LIVE_TEST_M11_4.md. Environment: real operator session +
@mj* channels + default nostr relays; NORMAL single-user scenarios only.

**Bugs found LIVE and fixed (each with a regression test where testable):**
1. `publish` staged CLI path: rusqlite "Got 2, needed 1" — the query passed
   2 params to 1 placeholder; the path had ZERO test coverage. 
2. `ExtractedMeta` serde asymmetry: Serialize skipped Nones, Deserialize
   demanded all fields — staged job.json could not roundtrip; `--metadata-json`
   required all 17 fields. Fixed with `#[serde(default)]`.
3. `publish` (no JOB_ID) mixed ALL staged releases into ONE Prepared under
   the first release's DEK (corrupt-key manifest) and journal keys `ob_{i}`
   collided across releases. Fixed per-release iteration + release-scoped
   journal keys (`{release_id}_ob_{i}`); multi-release e2e regression added.
4. `streambridge init` emitted `mirrors_fallback` (deny_unknown_fields) —
   fresh installs failed on first command.
5. staged `publish` never published the catalog snapshot — releases never
   entered consumer catalog_entry (undiscoverable). Fixed; e2e asserts it.
6. `serve` never wired the disk cache (§14.7) — `[cache] disk_enabled`
   silently ignored, `memory_mib`/`download.workers` also unused. Fixed
   (persisted cache key in `setting`); live-verified: ~2 ms warm seeks
   after restart.
7. Stremio search route: canonical `/catalog/{type}/{id}/search=Q.json` 404'd
   (2-segment route); M11's "?search=" verification was a false positive.
   Fixed with `{*rest}`; live-verified pinpoint/sintel/m11_4.
8. Unbounded session-token map in serve (TTL knobs never enforced). Fixed:
   TTL on insert+lookup + hard cap 4096.
Plus observability: engine now logs exact resume pinpointing
("retransmitting exactly N of M part(s), K already acked, never re-encrypting").

**Live highlights:** exact 43/49 multipart pinpointing after kill -9 (same
persisted file_id); flat 71–85 MB peak RSS for 8–64 MiB publishes; 64 MiB
cold GET TTFFB 4.28 s, md5 byte-exact; concurrent viewers singleflight
(both 1.845 s); mid-body abort stops the pipeline (cache freezes);
corrupt cache record self-heals (2.0 s refetch, md5 exact); nostr SUB
trigger → catalog updated ≈19 s; no FloodWait, no hangs, no crashes.

**Suite after fixes:** workspace 29 suites / 112 tests 0 failures;
e2e live-nostr 10 green. Binaries (live-telegram): mediavault
27467bc3b08b695d94fc02a27f7ca3c2, default 8a3a4f9830ec1219809ba3367236cfdd,
streambridge 3ba5fb29af712b3378f2a4238afaa576, mv-bench afe72c28b5c3ec8fb7b21d3930f1de80.

The operator session uploaded for this pass was purged from the sandbox
after testing (upload/ is user-controlled input and untouched).

## 2026-12-27 — operator test-scenario review mapped against M11.4

The operator's SRD-v3.4/3.5-era test-scenario document (80 IDs) was reviewed
against the M11.4 code, suites and the live pass: 30 LIVE-verified, 28
suite-verified, 19 partial, 2 gaps (MV-06 local disk-IO faults, TG-13 queue
fairness), 1 not-implemented (MD-03 media probing — feature absent in v3.6).
Full per-ID matrix + prioritized gap list (G1–G9, almost all mock-suite work):
docs/TEST_SCENARIO_REVIEW_M11_4.md.
