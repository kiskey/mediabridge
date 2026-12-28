# M11 Live Production Test Report — 2026-12-26

Binaries: M11 release builds (`live-telegram,live-nostr`), mediavault md5 `ebcd629caf9f94824119da1520588be8`, streambridge md5 `9eed42750ddfe55b1de4b286d082af34`.
Environment: real Telegram account session (`livetest/consumer2`), real channels (`@mjcatalog_test`, `@mjmanifest_test`, `@mjdirectory_test`), real Nostr relays over WebSocket. **No mocks.**

## Samples

Three genuinely playable H.264/AAC MP4s encoded from test footage (ffprobe-verified):
1080p 3.6 MB · 720p 1.9 MB · 480p 1.0 MB — one title, "M11Live Test" (2010).

## TEST A — publish + update via directory channel AND nostr relays ✅

| Step | Directory channel | Nostr fabric (WebSocket) | Result |
|---|---|---|---|
| publish 1080p | `mvd-…-10.json` posted, seq 10 | primal ✓ shard + root, damus ✓ root (nos.lol timeout, wine 403) | release `rl_2355…` active |
| publish 720p | seq 11 | primal ✓ both tiers (damus flapped 503) | release `rl_1547…` active |
| **update** 480p | **seq 12** | primal ✓ both tiers, damus ✓ | release `rl_f96e…` active |
| re-publish (clean binary) | — | primal ✓ + damus ✓ both tiers, "fabric publish ok" | no debug output |

Read-back verification (independent probe client, REQ only): primal serves the
latest event with `d = mv-dir/pub_8763…@mv-root`, `registry_sequence: 12`,
`nostr_pubkey == event pubkey` (binding intact). damus briefly held the stale
seq-10 copy during a 503 flap — live proof of why consumers resolve by
`registry_sequence` across redundant relays. Relay failures were isolated and
quorum held every time (§8.7.5).

## TEST B — nostr-only discovery (fresh consumer, NO directory channel) ✅

`livetest/nostronly`: directory disabled, `order = "nostr-only"`, roots =
primal + damus. First `sync` (70 s): **5 records seen on the fabric, 5
publishers accepted, 32 metadata docs applied**. Catalog contains
"M11Live Test" in **all three qualities** (1080p/720p/480p) plus the older
Sintel/sample titles — the entire chain ran from **relays alone**: discovery →
Ed25519+binding verification → metadata sync over Telegram → SQLite+FTS5.

## TEST C — telegram-first with dead directory → nostr failover ✅

`livetest/failover`: `order = "directory-first"`, directory pointed at
`@mjdirectory_gone_404` (unresolvable = outage/deletion). Directory scan
failed (retriable state, never a withdrawal signal), fabric carried discovery:
5 records seen, catalog fully recovered (32 docs, 64 s). `stremio test`: all
endpoints OK.

## Full pipeline on the nostr-only consumer ✅

`streambridge serve` live on 127.0.0.1:9761:

- **Manifests**: 8/8 cached + verified (eager), incl. all three new qualities.
- **Catalog**: `/stremio/catalog/movie/movie.json` → M11Live Test, Sintel, sample 10s.
- **Search (FTS5)**: `?search=M11` → correct title.
- **Multi-quality streams** (§14.10): `/stremio/stream/movie/ti_8714….json` →
  3 streams, quality in description (`1080p • AAC • …`).
- **Playback + seek latency** (Range GET on `/m/{token}`, live Telegram ranges):

| quality | head TTFB | seek 50% | seek 90% | bytes served |
|---|---|---|---|---|
| 1080p | 1 ms | 2856 ms (cold live range pull) | 706 ms | 3.7 MB |
| 720p | 1 ms | 886 ms | 1 ms (warm) | 1.9 MB |
| 480p | 1 ms | 0 ms (warm) | 0 ms | 1.0 MB |

- **Byte preservation**: full-file MD5 of served plaintext == source file MD5
  for **all three qualities** (encrypt → upload → range fetch → decrypt → serve).
- Multi-quality consumer update: consumer2 (telegram-first) picked up all three
  qualities with 6 applied docs in 2 s (warm sync).

## Notes

- `relay.damus.io` flapped 503/OK across attempts; `nos.lol` times out and
  `nostr.wine` 403s from this sandbox's egress. **primal.net carried every
  write**; quorum (1-of-N) never failed. Private deployments should run their
  own relays (§8.7.5 rule 6).
- A leftover debug `eprintln!("PROBE …")` from e2e debugging was found in the
  first build, removed, and the binaries rebuilt + re-verified end-to-end.
- The 4 stray test records on primal remain visible to any consumer (they are
  cryptographically valid); the §8.5 allowlist gate (`accept_publishers`)
  keeps them out of curated deployments.

---

# M11.1 Live Verification — 2026-12-26 (gaps 1–5, SRD v3.5)

Binaries: mediavault md5 `fc0b84efd92ba592b480f224eb3d7d29`, streambridge md5 `73bea527ccc2ce9cb4afc00fefd7a57f` (rebuilt after the listener path fix). Spec: `docs/SRD-v3.5.md`.

| Test | Result |
|---|---|
| §8.7.5 r4 — `channel add/verify/remove meta2` on the live session | seq 13 and 14 auto-published to directory (`mvd-…-13/14.json`, messages 14/15) + nostr (shard/root acks each time); second `verify` correctly no-oped (unchanged fingerprint) |
| §8.7.6 r1 — `serve --watch` interval | real cycles at 08:11:48, 08:11:59, 08:12:21 (SUB-triggered) and **08:15:26 (pure 180 s interval tick)** — 4 cycles total (`watch_live_m111.log`) |
| §8.7.6 r2 — persistent SUB realtime | seq-15 publish at ~08:12:15 → primal SUB delivered → trigger → cycle 08:12:21 accepted seq 12→15 (~6 s). Primal replays stored events at subscribe, so even the FIRST cycle was SUB-triggered |
| §8.7.6 r4 — staleness hints | `fabric_seq_hint` populated; `nostr status` prints `seq hints (… max_seq=15 …)`; damus 503 isolated without regression |
| §8.7.6 r3 — parallel root failover | "root failover" scans in every cycle (no shard index on public relays) under the shared semaphore |
| Both discovery modes re-verified | `failover` (dead directory → nostr): bootstrap seq 15; `consumer2` (telegram-first): seq 15; `nostronly`: seq 15 |
| Full pipeline on m11.1 | stremio all endpoints OK; 3 quality streams; cold seek-50% TTFB 1074/2681/4172 ms (fresh process → live Telegram range pulls); full-file md5 == source for ALL qualities |

Notes: a libsql-before-rusqlite init-order panic in the first channel-mutation build was fixed (transport built before any rusqlite open, like the Directory arm); the SUB listener task initially opened the data dir instead of the DB path — fixed, rebuilt, re-verified live.
