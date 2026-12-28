# BLOCKERS.md

## BLOCKER-1: metadata-channel history enumeration — RESOLVED (2026-12-25)
- Resolution: added `list_metadata_messages(channel, after_message_id, limit, cancel)` to the `TelegramTransport` trait (SRD §20 extension, recorded in IMPLEMENTATION_NOTES.md).
  - MockTransport: idempotent per-invite channel resolution + full-document reconstruction from stored parts; tested for cursor, ordering, content identity, limits and fault isolation.
  - LiveTransport (behind `--features live-telegram`): `channels.getHistory` batches of 100 above the cursor, then full-document fetch via `upload.getFile` chunks — exact uploaded bytes.
  - sync.rs: batched enumeration from the persisted cursor until channel exhaustion; verified snapshot/event signature before any catalog write.
- Status: closed. Verified end-to-end over the mock (publish → metadata channel → enumeration → catalog apply).

## BLOCKER-3: encrypted-at-rest disk cache — RESOLVED (2026-12-25)
- Resolution: `mv-engine/src/disk_cache.rs` implements the §14.7 cache:
  - per-record files `nonce(24) ‖ XChaCha20-Poly1305 seal(plaintext)` under a per-release key HKDF-SHA256(ikm=local cache key, salt=release_id, info="mv.cache.v1");
  - tamper/corruption = miss + delete (never bad bytes), tested;
  - LRU-by-mtime eviction to the configured limit, newest entry always kept;
  - wired into `RangeSource::fetch_record` (memory LRU → disk → network → back-fill both) and surfaced via EngineConfig.
- Status: closed. Unit tests cover round-trip, ciphertext-at-rest, tamper recovery, cross-release isolation, eviction, clear.

## BLOCKER-2: live Telegram gates need real credentials — OPEN (cannot be closed here)
- Frozen decision affected: §22.2 M4/M6 live checklists, §23.1 acceptance
- Exact failure: no Telegram account/api_id exists in this sandbox; login, channel setup, a real 2 GB publish and Stremio playback cannot be executed. The SRD forbids faking live results.
- Options considered: none available.
- Recommendation: execute docs/OPERATIONS.md live checklist with real credentials and record measured numbers in IMPLEMENTATION_NOTES.md.
- Status: remains the only open blocker; blocks final acceptance only.

## KNOWN ISSUE — RESOLVED (2026-12-25): serve hung on every request
- Root cause (two real bugs, confirmed by a hanging real `streambridge serve` + a passing dummy-core router test):
  1. `streambridge serve` (main.rs) bound the TCP listener but never polled `axum::serve` — it awaited Ctrl-C directly, so connections sat in the accept backlog forever.
  2. `BridgeCore::release_row` and `BridgeCore::container_for` (serve.rs) acquired the same `std::sync::Mutex` twice in one call — instant deadlock on every catalog/meta/stream route once serving worked.
- Fixes: serve now runs `axum::serve` with graceful Ctrl-C shutdown (+ `--watch` periodic refresh task); both double-locks replaced with a single guard.
- Verification: direct curl returns manifest/catalog/meta; e2e full loop (publish → sync → catalog → HTTP Range → byte-identical read → 206s → 416 → disk cache) passes; workspace 74 tests green.
