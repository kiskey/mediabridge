# TEST PLAN (SRD §21 expanded)

Executed green in this build (`cargo test --workspace`, 65 passed / 0 failed):

- §21.1 crypto: KATs from tests/vectors/crypto.json (record wire hash, DEK wrap, HKDF table) + negative tests (corrupted tag, truncated wire, wrong index/release-id/nonce-prefix, non-final short record) — mv-crypto.
- §21.2 metadata parser: table-driven (movies, SxxExy variants, multi-episode, tt folders, HDR/quality/lang tags, malformed), provenance asserted per field, proptest no-panic over random filenames — mv-meta.
- §21.3 layout/mapping: record_count math for all {1,2,4} MiB × edge sizes, object cutting at record boundaries, tail derivation, offset inversion, first_covering_record property — mv-engine.
- §21.4 Telegram (mock): upload/download round-trip, flood/premium-wait, file-reference expiry + refresh, permission loss, missing message, resume with fresh file_id, alignment property (no MiB straddle, legal limits) — mv-telegram.
- §21.5 byte preservation: multi-object encrypt→pack→decrypt round-trip equals original bytes (incl. empty file, 1-byte, exact-record, multi-object) — mv-engine packer + range tests.
- §21.6 HTTP/Stremio: Range parse matrix (206/416, suffix, multi-range→416), content-type map, add-on manifest shape, CORS per route (self_test) — mv-http.
- §21.6 FTS: search pipeline (external-id → FTS5 prefix → LIKE fallback), tombstone removal, rebuild, self-check — mv-store. (100k-entry p95 benchmark to be added to CI per M6 gate.)
- §21.7 resilience: replica failover mid-stream serves correct bytes and records circuit failures; session TTL/idle invalidation; journal-backed resume (mock).
- §21.8 hygiene: clippy-clean paths targeted; no unwrap/expect in network/crypto serving paths (allow-listed in tests/bootstrap); no TODO/unimplemented in shipped code paths.
