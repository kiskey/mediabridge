# MediaVault + StreamBridge — M10 source repository (SRD v3.3)

Full Rust workspace for both production binaries, spec `docs/SRD-v3.3.md`
(single source of truth). Delivery log: `IMPLEMENTATION_NOTES.md`,
`BLOCKERS.md`.

## M11 (v3.4): Nostr discovery fabric

The signed bootstrap is published to a two-tier Nostr relay fabric
(`mv-nostr` crate, NIP-01 kind 30078, BIP-340 Schnorr): the publisher's shard
relays + the root relays (failover copies), quorum-checked and never fatal.
Consumers discover via the directory channel when configured AND via the
fabric always — shard index → parallel shard scans → root failover — with a
5-step verification chain (event id → Schnorr → Ed25519 content → key
binding). Paste services are REMOVED (SRD v3.4 §8.8). See `docs/SRD-v3.4.md`.

## Layout

- `crates/` — mv-protocol, mv-crypto, mv-identity, mv-mirrors, mv-store,
  mv-meta, mv-telegram, mv-engine, mv-http
- `apps/mediavault` — publisher CLI; `apps/streambridge` — consumer CLI
  (sync/serve/stremio/directory), including the M10 parallel publisher sync
  (`apps/streambridge/src/sync.rs`)
- `tests/e2e` — end-to-end suite (81 tests / 26 suites across the workspace)
- `docs/` — SRD v3.3 + v3.2, PROTOCOL, OPERATIONS, TEST_PLAN, EXAMPLES

## Build (host: Linux x86_64, stable toolchain, `rust-toolchain.toml` pins stable)

```bash
# default (mock transport; runs the full test suite)
cargo test --workspace

# production: both binaries with the live Telegram transport
RUSTFLAGS='-C link-arg=-Wl,--allow-multiple-definition' \
  cargo build --release --features live-telegram -p mediavault -p streambridge
```

The `--allow-multiple-definition` linker flag is REQUIRED for live builds:
rusqlite (bundled sqlite3) and libsql-ffi (grammers session) both embed a
private sqlite3 copy; lld rejects the duplicate symbols without it.

Output: `target/release/mediavault`, `target/release/streambridge`.

Reference MD5s of the live-verified M11 release build (live-telegram,live-nostr):
- mediavault / mediavault-live-telegram: 03297f0737f4829bc873503541713b72
- streambridge: 9eed42750ddfe55b1de4b286d082af34

M11: nostr discovery fabric (SRD v3.4) — build with
`--features live-telegram,live-nostr`; without `live-nostr` only `mock://`
relay pools work (clean error on wss://).

## Run (live)

Publisher: `mediavault --data-dir <dir> telegram login` → `channel add`
→ `add <file> --publish --yes`. Consumer: `streambridge --data-dir <dir>`
with config `[telegram] api_id/api_hash/session_file`, `[directory]
channel = <directory channel>`, then `streambridge sync` (parallel pool,
`[sync] max_publishers_parallel`, default 4) and `streambridge serve`.
See `docs/EXAMPLES/` and `docs/OPERATIONS.md`.
