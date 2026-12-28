# MediaVault + StreamBridge v3 — Enhancement Specification (M11.1)

**Document:** `mediavault-streambridge-requirements-v3.5.md`
**Version:** 3.5 — an ENHANCEMENT PASS on top of v3.4. This file is normative for everything it restates; for all other sections `SRD-v3.4.md` remains the source of truth. Where this file conflicts with v3.4, **this file wins**.
**Status:** Implemented and live-tested (see `docs/LIVE_TEST_M11.md` and `IMPLEMENTATION_NOTES.md`, 2026-12-26).
**Scope:** the five M11 gap fixes in the discovery/registry update path. No frozen v3.4 decision is weakened; each rule below tightens or extends §8.6/§8.7.

---

## §8.7.5 Publisher registry publish — additions (v3.5)

**Rule 4 (channel change = registry update).** A change to the publisher's channel topology — `channel add`, `channel remove`, or `channel verify` of a metadata, storage or directory channel — is itself a registry update. `mediavault` MUST, immediately after such a mutation:

1. Compute a SHA-256 fingerprint over the channel table (`label`, `kind`, `invite_hash`, `tg_channel_id`, `verified`, ordered by `label`, domain-separated per field) and store it in `channels_hash` BEFORE publishing.
2. If the fingerprint differs from the stored one: bump `registry_sequence` and publish the re-signed bootstrap envelope to BOTH registries — the directory channel (`§8.6.4`) and the nostr fabric (`§8.7.5` rules 1–3) — without waiting for the next release publish.
3. If the fingerprint is unchanged: no-op.
4. A failed publish is a retriable §18.2 state. The hash is NOT rolled back (the change is real); the next `directory publish`, `nostr publish` or release publish redoes it.
5. The CLI MUST print the outcome: `channel set changed — registry update auto-published (registry_sequence N, nostr shard acks A, root acks B)`.

Implementation: `pipeline::auto_registry_update` (`apps/mediavault/src/pipeline.rs`), wired into the `Cmd::Channel` dispatch (`apps/mediavault/src/main.rs`).

## §8.7.6 Consumer fabric discovery — restated with v3.5 rules

**Rule 1 (one shared sync cycle).** The merged discovery+sync cycle (directory scan → fabric cycle → stored-bootstrap merge → parallel metadata sync) MUST live in a single function shared by the `sync` CLI command AND the background refresh of `serve`. No second, diverging implementation.

**Rule 2 (persistent SUBSCRIPTION; near-realtime).** When serving with `--watch` and `[nostr] subscribe_updates = true` (default):

- The consumer MUST keep one persistent NIP-01 SUB open per root relay, bounded to 4 relays, filtered to the MV event kind (30078).
- The listener MUST reconnect with exponential backoff (base ≥ 250 ms, cap 30 s) and, on reconnection, re-issue the REQ with a `since = now` cursor so a dropped socket neither loses events nor replays old ones. `EOSE` is not terminal; the SUB stays open.
- An event triggers a sync cycle ONLY if it verifies (BIP-340 `verify_event`) AND its `d` tag is `mv-dir/<pid>@<tier>` AND `<pid>` is already in the consumer's `bootstrap_cache` (a followed publisher). Unverified or unknown-publisher events never trigger a sync.
- Triggers are debounced: a burst coalesces into ONE sync cycle (2 s window).
- The interval cycle (`sync.interval_seconds`, min 60 s) remains the correctness fallback; SUB delivery is advisory latency optimization only.
- The listener is best-effort: it is spawned only under `live-nostr` builds; offline builds fall back to interval polling silently.

Implementation: `mv_nostr::subscribe_updates` (`crates/mv-nostr/src/live.rs`), `streambridge::nostr::spawn_update_listeners` + `is_followed_publisher_update`, and the watch loop in `Cmd::Serve` (`apps/streambridge/src/main.rs`).

**Rule 3 (root failover scan — parallelized).** The root failover scan (`t = mv-root`, limit 2000) MUST query root relays in parallel, bounded by the SAME `max_parallel_relays` semaphore as the shard scans. A large root set no longer multiplies failover latency by the relay count.

**Rule 4 (cross-cycle staleness hint).** For every publisher record verified in a fabric cycle, the consumer MUST remember the newest `registry_sequence` ever verified, in a `fabric_seq_hint` table. If a later cycle is served only older copies (relay flap / partial reachability), the consumer MUST: keep the last-good bootstrap (never regress — the §8.2 rules already guarantee this), log a warning, and report the tuple `(publisher, served seq, newer seq)` in the fabric report and in `nostr status` (`seq hints` section). The hint table:

```sql
CREATE TABLE IF NOT EXISTS fabric_seq_hint(
    publisher_id TEXT PRIMARY KEY,
    max_seq INTEGER NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')));
```

## §A.2 `streambridge` config — addition (v3.5)

Under `[nostr]`:

```toml
# M11.1 (§8.7.6 rule 2): persistent root-relay SUBs while serve --watch runs;
# a verified fabric event for a followed publisher triggers an immediate sync.
subscribe_updates = true   # default true
```

Unknown fields remain denied (`deny_unknown_fields`); v3.4 configs load unchanged.

## §B.2 StreamBridge DDL — addition (v3.5)

`fabric_seq_hint` as defined in §8.7.6 rule 4 above; created lazily by the fabric cycle (`CREATE TABLE IF NOT EXISTS`), no migration-version bump required.

## Verification obligations (v3.5)

1. Channel change (`channel verify`/`add`/`remove`) on the live session publishes the update to BOTH registries automatically and prints the outcome (§8.7.5 rule 4).
2. `serve --watch` performs a real sync cycle on interval ticks (not a stub) — observable in logs.
3. A publish on the fabric during `serve --watch` triggers a near-immediate consumer sync via the persistent SUB (live-verified end-to-end).
4. A stale-copy cycle (relay flap) is reported via the hint table and `nostr status`, with no catalog regression.
5. The root failover scan honors `max_parallel_relays` (code review + live `nostr discover` with root fallback forced).
