# MediaVault + StreamBridge v3 — Consolidated Architecture & Software Requirements Specification

**Document:** `mediavault-streambridge-requirements-v3.md`
**Version:** 3.4 (supersedes 3.3 as the single source of truth; v3.4 adds the M11 Nostr discovery fabric — §8.7 — and REMOVES the paste-mirror subsystem, §8.3-old)
**Status:** Frozen baseline for implementation. This document is the single source of truth.
**Date:** December 26, 2026 (v3.4)
**Intended implementer:** an autonomous coding LLM (GLM Flash) working without access to any prior conversation or prior source tree.
**Deliverable of record:** two complete, release-built Rust binaries — `mediavault` and `streambridge`.

---

# 0. How to Use This Document (MUST READ FIRST)

You are the implementation agent. Nobody is available to answer questions. Rules:

1. **This document is complete and self-contained.** Do not assume access to any other specification, chat history, or source repository. Every fact you need is in this file or at the official reference URLs in Appendix E.
2. **Decisions in Section 4 are FROZEN.** You must not silently replace, remove, or "simplify" any of them. If a frozen decision is impossible to implement, STOP, and write a blocker report (Section 0.1) instead of improvising.
3. **Everything marked `MUST` is mandatory.** `SHOULD` is a strong default you may deviate from only with a written justification in the code comments and in `IMPLEMENTATION_NOTES.md`. `MAY` is optional.
4. **Never fake success.** No placeholder functions that return success without doing the work. No `todo!()` in shipped code paths. Every feature is either implemented, or listed as a blocker.
5. **Never invent Telegram behavior.** Only use MTProto methods documented at `core.telegram.org` (Appendix E) and behaviors exposed by the selected Rust client library. Unknown behavior → blocker report, not guessing.
6. **Byte-exact contracts.** Sections 6 (crypto), 11 (manifest) and 12 (catalog) define wire formats. Where this document writes "frozen byte layout", two independent implementations must interoperate. Follow them exactly.
7. **Deliver in the milestone order of Section 22.** Every milestone ends with a compiling, tested workspace. Do not begin the next milestone until the current one passes its acceptance gate.
8. **Tests are requirements.** The test obligations of Section 21 are part of the definition of done, not optional extras.
9. **Honesty about live-network facts.** Some properties (real throughput, live Telegram limits) can only be measured. The spec says which numbers are targets versus verified facts. Never present a measurement you did not perform.

## 0.1 Blocker report format

When you cannot implement something, write `BLOCKERS.md` at the workspace root, one entry per blocker:

```markdown
## BLOCKER-<n>: <title>
- Frozen decision affected: <section reference>
- Exact failure: <error text / missing library capability / platform constraint>
- Options considered: <alternatives with tradeoffs>
- Recommendation: <what you would do if authorized>
- Status: <blocks milestone Mx gate yes/no>
```

## 0.2 Implementation notes

Maintain `IMPLEMENTATION_NOTES.md` at the workspace root: a dated log of every SHOULD-level deviation, every third-party API quirk you discovered, and every assumption you had to make. This file is a deliverable.

## 0.3 Change log (v3.1, v3.2, v3.3, v3.4)

**v3.1 — live-verified corrections (December 26, 2026).** Applied after the first full live Telegram test cycle (30 MB publish → manifest → snapshot → mirror → consumer sync → HTTP 206 range playback, served bytes md5-identical to the original):

- `download.part_bytes` / `upload.getFile` limit **1 MiB is FORBIDDEN**: a 1 MB reply blob exceeds MTProto `Message::MAX_BODY_SIZE` (`MAX_TRANSPORT_BUFFER_SIZE = 0xff000` minus framing) and panics the deserializer. Legal limits are 262144 / 524288 only (§9.5, A.2).
- Full-document fetches MUST request a fixed 512 KiB chunk; a "remaining bytes"-sized limit below 4096 fails with `LIMIT_INVALID`.
- `channel add --id N` is supported: the channel id is stored as `#<id>`; the access hash is learned by scanning the logged-in account's dialogs (`channels.getChannels` rejects `access_hash=0` even for members).
- Public channels are accepted as a user-requested deviation from D5 (§9.2 note).
- The grammers/libsql session MUST be initialized BEFORE any catalog SQLite connection in the same process (bundled-symbol collision rule).
- StreamBridge `sync` and `serve` are wired to the live transport; sync caches signed manifests (`DocType::Manifest` was previously dropped); serve builds a lazy playback engine per release.

**v3.4 — M11 Nostr discovery fabric (December 26, 2026).** Replaces the paste-mirror backup subsystem with a Nostr-relay discovery fabric (§8.7). Research basis: NIP-01 (official nostr-protocol/nips 01.md) — event id = lowercase-hex sha256 of the serialized array `[0, <pubkey hex>, <created_at>, <kind>, <tags>, <content>]` (UTF-8, no whitespace), signature = BIP-340 Schnorr over secp256k1 signing the event id, relays reply `["OK", id, true|false, message]`, kind range 30000–39999 = parameterized-replaceable keyed by `(kind, pubkey, "d" tag)`, filter fields include `authors`, `kinds`, `#<letter>` (first tag value indexed), `since`, `until`, `limit`. Concretely:

- **New crate `mv-nostr`** replaces `mv-mirrors` (the PasteProvider trait, its three adapters, the `mirror` table, both `mirrors` CLI subcommands and every `[mirrors]` config block are REMOVED — §8.8).
- Publishers push their signed bootstrap record as a **kind 30078 parameterized-replaceable event** (`d = "mv-dir/<publisher_id>"`) to a **redundant set of relays**: the publisher's own shard set + the root relays (failover copies). Relay writes are quorum-checked and never fatal (retriable §18.2 states).
- Consumers discover via a two-tier fabric: **root relays** (pre-configured defaults, config-overridable) publish the **shard index**; **shards** are relay subsets that carry the publisher records, scanned **in parallel** for fast learning of all publisher ids. Any single relay — or an entire shard — being down is tolerated by redundancy + root failover.
- Verification chain (§8.7.3): event id recompute → Schnorr verify with the event pubkey → the content is the SAME signed Ed25519 bootstrap envelope → the bootstrap's new additive `nostr_pubkey` field MUST equal the event pubkey. Malformed events (bad id, bad sig, key mismatch, oversized, wrong kind) are rejected and counted, never fatal.
- Discovery order (§8.7.6): directory channel (if configured) is primary; the Nostr fabric ALWAYS runs alongside it as mirror/backup and is the sole bootstrap source when no directory channel is configured; manual import unchanged.
- New deps: `secp256k1` (BIP-340 Schnorr; `rand`, `recovery`, `hashes` features), `tokio-tungstenite` + `futures-util` behind the `live-nostr` feature gate. The mock relay transport is feature-free (§9.7 pattern).
- New tests: §21.10 (shard parallel learning, redundancy failover, malformed rejection, key-binding chain, local-websocket live-client integration). New milestone M11 (§22.2).

**v3.3 — M10 parallel publisher sync (December 26, 2026).** Closes the M9 scaling gap: `streambridge sync` previously iterated publishers serially, making a directory with thousands of publisher ids a multi-hour cold sync. v3.3 makes the bounded parallel pool of §12.7 NORMATIVE and implemented:

- Sync is split into three phases: **plan** (per-publisher cursors + catalog-key derivation, DB thread, sequential), **fetch** (network-only: resolve/join + ≤100-doc history batches; up to `sync.max_publishers_parallel`, default 4, clamp 1–32, publishers concurrently over ONE shared transport — the live transport rate-limits internally), **apply** (envelope open → signature verify → transactional catalog write, one publisher at a time on the caller's `&Connection`, applied in completion order). SQLite never sees concurrent writers; per-publisher results and failure isolation are identical to sequential sync.
- Per-publisher errors (join failure, fetch failure, plan failure) are isolated: logged, counted, NEVER fatal (same semantics as mirror discovery, §8.5). The failing publisher keeps its last-good catalog state (§12.7 rule 6).
- `streambridge sync` prints the elapsed wall time and publisher count; a failed-publisher summary line appears when failures occur.
- Expected scaling: cold sync cost ≈ ceil(publishers / parallelism) × per-publisher RTT instead of publishers × RTT (measured single-publisher ≈ 2–5 s over live DCs). 5,000 publishers at parallelism 4 → ~1–2 h worst case; raising parallelism and per-account flood limits remain the M10+ knobs.
- New e2e gate: parallel sync of N ≥ 2 publishers over the mock MUST land the same catalog rows and applied-document count as sequential sync (§21.9).

**v3.2 — enhancements (December 26, 2026):**

- **Directory channel** (§8.6): a configurable Telegram channel is the live publisher registry. After manifest/catalog publication the publisher id (signed bootstrap record) is published there. StreamBridge discovery STARTS at the directory channel; paste mirrors become the backup/fallback. All updates flow through Telegram channels only.
- **AI metadata enrichment** (§11.4, §13.3, A.1 `[ai]`): configurable OpenRouter model (free-tier supported) extracts maximum metadata from the file name into a frozen, model-independent normalized structure; off by default; never blocks publishing.
- **Multi-quality resolution** (§14.10, §15.6): a matching ladder over external ids (imdb/tmdb/tvdb), aliases and file names returns EVERY quality of the requested title as separate, clearly-labeled streams.

---

---

# 1. Product Overview

## 1.1 Objective

Build **two independent Rust applications** — separate binaries, one shared Cargo workspace — that together form a publisher-to-consumer encrypted media distribution and streaming system using **Telegram private channels as the only storage and metadata transport**, and **Stremio** as the only playback client, integrated through the **Stremio Add-on Protocol** via StreamBridge.

### Application 1 — `mediavault` (publisher)

- Ingest local media files (single files, folders).
- Capture rich metadata from filenames/folders; allow manual correction; optionally enrich via external databases (optional, Phase M7+).
- Encrypt each media file byte-for-byte-preserving with per-release keys (application-level end-to-end encryption).
- Split the encrypted stream into independently authenticated records, packed into large encrypted storage objects.
- Upload objects (plus configurable replicas) to **private** Telegram storage channels selected by distribution policies.
- Publish signed, encrypted manifests, catalog snapshots, incremental events, and a storage-channel registry to a private Telegram metadata channel.
- Publish the signed bootstrap record to the directory channel and the Nostr discovery fabric so consumers can discover the publisher.
- Maintain a durable upload journal; resume interrupted uploads; verify uploaded objects; never publish a manifest referencing unverified objects.

### Application 2 — `streambridge` (consumer)

- Discover publishers through the directory channel and the Nostr discovery fabric (plus manual import fallback).
- Verify publisher identity, signatures, and update chains.
- Join the publisher's private metadata channel, synchronize the signed catalog into a local SQLite database with FTS5 full-text search.
- Expose the unified catalog through the Stremio Add-on Protocol (catalog / meta / stream / subtitles endpoints).
- On playback: retrieve the release manifest, unwrap the content key, download only the encrypted Telegram byte ranges needed, authenticate and decrypt records independently, and serve the original plaintext bytes through a local HTTP Range server so Stremio can play the original file with full seek support, high throughput, and low seek latency.

## 1.2 The two applications are fully independent processes

- `mediavault` is never required to run for `streambridge` to work, and vice versa.
- No shared database file. No IPC contract. Both binaries share the workspace's library crates only.
- Either may use the same or a different Telegram user account (each has its own session).

## 1.3 Final user experience (end-to-end acceptance scenario)

1. Publisher runs `mediavault init`, creates identity, logs into Telegram, configures channels.
2. Publisher runs `mediavault add /path/movie.mkv` and reviews/corrects extracted metadata.
3. Publisher runs `mediavault publish` (or `add --publish`): the file is encrypted, packed, uploaded with replicas, verified; a signed manifest and catalog update are published to the metadata channel; the bootstrap record is published to the directory channel and the Nostr fabric.
4. Consumer runs `streambridge init`, logs into Telegram, runs `streambridge sync`: publishers are discovered through the directory channel and/or the Nostr fabric, verified (§8.5/§8.7.3), catalogs synchronized into local SQLite.
5. Consumer adds the add-on URL (`http://127.0.0.1:PORT/stremio/manifest.json`) in Stremio.
6. Consumer browses/searches the catalog in Stremio; opens a title; sees every publisher release and quality as a separate stream.
7. Consumer selects a release; Stremio plays the original media bytes served by StreamBridge's local HTTP server, with pause, resume, forward/backward seek.
8. Definition of success: Stremio plays the original source file; seeking to any position does not download preceding bytes; memory stays bounded; the fully-downloaded file's SHA-256 equals the original's.

## 1.4 Design goal priorities (use to resolve ambiguity)

In order: (1) correctness and cryptographic soundness; (2) byte-preservation of original media; (3) no stalling/breakage on Telegram-side errors (graceful degradation, resume, failover); (4) seek latency and playback throughput; (5) search speed; (6) rich metadata; (7) versatility via configuration; (8) code clarity.

---

# 2. Glossary

| Term | Meaning |
|---|---|
| **Record** | The atomic encryption unit: up to `record_size` bytes of plaintext, encrypted with XChaCha20-Poly1305 into `ciphertext ‖ 16-byte tag`. |
| **Object** | A large byte stream (default ~1.8 GB) stored as ONE Telegram document message, containing many consecutively packed records. |
| **Storage channel** | A private Telegram channel holding encrypted media objects. |
| **Metadata channel** | A private Telegram channel holding encrypted, signed control documents (registry, snapshots, events, manifests). |
| **Bootstrap record** | Small signed JSON document that identifies a publisher, its key, and its metadata channel. Published to the directory channel and to the Nostr discovery fabric (v3.4). |
| **Publisher** | Identity (Ed25519 keypair) operating MediaVault. |
| **Release** | One specific media file (one quality/encode) published as an independent unit with its own key. |
| **Title** | A logical movie or series grouping releases. |
| **DEK** | Data Encryption Key: random 256-bit per-release media key. |
| **Catalog secret** | Random 256-bit secret from which catalog/metadata encryption keys and the key-wrap key are derived. Distributed to consumers (open mode: inside the bootstrap record; restricted mode: out of band). |
| **Wrapped DEK** | DEK encrypted under the key-wrap key; stored in the manifest. |
| **Stremio** | The media player application; the only supported playback client. |
| **Add-on** | StreamBridge's implementation of the Stremio Add-on Protocol served from the local HTTP server. |
| **appConfig** | Telegram's live runtime configuration (via `help.getConfig` / `help.getAppConfig`) exposing dynamic limits. |
| **Flood wait** | Telegram `FLOOD_WAIT_X` / `FLOOD_PREMIUM_WAIT_X` error demanding a wait of X seconds. |
| **File reference** | Telegram's perishable byte string needed to download a document; refreshed by re-fetching the channel message. |
| **Directory channel** | One configurable Telegram channel acting as the live publisher registry (v3.2, §8.6): publishers post signed bootstrap records; StreamBridge discovers there first. |
| **Directory record** | A signed bootstrap record posted to the directory channel as `mvd-<publisher_id>-<registry_sequence>.json` (plaintext-signed, NOT encrypted — consumers hold no key yet). |
| **AI enrichment** | Optional, off-by-default metadata extraction from the file name via a configurable OpenRouter model, normalized into the frozen `mv.ai-meta` schema (§11.4). |
| **Quality variant** | A distinct release (resolution/codec/edition) of the same title; all variants are listed as separate streams (§14.10). |
| **Nostr relay** | A NIP-01 append-only event store reachable over WebSocket (`ws(s)://`). Stores events addressed by their cryptographic id; verifies id + Schnorr signature on receipt and answers `["OK", id, ok, msg]` (v3.4, §8.7). |
| **Nostr event** | The NIP-01 object `{id, pubkey, created_at, kind, tags, content, sig}`. `id` = sha256 of the serialized `[0, pubkey, created_at, kind, tags, content]` array; `sig` = BIP-340 Schnorr over the id (v3.4, §8.7.2). |
| **Root relays** | The pre-configured entry tier of the discovery fabric: they carry the shard index and failover copies of publisher records (v3.4, §8.7.4). |
| **Shard** | A deterministic subset of relays owning a slice of the publisher id space: `shard(pub) = int(sha256("mv.shard‖"+pub)[0..4] BE) mod shard_count` (v3.4, §8.7.4). |
| **Shard index** | A signed kind-30078 event (`d = "mv-shard-index"`) published by the fabric operator on the root relays, mapping each shard to its relay set (v3.4, §8.7.4). |

---

# 3. System Architecture

## 3.1 Component diagram

```text
                         ┌──────────────────────────────┐
                         │           MediaVault          │
 Local media files ─────► │ ingest → metadata → encrypt  │
                         │ → pack objects → upload       │
                         │ → verify → manifest → sign   │
                         │ → publish catalog + registry │
                         │ → publish bootstrap          │
                         └──────┬───────────────┬───────┘
                                │               │
              MTProto upload    │               │  WebSocket (Nostr relays,
              (private channels) │               │  root + shards, NIP-01)
                    ┌────────────▼───┐     ┌────▼─────────┐
                    │ Telegram        │     │ Nostr relays  │
                    │ ├ directory ch.│     │ root ─ shard0 │
                    │ ├ metadata ch. │     │  ─ shard1 …   │
                    │ ├ storage ch. A │     │ (bootstrap    │
                    │ ├ storage ch. B │     │  records,     │
                    │ └ storage ch. N │     │  mirror+fb)   │
                    └────────────┬───┘     └────▲─────────┘
                                 │               │
                                 │ MTProto sync + range download
                    ┌────────────▼──────────────┴───┐
                    │          StreamBridge         │
                    │ directory→nostr(fb)→verify    │
                    │ → sync catalog (SQLite+FTS5)  │
                    │ → Stremio add-on endpoints    │
                    │ → session unlock (DEK wrap)   │
                    │ → range engine (map/fetch/    │
                    │   decrypt/assemble)           │
                    │ → local HTTP Range server     │
                    └────────────┬─────────────────┘
                                 │ HTTP (loopback, or LAN if opted in)
                          ┌──────▼──────┐
                          │   Stremio   │
                          └─────────────┘
```

## 3.2 Separation of responsibilities

- **Telegram directory channel** (v3.2) stores only signed bootstrap records as the live registry (§8.6); it is the primary discovery source. Untrusted for integrity; signatures provide it.
- **Nostr relays** (v3.4, §8.7) store only signed bootstrap records as a cryptographically self-authenticating mirror/fallback of discovery: append-only NIP-01 stores, two tiers (root + shards), redundant writes with failover. Untrusted for integrity; the event id + Schnorr + Ed25519 chain (§8.7.3) provides integrity without trusting any relay.
- **Telegram metadata channels** store the encrypted catalog: registry, snapshots, incremental events, manifests, wrapped DEKs.
- **Telegram storage channels** store only encrypted media objects.
- **StreamBridge** combines all sources locally; no global Telegram search; no central server; no other infrastructure.
- **Telegram sees only ciphertext and opaque identifiers.** All metadata that could identify content is inside encrypted payloads.

## 3.3 Trust and threat model (summary; full list in Section 19)

- Telegram, Nostr relay operators, and network intermediaries are untrusted for confidentiality and integrity. Application-level AEAD encryption and the two-signature chain (Schnorr event + Ed25519 record) neutralize them.
- Publishers are trusted by choice: consumers verify signatures but any verified publisher can publish arbitrary content keys — the system is access-controlled (channel membership + catalog secret), not DRM.
- The local device is trusted (local database may hold decrypted catalog data; media cache on disk must be encrypted; plaintext media cache is opt-in and off by default).

---

# 4. Finalized Architecture Decisions (FROZEN)

An implementation MUST NOT silently change these. Each row is normative.

| # | Area | Final decision |
|---|---|---|
| D1 | Applications | Two independent binaries: `mediavault`, `streambridge` |
| D2 | Core language | Rust (stable toolchain pinned in `rust-toolchain.toml`) |
| D3 | v1 target platforms | Linux x86_64/aarch64, Windows x86_64, macOS x86_64/aarch64 (standalone binaries; CLI + local HTTP). Android is a later, separate deliverable (Section 23.2) — the Rust core MUST cross-compile to `aarch64-linux-android` but no APK/UI is in scope |
| D4 | Transport / storage | Telegram MTProto with a user account (NOT the Bot API) |
| D5 | Channel privacy | Storage and metadata channels MUST be **private** channels (invite-link based). Uploading to, or configuring, a public channel MUST be rejected by MediaVault; StreamBridge MUST treat public metadata/storage channels as a configuration error |
| D6 | Discovery | v3.4: the signed bootstrap record is published to (a) the configurable Telegram directory channel (primary, §8.6) and (b) the **Nostr relay discovery fabric** — a two-tier root/shard set of NIP-01 relays with redundant writes, parallel shard reads and full cryptographic verification (§8.7); manual import fallback. Paste services are REMOVED (§8.8). No IPFS, no DHT, no GossipSub, no blockchain, no central backend |
| D7 | Media encryption | XChaCha20-Poly1305 AEAD, per-release random 256-bit DEK, frozen byte-exact record format (Section 6) |
| D8 | Publisher signatures | Ed25519 (`ed25519-dalek`); all published control documents signed; frozen canonical serialization (Section 6.6) |
| D9 | Key derivation | HKDF-SHA256 with domain-separated info strings (Section 6.5) |
| D10 | Record size | Default 1 MiB plaintext, publisher-configurable per release from {1, 2, 4} MiB; recorded in manifest; consumers accept any of the three |
| D11 | Objects | Default target 1,800,000,000 bytes; hard ceiling = live Telegram limit (Section 9.2); object boundaries align to complete records |
| D12 | Distribution | Multiple storage channels; policies: `fill-first`, `round-robin`, `spread` (default `spread`); replica count configurable, default 2; replicas are byte-identical uploads of the same object |
| D13 | Local database | SQLite (WAL mode, one DB per app) with FTS5 for search |
| D14 | Playback serving | Local HTTP server with full Range support (GET/HEAD/206/416) bound to loopback by default |
| D15 | Stremio integration | Real Stremio Add-on Protocol endpoints served by StreamBridge (Section 17), CORS `*` on every add-on route including `/manifest.json` |
| D16 | Media conversion | Forbidden: no transcode, no remux, no container rewrite, no FFprobe dependency; media handled as an opaque byte stream |
| D17 | Metadata extraction | Filename/folder parsing first; manual correction always available; optional AI/external-DB enrichment is a post-v1 optional module (config schema reserved in Appendix A.4), never in the critical path |
| D18 | Original file preservation | Byte-for-byte; decrypted output MUST hash-verify equal to original |
| D19 | Telegram limits | Never hardcode; read live appConfig; obey exact upload/download part constraints (Section 9); flood-wait-aware governors; bounded concurrency |
| D20 | Caching | Bounded memory LRU record cache (default 64 MiB); optional encrypted-at-rest disk cache (default 1 GiB); plaintext media cache off by default and requires explicit opt-in |
| D21 | Secrets hygiene | No keys/tokens in URLs, logs, or Telegram document names/captions (opaque names only) |
| D22 | Dependency policy | Maintained Rust crates only (Section 5.2), pinned in `Cargo.lock`; no hand-rolled crypto |
| D23 | Versioning | Every protocol object carries schema name + major.minor version; unknown major ⇒ reject; unknown fields ⇒ ignore only where the schema allows |
| D24 | Non-goals v1 | Torrent/TorBox ingestion, IPFS anything, DRM, transcoding, background daemons (StreamBridge runs while serving/syncing; exits otherwise), global Telegram search, one-message-per-record storage, mandatory external metadata services |

**Principles that follow from these decisions:** no per-record Telegram messages; never download an entire file just to seek; never buffer an unbounded amount; never trust unsigned metadata; never expose plaintext metadata in Telegram filenames or captions; never claim unverified media properties as fact.

---

# 5. Rust Workspace and Dependency Stack

## 5.1 Workspace layout (normative)

```text
mediavault-streambridge/
├── Cargo.toml                  # workspace, resolver = "2"
├── Cargo.lock                  # committed, pinned
├── rust-toolchain.toml         # pinned stable channel
├── BLOCKERS.md                # per Section 0.1
├── IMPLEMENTATION_NOTES.md    # per Section 0.2
├── docs/
│   ├── PROTOCOL.md            # human summary of Sections 6/11/12 with test vectors
│   ├── TEST_PLAN.md           # Section 21 expanded
│   ├── OPERATIONS.md          # runbooks: login, channel setup, publish, serve
│   └── EXAMPLES/              # example config.toml for both apps
├── crates/
│   ├── mv-protocol/           # canonical JSON, schema versioning, manifest/catalog/bootstrap types + validation
│   ├── mv-crypto/             # record cipher, DEK wrap, HKDF wrappers, KATs
│   ├── mv-identity/          # publisher identity, signing, rotation, encrypted backup
│   ├── mv-telegram/          # MTProto login/session, channel ops, upload engine, download engine, governors, mock transport
│   ├── mv-nostr/              # NIP-01 events, BIP-340 keys/signatures, relay transport (mock + live ws), shard fabric (§8.7)
│   ├── mv-store/              # SQLite DDL, migrations, FTS5, repositories (both apps)
│   ├── mv-meta/               # filename/folder parsing, metadata model + provenance
│   ├── mv-engine/             # record/object mapping, range assembly, prefetch, caches, replica health
│   └── mv-http/               # media range server, Stremio add-on endpoints, local JSON API
├── apps/
│   ├── mediavault/            # binary crate: CLI + orchestration + optional local API daemon
│   └── streambridge/          # binary crate: daemon (serve/sync) + CLI
└── tests/
    ├── vectors/               # KAT fixtures (JSON)
    ├── e2e/                   # end-to-end tests over the mock transport
    └── integration/          # live-Telegram tests, feature-gated, never in default CI
```

Crate dependency direction (enforced, no cycles):

```text
mv-meta ──► mv-protocol ◄── mv-crypto
              ▲  ▲   ▲
   mv-identity  │   mv-store
              │  │   │
         mv-nostr mv-engine ──► mv-telegram
                             ▲
     apps/mediavault ────────┤
     apps/streambridge ─► mv-http ──► mv-engine
```

## 5.2 Dependency stack (required choices)

| Purpose | Crate | Notes |
|---|---|---|
| Async runtime | `tokio` (rt-multi-thread, macros, net, io-util, fs, sync, time, signal) | |
| MTProto client | `grammers-client`, `grammers-session`, `grammers-mtsender`, `grammers-tl-types`, `grammers-crypto` (currently 0.12.x line) | The only supported Telegram client. MUST use `SenderPool`/multi-connection support for parallel media transfers. Before starting, audit the pinned version's API against the real crate docs; record findings in IMPLEMENTATION_NOTES.md |
| HTTP server | `axum` | |
| HTTP client | `reqwest` (rustls) | optional AI enrichment, mv-http outbound helpers |
| Serialization | `serde`, `serde_json`, `toml` | canonical JSON per Section 6.6 |
| Database | `rusqlite` (bundled SQLite, `modern_sqlite`/FTS5 enabled) | |
| AEAD | `chacha20poly1305` | |
| Password KDF | `argon2` | identity backup, optional disk-cache key |
| Signatures | `ed25519-dalek` | identity/record signatures |
| Nostr signatures | `secp256k1` (features `rand`, `recovery`, `hashes`) — BIP-340 Schnorr | Nostr event signatures only (§8.7); never reused for media |
| Nostr transport | `tokio-tungstenite` + `futures-util` behind `live-nostr` | real relay WebSocket client; the mock relay needs neither |
| KDF | `hkdf`, `sha2` | |
| Cancellation | `tokio-util` (`CancellationToken` everywhere a request can be abandoned) | |
| Rate limiting | `governor` | flood-wait governors |
| CLI | `clap` (derive) | |
| Errors / logging | `thiserror`, `anyhow`, `tracing`, `tracing-subscriber` (env-filter) | |
| Utilities | `bytes`, `base64`, `hex`, `rand`/`rand_core`, `zeroize`, `lru`, `chrono`, `directories`, `tempfile`, `walkdir`, `futures`, `async-trait`, `uuid` | |
| Test | `tempfile`, `tokio-test`/`tokio` test macro, `proptest` or homegrown fuzz harness | |

Rules:
- Pin exact versions in `Cargo.lock`; use `[workspace.dependencies]` for shared versions.
- `[profile.release]`: `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `opt-level = 3`, `panic = "abort"`.
- No `unsafe` in new code except where a dependency forces it; document any exception.
- Zeroize all key material on drop (`Zeroizing`/`zeroize` derive on key structs).

## 5.3 Feature gates

- `--features live-telegram` — enables tests that hit real Telegram (off by default; never in the default `cargo test` path).
- `--features lan` — builds LAN exposure code paths for the media/API server (runtime still opt-in via config; the flag only controls whether LAN code compiles/tests).
- `--features live-nostr` — enables the real WebSocket relay client in `mv-nostr` (default builds compile the mock relay transport only; mirrors the `live-telegram` pattern of §9.7).

---

# 6. Cryptographic Specification (frozen byte-exact)

All multi-byte integers are **big-endian**. `‖` denotes byte concatenation. `SHA-256(x)` is the standard digest (32 bytes). `base64` is standard alphabet with padding; `hex` is lowercase.

## 6.1 Algorithms

| Purpose | Algorithm / crate |
|---|---|
| Record AEAD | XChaCha20-Poly1305 (`chacha20poly1305::XChaCha20Poly1305`), 24-byte nonce, 16-byte tag |
| Content hash | SHA-256 of the original plaintext file |
| Object hash | SHA-256 of the encrypted object bytes (computed at pack time) |
| Signatures | Ed25519 (`ed25519-dalek`) |
| KDF | HKDF-SHA256 |
| Password KDF | Argon2id (m = 64 MiB, t = 3, p = 1) for identity backup and passphrase-derived cache keys |
| Randomness | OS CSPRNG (`rand::rngs::OsRng` / `getrandom`) |

## 6.2 Keys and the key hierarchy

```text
Publisher Ed25519 signing key          (publisher identity; never leaves device except encrypted backup)
Catalog secret  S  (256-bit random)    (per publisher; generated at init)
  ├─ catalog_salt  (128-bit random)    (stored in bootstrap record, public)
  ├─ catalog_key = HKDF-SHA256(S, salt=catalog_salt, info="mv.catalog.v1",  L=32)   [encrypts metadata-channel documents]
  ├─ key_wrap_key = HKDF-SHA256(S, salt=catalog_salt, info="mv.keywrap.v1", L=32)   [wraps release DEKs]
  └─ DEK  K_r (256-bit random)         (per release)
        └─ record_key = HKDF-SHA256(K_r, salt=nonce_prefix, info="mv.record.v1", L=32)  [encrypts records of release r]
Local secrets
  ├─ Local cache key (random 256-bit, or Argon2id(passphrase)); encrypts the disk cache
  └─ Telegram session file + API credentials: OS-keychain if available, else owner-only file (0600)
```

Rules:
- A publisher signing key is NEVER used to derive any encryption key. Purposes never mix.
- The DEK exists in cleartext only in RAM (Zeroizing buffers) and inside the wrapped envelope.
- `catalog_secret` never appears in any Telegram document in plaintext. In **open mode** it travels inside the bootstrap record — acceptable because open mode means "any consumer may decrypt" (this is anti-storage-provider secrecy, not DRM; see Section 8.4). In **restricted mode** it is exchanged out of band and the bootstrap record omits it.
- Rotation: `catalog_secret` rotation is out of scope for v1 (blocker if attempted); Ed25519 key rotation IS in scope (Section 7.3).

## 6.3 Record format (frozen)

For a release with:
- `release_id`: 12 random bytes (displayed as 24 hex chars prefixed `rl_`)
- `record_size`: plaintext record size in bytes (1, 2 or 4 MiB), constant within a release
- `record_count = ceil(original_size / record_size)`, 0-based indices `0 .. record_count-1`
- `nonce_prefix`: 16 random bytes generated once per release
- record `i` plaintext `P_i` (length `len(P_i) ≤ record_size`; the LAST record may be shorter; all others are exactly `record_size`)

Then:

```text
record_key = HKDF-SHA256(ikm = DEK, salt = nonce_prefix, info = "mv.record.v1", L = 32)

nonce_i    = nonce_prefix ‖ u64_be(i)                    // exactly 24 bytes

aad_i      = b"MVREC1" ‖ release_id[0..12] ‖ u64_be(i) ‖ u32_be(len(P_i))

record_i   = XChaCha20Poly1305_SEAL(key = record_key, nonce = nonce_i,
                                   aad = aad_i, plaintext = P_i)
            // output: ciphertext_i ‖ tag_i  (tag is the trailing 16 bytes)
```

**Wire format of a record: `ciphertext ‖ tag` only — no header.** A record's index, plaintext length, and location are known exclusively from the signed manifest (Section 11). Records are never interpreted outside a manifest context. Record wire size is `record_size + 16` except the last record (`len(P_last) + 16`).

Invariants (all MUST be tested):
- Records are independently decryptable: decrypting record `i` never touches records `< i`.
- AAD binds: release identity, record index, plaintext length. A record re-encrypted under a different release id, index, or claimed length fails authentication.
- `record_index` never wraps (u64); nonce reuse under one DEK is impossible (unique `i` per release and per prefix).
- Decryption MUST authenticate BEFORE any plaintext byte is exposed or buffered for the HTTP response.

## 6.4 DEK envelope (frozen)

```text
wrap_nonce = 24 random bytes
wrapped_dek = XChaCha20Poly1305_SEAL(key = key_wrap_key, nonce = wrap_nonce,
                                     aad = b"MVKEY1" ‖ release_id[0..12],
                                     plaintext = DEK)          // ciphertext ‖ tag
```

The manifest stores `{ "wrap_nonce": base64, "wrapped_dek": base64 }`. StreamBridge unwraps once per playback session and caches the DEK in a Zeroizing in-memory session cache keyed by release id (TTL = session lifetime). Time-to-unlock after manifest availability target: **< 1 ms** (one AEAD open).

## 6.5 HKDF invocations (summary table, frozen)

| Output | ikm | salt | info | Len |
|---|---|---|---|---|
| `catalog_key` | catalog secret | `catalog_salt` | `mv.catalog.v1` | 32 |
| `key_wrap_key` | catalog secret | `catalog_salt` | `mv.keywrap.v1` | 32 |
| `record_key` | release DEK | `nonce_prefix` | `mv.record.v1` | 32 |

## 6.6 Canonical serialization (frozen)

Canonical JSON is **`serde_json::to_vec` of the declared Rust struct** (compact, no whitespace, field order fixed by struct definition, `serde` attributes used for all renames, `Option::None` serialized per explicit `skip_serializing_if` attributes as declared in the struct definitions in this document). Two rules make this deterministic and testable:

1. Structs used in signed/verified documents MUST be declared with explicit `#[serde(deny_unknown_fields)]` where this document says a schema is closed, and MUST NOT contain floating-point fields, maps with unbounded keys, or `serde_json::Value`.
2. `sha256_canonical(x) = SHA-256(canonical_json_bytes(x))`.

**Signature envelope (all signed documents):** the document is serialized WITHOUT its `signature` field into canonical bytes; the signature is `Ed25519.Sign(privkey, canonical_bytes)`; the envelope adds `"signature": base64(sig)`. Verification recomputes canonical bytes from the parsed fields (byte-exact re-serialization is a tested property).

**Encrypted document envelope (metadata-channel documents):**

```text
envelope_bytes = doc_type(u8) ‖ schema_version(u16) ‖ payload_nonce(24 bytes)
              ‖ XChaCha20Poly1305_SEAL(key = catalog_key, nonce = payload_nonce,
                                        aad = b"MVCAT1" ‖ doc_type ‖ u16_be(schema_version) ‖ u64_be(seq),
                                        plaintext = canonical_json_bytes(inner_doc))
```

`doc_type` values: 1 REGISTRY, 2 SNAPSHOT, 3 EVENT, 4 MANIFEST, 5 KEYROTATE (Section 12.2). `seq` is the publisher's monotonically increasing metadata-channel sequence number (0 for REGISTRY which is not sequenced; REGISTRY uses its own `registry_revision` counter in the AAD's `seq` field).

## 6.7 Test vectors (mandatory deliverable)

`crates/mv-crypto` MUST embed known-answer tests (KATs) generated from this exact specification, published as JSON fixtures in `tests/vectors/crypto.json`:

- For a fixed DEK, nonce_prefix, release_id, record_size and two records (full 1 MiB patterned plaintext + one 3-byte short plaintext): record wire bytes hex, per-record SHA-256.
- DEK wrap: fixed catalog_secret-derived `key_wrap_key` (via the frozen HKDF), fixed wrap_nonce ⇒ `wrapped_dek` hex.
- HKDF table: the three derivations for fixed inputs.
- Cross-check vectors: `openssl` / Python `cryptography` commands to independently reproduce each vector are included as comments in the fixture file.

Any change to any constant in Section 6 invalidates the vectors; the vectors ARE the format.

---

# 7. Publisher Identity and Trust

## 7.1 Identity creation and ID derivation (frozen)

- Generate Ed25519 keypair at `mediavault init`.
- `fingerprint = SHA-256(ed25519_public_key_bytes)[0..16]` (32 hex chars)
- `publisher_id = "pub_" ‖ hex(fingerprint)`
- The publisher ID MUST NOT depend on Telegram usernames, phone numbers, channel IDs, or relay URLs, so identity survives any infrastructure change.
- v3.4: the identity ALSO deterministically owns a **Nostr signing key** for the discovery fabric: `nostr_secret = SHA-256("mv.nostr.v1" ‖ ed25519_seed_bytes)`; the secret key is that 32-byte scalar on secp256k1 and the public key is its 32-byte x-only BIP-340 form (`nostr_pubkey`, 64 lowercase hex). The same seed always reproduces the same Nostr key on every device after backup/restore; the Nostr secret is treated as key material (zeroized, never logged, never in URLs).

## 7.2 Key protection (desktop binaries)

- Store the signing key seed in the app data dir, encrypted with a key from (in order of preference): OS keychain/secret service (via a thin crate like `keyring`, optional), else a locally generated random key file (`identity.key`, 0600), else — only if the user opts in — a passphrase with Argon2id → KEK wrap. Document the chosen default in `IMPLEMENTATION_NOTES.md`.
- Telegram session files and `api_id`/`api_hash` config: owner-only files (0600), never in logs, redacted from any settings API output.

## 7.3 Key rotation (signed continuity)

- A rotation statement `{ "schema": "mv.keyrotate", "from": old_pub_id, "to": new_pub_id, "new_key": base64, "issued_at": ... }` is signed by the OLD key and published to the metadata channel (doc type 5) and mirrored in the next bootstrap record.
- StreamBridge keeps `publisher_key_history` and accepts the new key only with a valid chain from the previously trusted key.
- If the signing key is lost without a pre-issued recovery rotation, the publisher identity is dead; the app MUST say so plainly and MUST NOT silently mint a new identity for the same publisher id.

## 7.4 Encrypted identity backup

`mediavault identity backup --passphrase` → Argon2id(passphrase) → KEK → XChaCha20-Poly1305 wrap of {signing seed, catalog_secret, catalog_salt, key history}. Restorable on any machine. Format `{ "schema": "mv.identitybackup", "version": 1, "kdf": {...params}, "nonce": ..., "ciphertext": ... }`.

---

# 8. Discovery: Bootstrap Records, Directory Channel, and the Nostr Discovery Fabric

## 8.1 Purpose and trust position

Discovery sources (directory channel, Nostr relays) host only small signed bootstrap records. They are untrusted for availability and integrity; every record is verified by signature before use, and continuity is checked with sequence numbers. A source failing, being wiped, or lying cannot corrupt a consumer.

## 8.2 Bootstrap record schema (frozen; signed with Ed25519 per Section 6.6)

```jsonc
{
  "schema": "mv.bootstrap",
  "major": 1,
  "minor": 2,                            // v3.2: minor 1 adds additive "directory_channel" (§8.6)
                                       // v3.4: minor 2 adds additive "nostr_pubkey" (§8.7.3)
  "publisher_id": "pub_…",
  "identity": { "signing_algorithm": "Ed25519", "signing_public_key": "base64(32)" },
  "catalog": {
    "mode": "open",                      // "open" | "restricted"
    "catalog_secret": "base64(32)",      // present iff mode == "open"; ABSENT otherwise
    "catalog_salt": "base64(16)"
  },
  "metadata_channels": [
    { "provider": "telegram", "invite_hash": "t.me/+AbCdEf…", "channel_id_hint": -1001234567890 }
  ],
  "directory_channel": { "provider": "telegram", "invite_hash": "t.me/+XyZ…", "channel_id_hint": -1009876543210 } | null,
                                       // v3.2 additive (minor ≥ 1): where UPDATED bootstrap records are published
                                       // (§8.6). null for v3.0-era records; consumers MUST tolerate null.
  "nostr_pubkey": "64 lowercase hex (x-only secp256k1)" | null,
                                       // v3.4 additive (minor ≥ 2): the publisher's BIP-340 Nostr public key,
                                       // derived from the identity seed (§7.1/§8.7.3). null for pre-v3.4 records;
                                       // consumers MUST tolerate null. REQUIRED for kind-30078 records (§8.7.3).
  "display_name": "My Movie Shelf",
  "registry_sequence": 7,                // increments on every content change
  "issued_at": "2026-12-25T00:00:00Z",
  "previous_record_hash": "hex sha256 of previous bootstrap's full envelope bytes, or null",
  "signature": "base64(Ed25519 over canonical bytes excluding signature)"
}
```

Rules:
- `invite_hash` is a private-channel invite URL/fragment (`t.me/+…` or the `+hash` part). It is the ONLY credential a consumer needs to join the metadata channel.
- In restricted mode the catalog secret travels out of band (the consumer pastes it once: `streambridge publisher import --secret …`).
- A new bootstrap supersedes an older one iff `registry_sequence` is higher (or equal-hash duplicate). Sequence regressions are ignored and logged.
- v3.2 minor-version compat: within `major = 1`, a HIGHER minor is additive only; consumers MUST accept it and ignore unknown fields. Producers MUST NOT remove or re-mean fields inside major 1.
- v3.4: `nostr_pubkey` present in every NEWLY produced bootstrap (build_bootstrap always sets it). Producers MUST NOT publish a v3.4 bootstrap record to the Nostr fabric without it (the fabric's binding check §8.7.3 requires it).
- v3.2: `registry_sequence` also bumps on every release-affecting change (§12.6) so the directory record doubles as a "there is something new" heartbeat.

## 8.3 NostrTransport abstraction (v3.4; frozen trait shape)

```rust
#[async_trait::async_trait]
pub trait NostrTransport: Send + Sync {
    /// Send one NIP-01 EVENT to one relay; Ok(ack) = the relay answered
    /// ["OK", id, true, msg]. Err = connect/timeout/["OK",…,false,…]/protocol fault.
    async fn publish(&self, relay_url: &str, event: &NostrEvent, cancel: CancellationToken)
        -> Result<RelayAck, NostrError>;
    /// Open a subscription (REQ) on one relay, collect EVENT frames until EOSE
    /// or the read timeout, then CLOSE. Returns only id+sig-valid events is NOT
    /// this method's job — it returns RAW events; verification happens in
    /// verify.rs so tests can inject malformed ones.
    async fn query(&self, relay_url: &str, filter: &NostrFilter, read_timeout: std::time::Duration,
                   cancel: CancellationToken) -> Result<Vec<NostrEvent>, NostrError>;
}
```

Concrete implementations:

1. **Mock relay** (default build, feature-free — the §9.7 pattern): an in-process relay with true NIP-01 semantics — id/Schnorr verification on receipt, `["OK", id, ok, msg]` answers with the standard rejection prefixes (`invalid`, `duplicate`, `error`), parameterized-replaceable replacement by `(kind, pubkey, d)`, `#t`/`authors`/`kinds`/`since`/`limit` filter evaluation, EOSE termination, injected faults (relay down, slow relay, malformed-event injection for negative tests). Relays are addressed by name (`mock://<name>`) so publisher and consumer in one test share the same store.
2. **Live relay client** (`--features live-nostr`): `tokio-tungstenite` WebSocket, JSON frames per NIP-01, per-relay connect+write timeouts, one pooled connection per relay per operation cycle, TLS via rustls.

Rules:
- Per-relay timeouts: connect 5 s, publish 5 s, query read window `nostr.read_timeout_secs` (default 5 s). Bounded retries (default 1 retry on transient network error) with backoff+jitter.
- Event size bound: reject any event whose serialized form exceeds 128 KiB (bootstrap envelopes are ≤ 16 MiB per §19 item 6, but discovery records are far smaller; 128 KiB is the fabric bound — `bootstrap_invalid` on overflow).
- Nostr events are PUBLIC. The bootstrap record itself is public already in open mode (§8.4); restricted-mode publishers MAY disable fabric publishing entirely (`nostr.enabled = false`) so their catalog secret never touches a shared relay.

## 8.3.1 Nostr key handling (v3.4)

- The Nostr secret key is DERIVED, never generated separately: §7.1 derivation from the identity seed. Backup/restore (§7.4) therefore carries it implicitly; `mediavault identity show` prints the derived `nostr_pubkey` alongside the Ed25519 fingerprint.
- Nostr key material is used ONLY for discovery events — never for media keys, record encryption, or catalog signatures (purpose separation, §6.2).

## 8.4 Open vs restricted catalog modes

- **open** (default): catalog secret is inside the bootstrap record ⇒ any consumer discovering the publisher can decrypt the catalog and media. Confidentiality holds against Telegram and Nostr relays, not against the public. This matches "not DRM".
- **restricted**: catalog secret is out of band. Bootstrap omits it. Everything else works identically. Consumers without the secret see the publisher but cannot decrypt/sync (clear error state, not a crash).

## 8.5 Consumer-side discovery rules

v3.4 ordering: the **directory channel is the primary source** (§8.6) and the **Nostr discovery fabric (§8.7) runs alongside it as the cryptographically self-authenticating mirror** — it is consulted on EVERY discovery cycle (not only on failure) and becomes the sole bootstrap source when no directory channel is configured:

Every candidate record — from the directory channel, from a relay, or from manual import — goes through the SAME pipeline: parse envelope → check `schema` and `major == 1` → derive publisher id from the embedded public key and compare with `publisher_id` (mismatch = reject + diagnostic) → verify Ed25519 signature → check `registry_sequence`/`previous_record_hash` continuity against last-known-good → upsert. Deduplicate by publisher id across sources; highest `registry_sequence` wins. Failures are isolated per source (§18.2). `publisher import` (manual) feeds the same pipeline without any network source.

## 8.6 Directory channel — Telegram-native publisher registry (v3.2)

### 8.6.1 Purpose and trust position

A **directory channel** is one configurable Telegram channel that acts as the registry/directory service where publishers publish their identity (bootstrap record). After MediaVault uploads a release, publishes its manifest and updates the catalog, the publisher's signed bootstrap record (publisher id, signing key, metadata-channel pointer, bumped `registry_sequence`) is published to the directory channel. StreamBridge discovery starts there.

Trust position is UNCHANGED from §8.1: the directory channel is **untrusted** for integrity and availability. Every record is signature-verified before use; per-publisher `registry_sequence` monotonicity and the `previous_record_hash` chain defend against forgery, rollback and replay. A hostile directory post is rejected exactly like a hostile fabric event (§8.7.3).

⚠ Confidentiality: in **open** mode the bootstrap carries the catalog secret, so anyone who can READ the directory channel can sync that publisher's catalog — the same exposure a public relay copy has (§8.7.1). Keep the directory channel private/invite-only, or use restricted mode when its readership must be smaller than the catalog audience.

### 8.6.2 Channel kind and configuration

- MediaVault: `mediavault channel add --invite URL --kind directory` (or `--id N --label L --kind directory`). Exactly ONE directory channel per publisher instance.
- StreamBridge: `[directory] enabled/channel` (Appendix A.2). The consumer joins lazily (resolve-then-join, §9.2).
- The directory channel MAY be shared by MANY publishers (one shared index). Consumers accept only records whose signature verifies.
- The directory channel is NEVER listed in `metadata_channels`; the bootstrap gains the additive `directory_channel` pointer (§8.2, minor ≥ 1) so a consumer that discovered the publisher via the fabric can migrate to directory-first sync.
- Same channel-separation rule as the original design: storage, metadata and directory remain SEPARATE channels with separate roles.

### 8.6.3 Directory record format

The record is the EXACT signed bootstrap record of §8.2 (schema `mv.bootstrap`, minor ≥ 1), posted as a **plaintext signed JSON document** — NOT a §6.6 encrypted envelope, because a consumer must be able to read it before it holds any key:

- Telegram document filename: `mvd-<publisher_id>-<registry_sequence>.json`
- Content: the bootstrap envelope bytes (byte-identical to what the Nostr fabric events carry, §8.7.2)
- No caption, no text messages; documents only; one record per message

### 8.6.4 Publisher flow

After the §12.6 ordering completes (objects → replicas verified → manifest → catalog event):

1. Bump `registry_sequence` (every release-affecting change bumps it — the directory record doubles as a "new content" heartbeat).
2. Re-sign the bootstrap with `previous_record_hash` = sha256 of the previous directory record's envelope bytes.
3. Publish to the directory channel (`directory.publish_on_release = true`, default) and on demand (`mediavault directory publish`), plus after every bootstrap-affecting change (channel set, mode, key rotation — already required by §12.6).
4. The Nostr fabric is the BACKUP copy (v3.4): when `[nostr] enabled = true` (default) the SAME signed bootstrap bytes are published as a kind-30078 event to the publisher's shard relays + the root relays with redundancy and failover (§8.7.5). `mediavault nostr publish` re-publishes on demand. Fabric writes are eventually-consistent backups, never the primary path — and with no directory channel configured they become the ONLY automatic registry (§8.7.6).
5. A failed directory publish is a RETRIABLE state (§18.2): logged, surfaced by `mediavault directory status`, NEVER fatal to the release itself.

### 8.6.5 Consumer discovery order

```
1. DIRECTORY CHANNEL (primary, when configured): join lazily → scan history
   from the stored cursor (batch 100) → for each mvd-*.json: parse →
   schema/major check → publisher-id-from-key check → verify signature →
   per-publisher sequence continuity (§8.5) → upsert → schedule metadata sync
   for new/updated publishers (§12.7).
2. NOSTR DISCOVERY FABRIC (v3.4, ALWAYS consulted — mirror + backup, and the
   ONLY automatic source when no directory channel is configured):
   a. fetch + verify the shard index from the root relays (§8.7.4);
   b. scan ALL shard relay sets IN PARALLEL (bounded, default 8 relays
      concurrently) collecting kind-30078 publisher records;
   c. on shard-fabric outage: fail over to the root-relay failover copies
      (tag t = mv-root);
   d. verify each record through the §8.7.3 chain → §8.5 pipeline → upsert →
      schedule metadata sync. Malformed events are rejected + counted.
3. MANUAL IMPORT: always available, unchanged.
```

Rules:
- Dedupe by `(publisher_id, registry_sequence)`; highest sequence wins; regressions ignored and logged.
- Updates, publisher updates and key changes flow ONLY through Telegram channels (catalog via the metadata channel, identity/pointer via the directory channel + the Nostr fabric copies). Nostr relays are never required for ongoing sync — a consumer that joined once builds its own catalog locally (§12.7) and only needs discovery to LEARN ABOUT changes.
- v3.4: a deployment with NO directory channel configured is fully supported — the Nostr fabric alone discovers publishers ("bootstrap from nothing"). `nostr.enabled = false` requires either a directory channel or manual import.
- `discovery.accept_publishers = "any" | "allowlist"` gates which directory records become visible publishers (default any; allowlist for curated deployments).
- Losing/deleting the directory channel never deletes local catalog state (§12.7 rule 6); the consumer keeps discovering through the Nostr fabric and keeps serving the last-good catalog.
- Membership budget (§9.2): the directory channel costs ONE join regardless of publisher count — the primary scaling win over per-publisher fetching.

### 8.6.6 Diagnostics

`mediavault directory status` → configured channel, last published record hash + sequence, publish failures. `streambridge directory status` → join state, cursor, records seen, per-publisher last-good sequence, fallback triggers fired. All failures typed per §18.1.

## 8.7 The Nostr discovery fabric (v3.4, M11)

### 8.7.1 Purpose, properties, trust position

The fabric replaces the removed paste-mirror subsystem (§8.8) as the always-on mirror/backup of the directory channel — and as the ONLY automatic discovery source when no directory channel is configured. It is built from public Nostr relays (NIP-01), which give properties paste services never had:

- **Cryptographic self-authentication**: every event carries its sha-256 id and a BIP-340 Schnorr signature; a relay cannot forge, undetectably alter, or selectively re-order the publisher record chain — a tampered event fails verification with certainty, not heuristics.
- **Append-only + parameterized-replaceable semantics**: kind 30078 events are keyed by `(kind, pubkey, d tag)`; relays keep the LATEST per key, so a publisher's record converges to the newest state everywhere without delete coordination.
- **No accounts, no keys for reading**: consumers subscribe with plain WebSocket REQ filters; no registration, no Telegram login, no invite hash is needed for discovery.
- **Free redundancy**: the same event is written to N independent relays; any subset being down is invisible to a consumer that can reach one relay per needed tier.
- **Independence from Telegram**: discovery survives Telegram outages, account limits, and channel deletion.

Trust position is UNCHANGED from §8.1: relay operators are untrusted for integrity AND availability. The §8.7.3 chain makes forgery impossible; redundancy + failover make unavailability tolerable. A relay CAN censor (drop events) or serve stale copies — the consumer detects staleness via `registry_sequence` continuity (§8.5) and mitigates censorship by querying redundant relays across tiers.

### 8.7.2 Event format (frozen)

Discovery records are NIP-01 **parameterized replaceable events, kind 30078** (NIP-78 app-data range):

```jsonc
{
  "id": "<64 lowercase hex>",          // sha256 of [0, pubkey, created_at, kind, tags, content]
  "pubkey": "<64 lowercase hex>",      // publisher's BIP-340 x-only public key (§7.1)
  "created_at": 1795660800,            // unix seconds (RFC3339 → unix via chrono)
  "kind": 30078,
  "tags": [
    ["d", "mv-dir/pub_abcd1234…@mv-shard-7"],
                                       // parameterized-replaceable key: mv-dir/<publisher_id>@<tier>.
                                       // TIER-SCOPED on purpose: with a bare mv-dir/<pid> key the root copy
                                       // would REPLACE the shard copy on any relay shared by both tiers
                                       // (relays keep only the latest event per (kind, pubkey, d)).
    ["t", "mv-shard-7"],               // routing tier: mv-shard-<n> on shard relays, mv-root on root relays
    ["p", "<nostr_pubkey = event pubkey>"],  // indexed by relays; mirrors the publisher
    ["mv", "1"]                        // fabric schema marker (major 1)
  ],
  "content": "{ …the COMPLETE signed bootstrap envelope bytes as a UTF-8 string… }",
  "sig": "<128 lowercase hex>"         // BIP-340 Schnorr over the id (§8.7.3)
}
```

Frozen rules:
- The `d` key is `mv-dir/<publisher_id>@<tier>` — tier-scoped so the two tier copies never replace each other (verified by the §21.10 suite; the bare-key variant silently ate shard copies on shared relays).
- `content` is the byte-identical signed bootstrap envelope (the same bytes the directory channel receives as `mvd-*.json`) — plaintext-signed JSON, NOT a §6.6 encrypted envelope.
- The event id is computed EXACTLY per NIP-01: sha256 over the UTF-8 JSON array `[0, <pubkey>, <created_at>, <kind>, <tags>, <content>]` — compact separators, no whitespace, only the NIP-01-allowed string escapes. The implementation MUST be covered by a cross-implementation test vector (§21.10) generated against a reference Nostr library.
- Two events with equal `(kind, pubkey, d)` but different content are resolved by relays' replacement rules; consumers additionally resolve by `registry_sequence` (§8.5) so a hostile or stale relay copy can never win over a fresher signed record.
- The **shard index** uses the same kind with `d = "mv-shard-index"` (§8.7.4) and `["t", "mv-root"]`.

### 8.7.3 Verification chain (frozen; every record, every source)

A kind-30078 record is accepted into the §8.5 pipeline ONLY when ALL FIVE checks pass, in order, each with its typed rejection:

1. **Syntax**: valid event JSON, `kind == 30078`, `d` tag matches `mv-dir/pub_…`, serialized size ≤ 128 KiB → else `bootstrap_invalid`.
2. **Event id**: recomputed sha256 equals the `id` field → else `bootstrap_invalid` (relay or client corruption).
3. **Event signature**: `secp256k1::schnorr` verify of `sig` over `id` with the x-only `pubkey` → else `crypto_auth` (never retried).
4. **Content signature**: parse `content` as a bootstrap envelope and run the §8.5 Ed25519 checks (schema/major, publisher-id-from-key, signature) → else `crypto_auth` / `bootstrap_invalid`.
5. **Key binding**: the parsed bootstrap's `nostr_pubkey` field equals the event `pubkey` → else `crypto_auth` ("key-binding mismatch" — an attacker re-publishing a stolen content string under their own Nostr key is rejected here).

Pre-v3.4 records (`nostr_pubkey` absent) are accepted from Telegram sources unchanged; on the FABRIC they are rejected at check 5 with the diagnostic `unbound fabric record (pre-v3.4 bootstrap)` — v3.4 publishers always bind.

### 8.7.4 Root relays, shards, and the shard index (frozen)

Two tiers, both config-driven with code defaults:

- **Root relays** (`nostr.root_relays`, defaults: `wss://relay.damus.io`, `wss://nos.lol`, `wss://nostr.wine`, `wss://relay.primal.net`): carry (a) the **shard index** and (b) failover copies of every publisher record (tag `t = mv-root`).
- **Shards**: the publisher-id space is sliced into `nostr.shard_count` (default 16, clamp 1–256) shards; publisher P owns shard `shard(P) = int_be(sha256("mv.shard‖" + P)[0..4]) mod shard_count`. Shard `n`'s relay set is drawn deterministically from the operator pool (§8.7.5/A.1 `nostr.relay_pool`): `relays_per_shard` (default 2) relays, `pool[(n + k·shard_count) mod |pool|]` for k = 0..R-1 — stable, collision-spread, and independent per publisher so parallel shard reads never funnel into one relay.

**Shard index event** (kind 30078, `d = "mv-shard-index"`, tag `t = mv-root`, published by the fabric OPERATOR's Nostr key on every root relay):

```jsonc
{ "schema": "mv.shardindex", "major": 1, "minor": 0,
  "shard_count": 16,
  "shards": [ { "shard": 0, "relays": ["wss://…", "wss://…"] }, … ],
  "issued_at": "RFC3339" }
```

The consumer:
1. REQ on the root relays (≤ 3 in parallel, first valid wins): `{"kinds":[30078], "#d":["mv-shard-index"], "limit":1}`.
2. Verifies the event (chain §8.7.3 steps 1–3 against the OPERATOR key). If `nostr.trusted_operator` is set (64-hex x-only), a shard index signed by any other key is REJECTED (`bootstrap_invalid`); if unset, any well-formed signed shard index is accepted with a `no-shard-index-trust-anchor` warning logged once per cycle.
3. A missing/unreachable/stale shard index (older than `nostr.max_shard_index_age_secs`, default 30 days) is NOT fatal: the consumer falls back to scanning `t = mv-root` failover copies (§8.7.6 step c).
4. Shard relays from a LOCAL config block (`nostr.shard_relays_override`) always win over the fetched index — private/fixed deployments stay fully offline-configurable.

### 8.7.5 Publisher flow (MediaVault)

On every bootstrap-affecting publish (§8.6.4 steps 1–4) and on `mediavault nostr publish`:

1. Build the signed bootstrap envelope (with `nostr_pubkey`, §8.2).
2. Compute `shard(P)`; build ONE event (§8.7.2) signed with the derived Nostr key; the SAME event bytes go to both tiers (only the `t` tag differs → two event instances, each self-consistent).
3. **Redundant write, per tier**: publish to EVERY relay in the shard set (tag `mv-shard-<n>`) and to EVERY root relay (tag `mv-root`), bounded concurrency 4, per-relay publish timeout. A tier write SUCCEEDS at `write_quorum_shard` / `write_quorum_root` relay `OK` acks (defaults 1). Relays answering `OK false` (`duplicate:` is SUCCESS — the relay already holds the event) or timing out are logged to `nostr_relay_state` and skipped.
4. **Failover guarantee**: with defaults, the record is durably on ≥ 1 shard relay AND ≥ 1 root relay. Consumers can therefore discover via EITHER tier — a whole shard set down degrades discovery to the root scan, never to zero.
5. Fabric publish failure is a RETRIABLE §18.2 state: logged, visible in `mediavault nostr status`, NEVER fatal to the release publish (the directory channel + local catalog already carry the state). No journal is kept for events (they are small, idempotent — re-publishing the same event yields `duplicate:` OK).
6. The relay pool is config (`nostr.relay_pool`, defaults = the root defaults + common public relays `wss://relay.nostr.band`, `wss://offchain.pub`); operators SHOULD run/append their own relays for censorship resistance — public relays are a convenience default, not a trust assumption.

### 8.7.6 Consumer flow (StreamBridge)

Runs on every discovery cycle (§8.6.5) alongside the directory scan:

1. **Resolve the fabric topology**: shard index from root relays (§8.7.4), else root-only mode.
2. **Parallel shard scan**: for every shard 0..shard_count, open the shard's relay set concurrently (bounded by `nostr.max_parallel_relays`, default 8; a shard tries its relays in order until one answers or the shard is marked failed) and REQ `{"kinds":[30078], "#t":["mv-shard-<n>"], "limit":500}` until EOSE or the read timeout. This is what makes "quick learning of ALL publisher ids" real: shards are scanned simultaneously, and each relay returns only its slice of the id space.
3. **Failover scan**: if the shard index was unusable OR ≥ half the shards failed, ALSO REQ the root relays with `#t = ["mv-root"]` and merge (dedupe by event id; verified records only).
4. **Verify + apply**: every candidate event goes through §8.7.3 then §8.5, then `accept_bootstrap` (sequence rules — regressions ignored) and schedules metadata sync (§12.7). Malformed events are counted per rejection type in diagnostics.
5. **Merge with the directory scan** (if configured): one dedupe pass by publisher id, highest `registry_sequence` wins — the fabric can NEVER regress a fresher directory-learned publisher.
6. Failure isolation per relay and per shard (§18.2): unreachable relays are recorded in `nostr_relay_state` with a backoff; an all-relays-down cycle is a clean "discovery unavailable" state — the last-good catalog keeps serving (§12.7 rule 6), and `streambridge nostr status` reports it.

### 8.7.7 Observability

`mediavault nostr status` → enabled, derived nostr_pubkey, shard, per-tier last publish result (relay → ack/latency). `streambridge nostr status` → topology (shard index age + operator), per-relay state table, records seen/verified/rejected (per type), publishers learned per source (directory/nostr/import). All states typed per §18.1; every relay URL is logged verbatim (URLs carry no secrets — D21).

### 8.7.8 Removal of the paste-mirror subsystem (v3.4, normative deletions)

- The `mv-mirrors` crate is DELETED from the workspace; the `PasteProvider` trait and its `static-url` / `http-template` / `file` adapters no longer exist.
- MediaVault: `mediavault mirrors …` CLI, `[mirrors]` config section, `directory.publish_mirrors`, the `mirror` table and `providers_from` are REMOVED. Config files containing `[mirrors]` FAIL validation with an explicit `unknown key mirrors` error (deny_unknown_fields) — intentional, operators migrate to `[nostr]`.
- StreamBridge: `streambridge mirrors …` CLI, `[mirrors]` config, `discovery.mirrors_fallback`, the `mirror` table and the mirror fallback branch of the discovery cycle are REMOVED; `discovery.order` accepts `directory-first | nostr-first | nostr-only` (default `directory-first`; `nostr-only` skips the directory channel entirely).
- Docs and examples that referenced paste mirrors refer to the fabric instead; `publisher import` (manual, file/URL/text) is the only non-network bootstrap path and is unchanged.

---

# 9. Telegram Integration (the transport and storage layer)

## 9.1 Account and session model

- User account via MTProto (`grammers`), credentials `api_id`/`api_hash` obtained by the user from my.telegram.org (never bundled; never a shared project account).
- Login flow: phone → code → optional 2FA password; session persisted in an owner-only session file. `mediavault telegram login` / `streambridge telegram login`.
- Each app keeps its OWN session (do not share a session file between the binaries).
- The Bot API is forbidden (D4).

## 9.2 Channel model — private only

- **Metadata channel**: one private channel per publisher (more MAY be configured later). Identified in the bootstrap record by invite hash.
- **Directory channel** (v3.2, §8.6): one configurable channel acting as the shared publisher registry. MediaVault needs POST rights; StreamBridge needs only READ rights (it still joins to read history). MAY be shared by multiple publishers. Same resolve-then-join rule and membership budget; the bootstrap's `directory_channel` field points at it.
- **Storage channels**: N private channels (N ≥ 1) configured in MediaVault. Every storage channel must be registered in the metadata channel's REGISTRY document (Section 12.3) with its invite hash so consumers can join on demand.
- MediaVault MUST reject: public channels (any channel resolvable by @username), chats that are not channels/supergroups, and channels where the logged-in account lacks post rights for storage channels (read rights are sufficient for StreamBridge).
- StreamBridge MUST join a channel only through its invite hash (`channels.joinChannel`), lazily: the metadata channel at first sync; a storage channel at first access of a release living there. Resolve-then-join: if already a member, joining fails — resolve the peer first and skip the join.
- Membership budget: a Telegram account can join ~500 channels+supergroups (1,000 with Premium). StreamBridge MUST: (a) never join storage channels speculatively, (b) provide `streambridge channel leave <publisher> <channel>` housekeeping, (c) surface a clear diagnostic when the join limit is hit.
- Channel access failures are RETRIABLE states, never interpreted as content withdrawal (Section 18.3).

## 9.3 Live limits — read, never hardcode

At startup and on `doctor`, fetch `help.getConfig` + `help.getAppConfig` (grammers exposes these) and extract:

- `upload_max_fileparts_default` / `upload_max_fileparts_premium` → max object size = `max_fileparts × 524288` bytes for this account. With defaults (4000 parts) that is 2,097,152,000 bytes (2000 MiB). Premium (8000) doubles it. NEVER assume premium.
- `small_queue_max_active_operations_count` / `large_queue_max_active_operations_count` → per-DC parallel download operation caps (large applies to our ≥ 20 MB objects).
- Any other relevant live fields encountered (record them in IMPLEMENTATION_NOTES.md).

Effective object size = `min(live_max, publisher_config.object_target)`, default `object_target = 1_800_000_000`.

## 9.4 Upload engine (MediaVault → storage channels)

MUST follow the official file-upload rules (core.telegram.org/api/files):

- `part_size` = config `upload_part_bytes` (default 524288 = 512 KiB, the maximum Telegram allows; validated to be a multiple of 1024 that divides 512 KiB; constant within a file; last part may be smaller).
- Use `upload.saveBigFilePart` (all our objects exceed 10 MB), `file_id` = random i64, `file_total_parts = ceil(object_size / part_size)`.
- In-flight parts: bounded pipeline, default 3 (config `upload_inflight_parts`, 1..=8). Completion of one part enqueues the next. Do NOT use `invokeAfterMsgs`.
- Handle exactly: `FILE_PART_INVALID`, `FILE_PARTS_INVALID`, `FILE_PART_SIZE_CHANGED` (bug — abort), `FILE_PART_TOO_BIG`, `FILE_PART_X_MISSING` (re-invoke that part), `FLOOD_WAIT_X` (governor, Section 9.6), `FILE_MIGRATE_X` (move file upload to DC X).
- **Journal (durable, SQLite)**: per object: `file_id`, `next_unconfirmed_part`, per-part ack bitmap, target channel(s), message ids. On restart: resume with the persisted `file_id` from `next_unconfirmed_part`; if any call then fails with `FILE_PARTS_INVALID`/`FILE_ID_INVALID` (temporary server-side upload state has a lifetime of minutes-to-hours), restart the object upload with a fresh `file_id` from part 0 (parts are cheap to re-send; correctness first).
- After all parts: post the document message to the channel via `messages.sendMedia`/`inputMediaUploadedDocument` with an **opaque filename** `mv-<object_id>.mvo`, no caption. Record `channel_id`, `message_id`, `document_id`, `access_hash`, `file_reference` (base64) in the journal and manifest.
- **Verification before publish**: after upload, for each replica location: fetch the message, assert document `size == object_size` and the name matches; download and hash-compare the FIRST and LAST part (cheap end-to-end proof); if `verify_full_hash = true` (off by default), download the whole object once and compare SHA-256. A replica that fails verification is marked failed and retried; the manifest is not published until all required replicas pass.

## 9.5 Download engine (StreamBridge ← storage channels)

MUST follow the official `upload.getFile` rules (core.telegram.org/method/upload.getFile):

- Non-precise mode: `offset % 4096 == 0`, `limit % 4096 == 0`, `1048576 % limit == 0` ⇒ theoretical limits {262144, 524288, 1048576}. **v3.1 live-verified correction: 1048576 is FORBIDDEN** — a 1 MB reply blob exceeds MTProto `Message::MAX_BODY_SIZE` (`MAX_TRANSPORT_BUFFER_SIZE = 0xff000` minus framing) and panics the deserializer (`manual_tl.rs:91`). Allowed limits are exactly {262144, 524288}; default `limit = 524288` (config `download.part_bytes`).
- **A request must never straddle a 1 MiB boundary**: `floor(offset / 1048576) == floor((offset + limit - 1) / 1048576)`. The engine MUST split any desired range at MiB boundaries and reassemble. (With the v3.1 512 KiB cap the splitter never straddles — 512 KiB divides 1 MiB — but the rule stays normative for safety.)
- **Full-document fetches MUST request a fixed 512 KiB chunk** and trim locally: a "remaining bytes"-sized limit below 4096 (small manifest/snapshot tails) fails with `LIMIT_INVALID` (v3.1 live-verified).
- `inputDocumentFileLocation` with `id`, `access_hash`, `file_reference`, `thumb_size = ""`.
- Handle `FILE_MIGRATE_X` (file lives in DC X; grammers assists; dedicated sessions on the media DC may reuse the same auth key without re-login).
- **Handle `upload.fileCdnRedirect`**: implement the CDN path per core.telegram.org/api/cdn: `upload.getCdnFile` with `cdn_file_token`, decrypt with AES-CTR using the redirect's `encryption_key`/`encryption_iv` (the first 32 bytes returned are the AES-CTR IV override per the CDN spec — follow the official doc), verify each part against `upload.getCdnFileHashes` (SHA-256). If implementing the CDN path is not feasible in the selected client, catch the redirect, retry the fetch on a fresh connection (redirects are connection-dependent), and if it persists write a blocker — never return wrong bytes silently.
- Trim alignment padding: when serving a record whose object offsets are not 4 KiB aligned (they always are, because records are `record_size+16` with record_size ∈ {1,2,4} MiB — but code MUST NOT assume), the engine clamps the final aligned read to the object size and trims prefix/suffix bytes before AEAD verification.
- File references: on `FILE_REFERENCE_EXPIRED`/`FILE_REFERENCE_INVALID`, refresh via `channels.getMessages(channel, message_id)` and retry the exact range. Refreshes are cached per (channel, message) with a 10-minute negative TTL; a burst of refreshes for the same message is collapsed into one.
- Per-DC parallelism bounded by the live `large_queue_max_active_operations_count` and by config `download.workers` (default 4, max 8) outstanding `getFile` requests per session connection; use a grammers `SenderPool` / extra sessions to the media DC reusing the auth key.

## 9.6 Flood-wait and throttle governors (both apps)

- A single `TelegramGovernor` (token bucket, `governor`) per (DC, method class): `upload_write`, `getfile_read`, `channel_admin` (joins/history). Defaults: start unthrottled; the governor exists to react and smooth.
- On `FLOOD_WAIT_X`: set cooldown = X s + uniform jitter(0..5 s) for that class; halve the class rate for the next 60 s; all queued calls wait. Persist nothing across restarts except the diagnostic.
- On `FLOOD_PREMIUM_WAIT_X` (non-premium speed cap after very large transfers): respect the wait AND surface a distinct UI/diagnostic state "speed-capped: non-premium Telegram account" (this is Telegram's intended behavior, not an error).
- Never spin: every network call has a timeout (default 30 s for control, 120 s for upload parts), bounded retries (default 4) with exponential backoff + jitter, and explicit cancellation.
- Upload pacing: at most one object upload stream active by default (`parallel_uploads = 1`); replicas upload sequentially (each replica is a full upload).
- Metadata-channel history reads are cursor-based (highest message id already seen); never re-scan from the beginning.

## 9.7 Mock transport (mandatory test double)

`mv-telegram` MUST expose the transport as a trait (`TelegramTransport`, Section 20) with a full in-memory mock implementation used by all default tests: fake channels, documents, part storage, injected `FLOOD_WAIT`/`FILE_REFERENCE_EXPIRED`/`FILE_MIGRATE_X`/CDN-redirect faults. Live Telegram is only touched by `--features live-telegram` tests run manually with real credentials.

---

# 10. Storage Layout, Packing, and Distribution

## 10.1 From file to objects

```text
original file (N bytes, SHA-256 = H)
  → records: ceil(N / record_size) records, wire sizes (record_size + 16) except last
  → records concatenated in order = encrypted byte stream (E bytes)
  → objects: contiguous slices of E, cut ONLY at record boundaries, each ≤ effective object size
  → each object uploaded R times (replicas) to distinct channels per the distribution policy
```

- `object_id`: 12 random bytes, hex, `ob_`-prefixed.
- Object content = the wire bytes of records `[first_index ..= last_index]` of the release. Offsets are therefore computable: record `i`'s wire starts at `(i - first_index) * (record_size + 16)` within the object (uniform layout; the manifest also carries per-object explicit offsets for the non-uniform tail — see Section 11).
- One-object releases are the common case for files ≤ ~1.8 GB.

## 10.2 Distribution policies

Given C configured storage channels and replica count R (1 ≤ R ≤ C):

- `fill-first`: fill channel 1 to capacity, then channel 2, … replicas placed on the next channels cyclically.
- `round-robin`: object k primary = channel `k mod C`.
- `spread` (default): object k primary = channel `k mod C`; replicas = channels `(k+1) mod C … (k+R) mod C` — maximizes channel diversity so parallel replica reads spread across channels.

The manifest records every location (primary + replicas) per object. Logical object identity (`object_id`) NEVER depends on Telegram message ids.

## 10.3 The storage-channel registry (metadata channel, doc type 1)

Published whenever the publisher's channel set changes; content (inside the encrypted envelope):

```jsonc
{
  "schema": "mv.registry",
  "major": 1, "minor": 0,
  "publisher_id": "pub_…",
  "registry_revision": 3,
  "channels": [
    { "label": "shelf-a", "invite_hash": "t.me/+…", "enabled": true },
    { "label": "shelf-b", "invite_hash": "t.me/+…", "enabled": true }
  ],
  "issued_at": "…"
}
```

Consumers use it to lazily join storage channels (Section 9.2) and to keep a channel → publisher map for diagnostics. `enabled: false` means "publisher asks consumers to stop using it" (advisory only; existing manifests that reference it remain valid).

## 10.4 Replica placement cost display

Before publishing, MediaVault prints the exact cost: total upload bytes = `E × R`, per-channel byte distribution, and expected duration at a configurable assumed uplink. `publish --yes` skips the prompt (for scripts).

---

# 11. Release Manifest (doc type 4; encrypted, signed, rich metadata)

The manifest is the single richest object in the system: it captures **every** fact needed to verify, locate, decrypt, search, and play a release — including the complete part/record/object layout, all channel locations, and the full publisher configuration that produced it.

## 11.1 Manifest JSON schema (frozen; signed, then encrypted per Section 6.6)

```jsonc
{
  "schema": "mv.manifest",
  "major": 1,
  "minor": 1,   // v3.2: minor 1 is ADDITIVE only (audio_languages, ai_enrichment); §11.1 tail compat rule

  // ---- identity ----
  "manifest_hash": "hex(sha256(full published envelope bytes))",   // computed at publish; 64 hex; this is what catalog entries reference
  "release_id": "rl_…",                     // 24 hex
  "revision": 1,                            // bumped on republication of same release
  "title_id": "ti_…",                       // 32 hex, publisher-scoped stable title identity
  "publisher_id": "pub_…",
  "created_at": "RFC3339",
  "published_at": "RFC3339",
  "previous_manifest_hash": "hex|null",     // hash chain within a release revision history

  // ---- title metadata (search/grouping; all optional fields may be null but MUST be present as null) ----
  "title": {
    "kind": "movie | series | episode",
    "primary_title": "string",
    "original_title": "string|null",
    "aliases": ["string"],
    "year": 2024, "end_year": null,          // series span
    "genres": ["string"],
    "synopsis": "string|null",
    "external_ids": [                        // NEVER interchangeable; each typed
      { "provider": "imdb",  "entity": "movie", "id": "tt1234567" },
      { "provider": "tmdb",  "entity": "movie", "id": "27205" },
      { "provider": "tvdb",  "entity": "series", "id": "121361" }
    ],
    "poster_url": "string|null",             // external image URL only; no image upload in v1
    "background_url": "string|null"
  },

  // ---- series coordinates (present iff kind == episode) ----
  "series": { "season": 1, "episode": 2, "episode_title": "…|null" } | null,

  // ---- release technical metadata (never invented; provenance below) ----
  "release": {
    "label": "2160p.HEVC.HDR.AAC-GRP",       // human-facing one-liner
    "original_filename": "Example.2024.2160p…mkv",
    "container": "mkv | mp4 | webm | … | null",   // OPTIONAL claim, extension-derived; null = unknown
    "file_size": 19327352832,
    "file_sha256": "hex(64)",                // of the ORIGINAL plaintext file
    "duration_seconds": 8113.0 | null,        // optional
    "video": {
      "resolution": "2160p|null", "width": null, "height": null,
      "codec": "HEVC|null", "hdr": "HDR10|null", "frame_rate": null
    },
    "audio_tracks": [
      { "index": 0, "lang_bcp47": "en", "codec": "EAC3|null", "channels": "5.1|null", "default": true }
    ],
    "subtitle_tracks": [ { "index": 0, "lang_bcp47": "ta", "format": "srt|null", "forced": false } ],
    "edition": "Extended|null", "source": "BluRay|null", "release_group": "GRP|null",
    "audio_languages": ["en", "ta"],   // v3.2 additive: ALL languages detected across audio_tracks
                                       // (multi-audio releases); empty array = none detected; null allowed
  },
  "provenance": {                             // per-field provenance map
    "primary_title": "filename",             // "filename" | "folder" | "ai_suggested" | "external_database" | "publisher_confirmed" | "unknown"
    "year": "publisher_confirmed",
    "video.codec": "filename",
    "video.hdr": "unknown",                   // unknown fields MUST be null AND provenance "unknown"
    "audio_tracks": "publisher_confirmed"
  },

  // ---- encryption (Section 6) ----
  "encryption": {
    "aead": "XChaCha20-Poly1305",
    "format_version": 1,
    "record_size": 1048576,
    "record_count": 18433,
    "nonce_prefix": "base64(16)",
    "dek_envelope": { "wrap_nonce": "base64(24)", "wrapped_dek": "base64(48)" },
    "encrypted_size": 19339969812,           // E = Σ record wire sizes
    "content_hash_algo": "sha256"
  },

  // ---- parts layout (user-facing requirement: exhaustive part metadata) ----
  "objects": [
    {
      "object_id": "ob_…",
      "object_index": 0,                      // order within the release
      "encrypted_size": 1799996000,
      "object_sha256": "hex(64)",             // of the object's encrypted bytes
      "record_first": 0,                      // inclusive
      "record_count": 1717,                   // records packed in this object
      "record_wire_size": 1048592,           // uniform wire size inside this object
      // Layout is uniform and verifiable; per-record offsets are derived, not stored.
      // The tail record's wire size is derived: encrypted_size − (record_count−1)*record_wire_size,
      // asserted ≥ 17 (≥ 1 plaintext byte + tag) and ≤ record_wire_size.
      "locations": [                          // locations[0] is primary; remainder are replicas
        {
          "channel_id": -1001234567890,       // Telegram numeric id (a hint, not identity)
          "invite_label": "shelf-a",          // registry label, for humans/diagnostics
          "message_id": 451,
          "document_id": "5296442740762686538",
          "access_hash": "stringified i64",   // as returned by MTProto
          "file_reference": "base64",        // perishable; refreshed at runtime, Section 9.5
          "is_primary": true
        }
      ]
    }
  ],

  // ---- publisher configuration snapshot (versatility/auditability) ----
  "publish_config": {
    "distribution_policy": "spread",
    "replica_count": 2,
    "object_target_bytes": 1800000000,
    "telegram_limits_at_publish": { "upload_max_fileparts": 4000, "effective_max_object_bytes": 2097152000 },
    "upload_part_bytes": 524288,
    "client": { "app": "mediavault", "version": "3.0.0" }
  },

  // ---- optional sidecar subtitle assets (uploaded as separate small objects) ----
  "subtitle_assets": [
    { "lang_bcp47": "en", "format": "srt", "object_id": "ob_…", "locations": [ "…same shape…" ], "sha256": "hex" }
  ],

  // ---- v3.2 additive (minor 1): AI enrichment snapshot (§11.4); null when AI disabled/failed ----
  "ai_enrichment": {
    "provider": "openrouter",
    "model": "…",                          // exact model id used (auditability)
    "prompt_version": 1,
    "normalized": { "…mv.ai-meta payload per §11.4.1…" },
    "applied_fields": ["title.primary_title", "title.external_ids[imdb]", "release.audio[0].codec"]
  } | null,

  // ---- lifecycle ----
  "status": "active",                        // "active" | "withdrawn" (withdrawal also emits a tombstone, Section 12.5)
  "signature": "base64(Ed25519 over canonical bytes of this object minus the signature field)"
}
```

Minor-version compat (v3.2): manifest `minor: 1` is additive only (`release.audio_languages`, `ai_enrichment`). Consumers MUST accept a higher minor and ignore unknown fields; producers MUST NOT remove or re-interpret fields within major 1. The deterministic parser remains authoritative; AI-derived values carry provenance `ai_suggested` (the §11.1 provenance enum already reserves it) and NEVER overwrite `publisher_confirmed` fields.

## 11.2 Manifest processing rules (consumer)

1. Parse (bounded: max manifest size 8 MiB; reject larger).
2. Decrypt the metadata-channel envelope FIRST (Section 6.6), then verify the Ed25519 signature on the canonical inner bytes against the trusted publisher key (after key-history resolution), then validate.
3. Structural validation (reject on any failure): `Σ object.encrypted_size == encryption.encrypted_size`; per-object tail-record wire size in `[17, record_wire_size]`; `record_count == ceil(file_size / record_size)`; every object has ≥ 1 location and ≤ `replica_count` locations; all referenced channels exist in the registry or are resolvable; no integer overflow in any offset computation (checked arithmetic only — no unwrapped `+`/`*` on untrusted lengths).
4. Cache the verified manifest locally (SQLite; searchable fields extracted into catalog tables).
5. NEVER trust `channel_id`/`message_id`/`file_reference` as content identity — identity is `(publisher_id, release_id, object_id)`; Telegram coordinates are re-resolvable hints.

## 11.3 Metadata honesty rules

- Fields the publisher did not confirm are `null` with provenance `unknown` — never guessed defaults.
- Filenames are parsed as suggestions; MediaVault's review screen marks each parsed field; only confirmed fields become `publisher_confirmed`.
- `container` is an extension-derived claim used ONLY for HTTP Content-Type selection (Section 16), never as a playback-capability fact.

---

## 11.4 AI metadata enrichment — `mv.ai-meta` (v3.2; model-independent normalized schema)

Purpose: extract the MAXIMUM possible metadata from the FILE NAME (plus the optional parent-folder name and publisher-supplied hints) with a configurable LLM via OpenRouter — free-tier models supported — producing a FIXED normalized structure regardless of which model is configured. The deterministic parser (§13.3) stays authoritative for what it can prove; the AI fills gaps and catches compound release conventions the parser cannot (multi-audio releases, multiple video encodes, editions, external ids embedded in names).

### 11.4.1 Normalized output schema (frozen for ALL models)

```jsonc
{
  "schema": "mv.ai-meta", "major": 1, "minor": 0,
  "kind": "movie | series | episode | unknown",
  "title": {
    "primary_title": "string|null",
    "original_title": "string|null",
    "year": 2024, "end_year": null,
    "external_ids": [                       // 0..8 entries; typed; regex-validated
      { "provider": "imdb|tmdb|tvdb", "entity": "movie|series", "id": "tt1234567" }
    ]
  },
  "series": { "season": 1, "episode": 2, "episode_title": "…|null" } | null,
  "release": {
    "video": [                              // 0..4 entries (multi-encode names, e.g. x264 + HEVC hybrid)
      { "codec": "HEVC", "profile": "Main 10|null", "resolution": "2160p|null",
        "width": null, "height": null, "hdr": "HDR10|Dolby Vision|null",
        "frame_rate": null, "source": "BluRay|WEB-DL|…|null" }
    ],
    "audio": [                              // 0..8 entries — MULTI-audio releases are first-class
      { "lang_bcp47": "en|null", "codec": "TrueHD|EAC3|DTS-HD MA|AAC|…",
        "channels": "7.1|5.1|2.0|null", "atmos": true|null }
    ],
    "subtitles": [                          // 0..16 entries
      { "lang_bcp47": "…", "format": "srt|ass|embedded|null", "forced": false|null }
    ],
    "edition": "Extended|Remastered|…|null",
    "cut": "Theatrical|Director's Cut|…|null",
    "release_group": "…|null",
    "container": "mkv|mp4|…|null",
    "dual_audio": true | false | null
  },
  "confidence": { "primary_title": 0.9, "year": 1.0, "external_ids": 0.8 },   // per-field 0..1, clamped
  "warnings": ["string"]                    // e.g. "dropped invalid tmdb id 'abc'"
}
```

### 11.4.2 Normalization rules (the adapter MUST enforce; model choice cannot change the wire shape)

- Strict JSON only: request `response_format: {"type": "json_object"}` when the model supports it; otherwise a strict "output ONLY JSON" system prompt plus tolerant extraction of the first JSON object in the reply.
- Validate → clip → drop: unknown keys rejected; arrays clipped to the bounds above; `lang_bcp47` validated (ISO 639-1/2 → BCP 47), invalid → dropped + warning; external ids regex-validated (`imdb: ^tt\d{7,8}$`, `tmdb: ^\d+$`, `tvdb: ^\d+$`), invalid → dropped + warning; years restricted to 1890…(current year + 2); confidence clamped to [0,1]; every field may be null — the model is instructed to NEVER guess values absent from the name.
- The pipeline output is ALWAYS a valid `mv.ai-meta` document or NO document (AI failure ⇒ `ai_enrichment: null`; the §13.3 no-block rule holds).

### 11.4.3 OpenRouter provider contract

- `POST {base_url}/chat/completions` (default `https://openrouter.ai/api/v1`), header `Authorization: Bearer <api_key>`; `model` from config — REQUIRED when `[ai] enabled`; free-tier OpenRouter model ids end in `:free` and change over time, so the SRD never hardcodes one; `mediavault ai config-test` performs a minimal probe and reports any error verbatim.
- Request: temperature 0, bounded max tokens (default 1024), the §11.4.4 system prompt + user message. Response body cap 256 KiB; 2 retries with backoff+jitter; `max_calls_per_file = 1` (a cache hit makes it 0).
- Privacy (§19): ONLY the file name, optionally the parent-folder NAME, and the configured `extra_context` string leave the device. NEVER file contents, never full paths, never identity or channel data. The whole subsystem is OFF unless configured.

### 11.4.4 Prompt and application rules

- System prompt embeds: the exact §11.4.1 JSON schema, the never-guess rules, the multi-audio/multi-codec guidance ("extract EVERY audio codec/language present in the name"), the optional field allowlist (`[ai] metadata_fields`), and the publisher's `extra_context`. The prompt version constant bumps on ANY change (it is part of the cache key).
- User message: the file name; the parent-folder name when `send_folder_name`; per-add `--metadata-json` hints when provided.
- `mode = "fill_gaps"` (default): the AI fills ONLY fields that are null/unknown after filename+folder parse; parser fields are never overwritten.
- `mode = "override"`: AI values replace parser values with provenance `ai_suggested`; `publisher_confirmed` fields are STILL never overwritten.
- Applied fields are recorded in `manifest.ai_enrichment.applied_fields` for auditability.
- Cache: results cached in `ai_cache` keyed by `sha256(normalized_name ‖ folder ‖ model ‖ prompt_version ‖ hints)`, TTL `cache_days`; a cache hit makes ZERO network calls.
- Failure/timeout/rate-limit/invalid JSON ⇒ null enrichment + warning; publishing continues (never blocks §13.1).

---

# 12. Catalog Protocol (metadata channel)

## 12.1 The metadata channel is a message log

Every document posted to the metadata channel is an **encrypted envelope** (Section 6.6) uploaded as a Telegram document named `mv-<8 random bytes>.mvc` (opaque). Envelopes are append-only; the channel is the system of record. Message ids increase monotonically; the consumer's cursor is the highest processed message id.

## 12.2 Document types

| Type byte | Document | Purpose |
|---|---|---|
| 1 | REGISTRY | storage-channel registry (Section 10.3) |
| 2 | SNAPSHOT | full catalog snapshot for cold start / recovery |
| 3 | EVENT | incremental catalog event (add/update/tombstone) |
| 4 | MANIFEST | a release manifest (catalog entries reference manifests by content hash; fetching can be deferred to first playback, or eager per config `sync.eager_manifests = false`) |
| 5 | KEYROTATE | publisher signing-key rotation statement |

v3.2 note: directory-channel records (§8.6) are plaintext-signed bootstrap documents and are deliberately NOT part of this encrypted-envelope table — they travel on the directory channel, a different channel with a different trust role.

## 12.3 Snapshot content (inside the envelope, after signature verification)

```jsonc
{
  "schema": "mv.snapshot", "major": 1, "minor": 0,
  "publisher_id": "pub_…",
  "seq": 421,                                   // publisher-wide monotonic sequence
  "entries": [                                  // EVERY active release, complete
    {
      "title_id": "ti_…", "release_id": "rl_…", "manifest_hash": "hex(64)",
      "kind": "movie|episode", "primary_title": "…", "year": 2024,
      "external_ids": [ "…same shape as manifest…" ],
      "search_blob": "lowercased searchable text",   // title + aliases + filename + langs + label
      "quality": { "resolution": "2160p|null", "codec": "HEVC|null", "hdr": "HDR10|null",
                   "size": 19327352832, "audio_langs": ["en","hi"], "subtitle_langs": ["ta"] },
      "series": { "season": 1, "episode": 2 } | null,
      "status": "active"
    }
  ],
  "issued_at": "…"
}
```

## 12.4 Incremental events (hash-chained)

```jsonc
{
  "schema": "mv.event", "major": 1, "minor": 0,
  "publisher_id": "pub_…",
  "seq": 422,
  "prev_event_hash": "hex(sha256 of previous event's full envelope bytes)",
  "event": "release_added" | "release_updated" | "release_withdrawn" | "title_updated",
  "payload": { "…same entry shape as snapshot…" },
  "issued_at": "…"
}
```

Rules: strictly increasing `seq`; `prev_event_hash` must match the previously applied event or the chain is broken → reject the event and everything after it until a newer SNAPSHOT covers the gap; conflicting events (same `seq`, different hash) → keep first, diagnostic. Every event is signed exactly like snapshots.

## 12.5 Tombstones

`release_withdrawn` is the ONLY withdrawal signal. A missing message, a deleted channel, a permission error, or an unreachable replica is NEVER a withdrawal — it is a retriable storage state (Section 18.3).

## 12.6 Publication cadence (publisher side)

- Default: publish an EVENT per release change; publish a SNAPSHOT every `publish.snapshot_interval` events (default 50) or on demand (`mediavault catalog snapshot`).
- Ordering (MUST): objects uploaded → replicas verified → manifest published → catalog event published → bootstrap record updated iff channel set / mode / key changed → **directory record published** (bump `registry_sequence`, re-sign, publish per §8.6.4) → **v3.4: fabric event published** (same envelope to shard + root relays per §8.7.5).

## 12.7 Consumer synchronization algorithm

Phased execution (v3.3, normative; M10 implementation). The three phases run in this order; only phase 2 is concurrent:

- **Phase 1 — plan (sequential, DB thread):** read `last_cursor` / `last_seq` per publisher and derive the publisher's catalog key from its bootstrap. No network I/O.
- **Phase 2 — fetch (concurrent, bounded):** for each publisher (independently, in parallel, bounded by `sync.max_publishers_parallel`, default 4, clamp 1–32):
1. Ensure metadata-channel membership (resolve; join via invite hash if needed).
2. Fetch channel history backwards from the cursor (batch 100 messages) until: cursor reached, OR a SNAPSHOT with `seq ≤ cursor_seq` is found, OR channel start.
3. Cold start: apply the newest SNAPSHOT transactionally, then subsequent events.
4. Warm start: apply events after the cursor; on chain break, rescan to the newest SNAPSHOT.
5. Verify every envelope (decrypt → signature → seq/prev-hash); store `cursor = max(message_id)`, `seq`, last-good state.
6. A publisher outage or verification failure NEVER deletes local catalog state; the catalog is marked stale (with last-successful-sync time) and keeps serving locally.
7. Manifests are fetched lazily on first playback (or eagerly when `sync.eager_manifests = true`), cached, verified once, and their content hash checked against the catalog reference.
- **Phase 3 — apply (sequential, DB thread):** as each publisher's fetch completes, open + signature-verify every envelope and write transactionally on the single catalog connection. Concurrent DB writers are forbidden; completion order = apply order.
- Failure isolation (phase 2 or 3): the publisher is logged and counted, the sync continues, its last-good catalog state is preserved (rule 6). Parallel and sequential sync MUST produce identical catalog state (§21.9 gate).

---

# 13. MediaVault Application Specification

## 13.1 Publish pipeline (authoritative order)

1. Resolve source (file or folder; recursive scan for video-ish extensions plus `--any-extension` for unknowns).
2. Compute original size + streaming SHA-256 (never whole-file RAM buffering; 4 MiB read buffer).
3. Parse metadata (filename → folder → optional manual; Section 14).
4. Confirm metadata (interactive review or `--metadata-json` file for headless use; `--yes` accepts parsed values as `publisher_confirmed` for fields the user saw printed).
5. Allocate: `release_id`, `title_id` (deterministic from the identity key: `ti_ + hex(SHA-256(normalized_title_key)[0..16])` where `normalized_title_key = kind|imdb_id` when an IMDb id exists, else `kind|lower(primary_title)|year`), DEK, `nonce_prefix`, `record_size` (config, default 1 MiB).
6. Encrypt + pack: stream-read the file, encrypt records, write object files under a staging directory (`data_dir/staging/<release_id>/obj-<index>.mvo`), computing per-object SHA-256 while writing; cut objects at record boundaries at `object_target_bytes`.
7. Assign channels per distribution policy; enqueue upload jobs (primary + replicas per object).
8. Upload with the engine of Section 9.4 (journal-backed, resumable); verify each replica (size + name + first/last part hash; full hash if configured).
9. Generate + sign the manifest (Section 11), publish to the metadata channel (encrypted envelope), then publish the catalog EVENT (or SNAPSHOT per cadence), then update the bootstrap record (directory channel + Nostr fabric, §8.6.4/§8.7.5) iff registry/mode/keys changed.
10. Mark the release `published`; keep staged encrypted objects until `storage.keep_staged_days` (default 7) for re-replication, then auto-clean.

Never publish a manifest referencing an unverified object (D-ordering above; enforced by the journal state machine).

## 13.2 Upload journal (SQLite, authoritative state machine)

Per object: `object_id`, `release_id`, `staging_path`, `object_sha256`, `file_id`, `next_unconfirmed_part`, `part_acks` (bitmap blob), `upload_plan` (JSON: primary + replica channel/message slots), per-replica `state ∈ {pending, uploading, uploaded, verified, failed}` and error text. Crash at ANY point → restart → journal recovers; in-flight temp uploads are resumed or restarted per Section 9.4. `mediavault jobs retry <id>` / `jobs list` / `jobs clean`.

## 13.3 Metadata pipeline (mv-meta)

Order: filename parse → parent-folder parse → OPTIONAL AI enrichment (`[ai]`, §11.4 — disabled unless configured) → manual correction → confirm. (External-database enrichment remains post-v1 optional; the AI path is v3.2 and fully specified in §11.4.)

The AI stage (when enabled) receives ONLY the file name / folder name / configured hints, normalizes the model output into the frozen `mv.ai-meta` structure (§11.4.1), and NEVER blocks publishing or overwrites parser-confirmed fields. Deterministic parser fields keep provenance `filename`/`folder`; AI-applied fields get `ai_suggested`. Extract when present: title, year, season, episode, resolution, codec, HDR, source, release group, edition, language tags (ISO 639 / BCP 47 when present), container (extension only). A failed extraction NEVER blocks encryption/upload (fields default to null/unknown). The parser MUST handle at minimum the patterns in the test table (Section 21.2), including `Movie.2024.1080p.WEB-DL.x264-GROUP.mkv`, `Series.Name.S01E02.720p…`, `Series Name - S01 E02 - Title.mkv`, `tt1234567`-style folder ids, and malformed names (no crash; empty result). Provenance is attached per field at parse time.

## 13.4 MediaVault CLI (exact surface)

```text
mediavault init [--data-dir DIR]
mediavault identity {create|show|rotate --confirm|backup --passphrase|restore --file F}
mediavault telegram {login|logout|status|doctor}
mediavault channel {add --invite URL|--id N --label L [--kind storage|metadata|directory]|list|verify CHANNEL|remove CHANNEL}   # v3.2: --kind directory
mediavault channel set-policy --policy spread --replicas 2
mediavault nostr {publish|status}                   # v3.4: publish signed bootstrap to the fabric (§8.7.5)
mediavault add PATH [--folder] [--any-extension] [--metadata-json FILE] [--publish --yes]
mediavault publish [JOB_ID] [--yes]
mediavault jobs {list|retry ID|clean}
mediavault library {list|show RELEASE_ID}
mediavault withdraw RELEASE_ID --confirm          # publishes tombstone event
mediavault directory {publish|status}              # v3.2: signed bootstrap → directory channel (§8.6)
mediavault ai {extract "FILENAME" [--no-cache] | config-test}   # v3.2: §11.4 dry-run + provider probe
mediavault catalog {snapshot|status}
mediavault serve [--port N]                        # optional local JSON API daemon
mediavault config {show|set KEY VALUE|path}
mediavault doctor                                 # self-check: telegram, channels, nostr relays, disk, crypto KATs
```

Exit codes: 0 ok; 1 usage; 2 runtime error; 3 verification failure; 4 network/Telegram error (incl. flood-wait exhaustion); 5 config error. Every error prints machine-readable `error: code=… kind=… detail=…` plus a human line.

## 13.5 MediaVault local JSON API (daemon mode; phase M8, optional)

Loopback by default, bearer-token auth (`mediavault serve` prints a generated token). Endpoints mirror the CLI: `GET /api/v1/status|jobs|library`, `POST /api/v1/add|publish|withdraw|nostr.publish`. This API exists for future UIs and scripting; no UI is in scope.

---

# 14. StreamBridge Application Specification

## 14.1 Startup and serving model

`streambridge serve` (the main mode) runs a foreground daemon that:
1. Loads config; opens SQLite; starts the local HTTP server (media + Stremio add-on + JSON API) on loopback (default `127.0.0.1:9750`, config `network.bind`, `network.port`).
2. Runs periodic sync (interval `sync.interval_seconds`, default 900; immediate on start; manual `streambridge sync`).
3. Keeps serving the local catalog with zero network while offline; playback retries network operations per Section 18.
4. Exits cleanly on SIGINT/SIGTERM; no background daemon when not serving (a `--watch` flag keeps it alive as a sync daemon for headless boxes).

## 14.2 Local catalog and search (SQLite + FTS5)

Tables (full DDL in Appendix C): `publisher`, `publisher_key_history`, `bootstrap_cache`, `nostr_relay_state`, `catalog_entry`, `catalog_fts` (FTS5, `tokenize='unicode61 remove_diacritics 2'`, content table + sync triggers), `manifest_cache`, `playback_session`, `channel_membership`, `replica_health`, `setting`, `diagnostic_event`.

Search behavior (all local, no network):
- Query pipeline: exact external-id match (`tt…`, `tmdb:…`) → FTS5 prefix-aware query (`"term*"` on `catalog_fts`) → LIKE substring fallback on lowercased `search_blob`.
- Filters (indexed columns): kind, year, resolution, codec, hdr, publisher, audio language, subtitle language, season, episode, edition, source, status.
- Result limits + paging (Stremio `skip`), sorted by (title, year, publisher).
- Performance target: p95 < 50 ms per query over 100k entries; measured in tests (Section 21.6).
- Titles group by `title_id`; a title's releases across publishers are ALL shown — never silently collapsed or deduplicated away; a release is never auto-switched to another quality.

## 14.3 Playback session lifecycle

On stream request for release `R` from publisher `P`:
1. Look up the cached catalog entry; fetch + verify the manifest (lazy or cached).
2. Resolve channel membership (lazy join if needed, Section 9.2).
3. Unwrap the DEK once (Section 6.4); keep in a Zeroizing session key cache.
4. Open a session: generate a 128-bit session token (base64url, stored server-side with `release_id`, TTL default 12 h, idle timeout 60 s); NEVER put keys or the release id in the URL.
5. Head/tail index prefetch: immediately fetch the first `playback.head_prefetch_records` (default 2) and last `playback.tail_prefetch_records` (default 2) records at high priority — this satisfies containers whose indexes live at the head (MKV) or tail (MP4 `moov`), and is the single most effective first-frame/seek optimization.
6. Serve HTTP ranges through the range engine (Section 14.4). On seek, cancel obsolete prefetch beyond a small tolerance window; always prioritize the player's current request.
7. Close: token invalidated on idle timeout, TTL expiry, or server shutdown; in-flight requests are dropped safely (AEAD state per record is independent — nothing to roll back).

## 14.4 Range engine (bytes → records → objects → Telegram ranges)

For a requested plaintext range `[a, b]` of release with `record_size` rs:

```text
record index range:  i0 = a / rs … i1 = b / rs                 (integer division)
for each i in [i0..i1]:
  object O_i (from the manifest), record_first = O_i.record_first
  record i's CIPHERTEXT starts at (i − record_first) * O_i.record_wire_size within the object;
  its wire length is record_wire_size, except the release's final record (derived length, Section 11.2)
  plaintext bytes of record i cover [i*rs, min((i+1)*rs, N))
  desired object bytes: [o_i, o_i + wire_size(i) )
  split into legal upload.getFile requests (offset % 4096 == 0, limit ∈ {262144,524288}; 1 MiB forbidden per §9.5 v3.1)
  fetch from a healthy location (replica choice: Section 14.6)
  AEAD verify+decrypt record i (index taken from the manifest mapping — NEVER from response bytes)
  slice out the overlap with [a, b] and emit
```

Assembly is streaming: records are emitted as they decrypt; no whole-range buffering. All arithmetic uses checked operations; a computed range outside the object is a manifest-validation bug → reject (this cannot happen post-validation; defense in depth).

## 14.5 Prefetch and buffering (bounded, adaptive)

- Track per session: measured download throughput (EWMA over the last 16 requests), bytes served to the player, inferred bitrate.
- Prefetch window: maintain `min(playback.target_buffer_bytes, 2 × inferred_bitrate × 30 s)` bytes beyond the current read position, default `target_buffer_bytes = 32 MiB`, hard cap 64 MiB per session.
- Prefetch depth is bounded by `download.workers` (default 4) and the per-DC live caps; prefetch never preempts a player-requested byte; prefetch results populate the record cache.
- Cancel-on-seek: on a new range whose start differs from the read cursor by more than 1 MiB, cancel outstanding prefetch requests (via `CancellationToken`), keep completed records (they may be re-seeked), then restart prefetch from the new position (plus tail records if the seek is near EOF).

## 14.6 Replica health and throughput aggregation

- Health per (location) = EWMA RTT + consecutive-failure count; circuit states: healthy / half-open (probe after 60 s) / open (after 3 consecutive failures or any auth/permission failure).
- **Replica striping**: when ≥ 2 locations of an object are healthy, consecutive 1 MiB download requests are striped round-robin across them — aggregate throughput across channels and avoid saturating any single channel/session.
- Auth failures (CHANNEL_PRIVATE / no access) open the circuit permanently until the registry changes, and surface a diagnostic with the exact invite label so the user can rejoin.

## 14.7 Caching

- Memory: LRU record cache (key `release_id:record_index`), default 64 MiB, hit path is a memcpy — no crypto.
- Disk (optional, default ON at 1 GiB): stores decrypted records, encrypted at rest with XChaCha20-Poly1305 under the local cache key (Section 6.2); LRU eviction; `streambridge cache {status|clear|set-limit MiB|reindex}`.
- Plaintext unencrypted disk cache: FORBIDDEN by default; only behind `cache.allow_plaintext = true` with an explicit warning in config and at startup.

## 14.8 StreamBridge CLI (exact surface)

```text
streambridge init [--data-dir DIR]
streambridge telegram {login|logout|status|doctor}
streambridge nostr {discover|status}               # v3.4: one fabric discovery cycle; topology + health (§8.7.7)
streambridge publisher {import FILE_OR_URL [--secret STDIN_OR_ARG]|list|show PUB_ID|verify PUB_ID|remove PUB_ID}
streambridge sync [--publisher PUB_ID]
streambridge serve [--port N] [--bind ADDR] [--watch]
streambridge stremio {url|test}                  # prints install URL; `test` hits every endpoint locally
streambridge channel leave PUB_ID CHANNEL_LABEL   # membership housekeeping
streambridge cache {status|clear|set-limit MiB}
streambridge config {show|set KEY VALUE|path}
streambridge doctor
```

Same exit-code contract as MediaVault.

---

## 14.9 Directory-first discovery (v3.2)

StreamBridge's discovery pipeline starts at the configured directory channel (§8.6):

1. `[directory]` configured → join lazily → scan history from the stored cursor (batch 100) → for every `mvd-*.json` document: parse → verify (§8.5 checks) → upsert publisher + bootstrap_cache → schedule metadata sync for new/updated publishers (§12.7).
2. The Nostr discovery fabric (v3.4, §8.7.6) is consulted on EVERY cycle — mirror + backup, and the ONLY automatic source when no directory channel is configured; `discovery.order = "nostr-only"` skips the directory channel entirely.
3. `streambridge directory status` reports join state, cursor, records seen, per-publisher last-good sequence and fired fallback triggers; `streambridge nostr {discover|status}` (v3.4) runs one fabric cycle / reports topology + relay health; `streambridge discover` runs the full merged pipeline.

## 14.10 Title resolution and multi-quality stream listing (v3.2)

Requirement: for ONE requested title, StreamBridge returns EVERY published quality/encode of that title as separate, clearly-labeled streams — matching by external ids first, by aliases, and by file name when ids are absent — never silently substituting one quality for another (the §14.2/§15.6 rules are preserved and extended here).

Matching ladder (first hit wins; the hit collects ALL active releases of the matched title group):

1. **Exact external id**: request `tt…` → `title.external_ids[imdb]`; `tmdb:NNN` / `tvdb:NNN` (local JSON API and internal ids) → the matching TYPED id. Typed ids are NEVER cross-interpreted (§11.1: each provider id is its own identity).
2. **Title-id match**: request `mv…` → local `title_id` (exact).
3. **Alias match**: normalized title (lowercase, diacritics/punctuation-stripped) against `primary_title`, `original_title`, `aliases`, and the FTS5/`search_blob` pipeline (§14.2). A request id like `tt…` that no catalog entry carries MAY fall through to this step using the request's display text when available.
4. **Filename match** (lowest confidence, flagged in diagnostics): normalized token similarity ≥ 0.8 (Jaccard over alphanumeric tokens after stripping quality/tag tokens) between the request text and `release.original_filename` / the release `label`.
5. **No match** → HTTP 200 with `"streams": []` — NEVER a nearest-guess (§18.3 never-misinterpret rules apply to resolution).

For series requests (`id:season:episode`): steps 1–4 resolve the SERIES; the episode filter (`series.season/episode`) applies to the release set; releases without matching episode coordinates are excluded; a movie is NEVER returned for an episode request and vice versa.

Stream assembly per §15.6: one stream per release; dedupe ONLY identical `manifest_hash`; sort by resolution rank → size descending; the description carries resolution/codec/HDR/audio languages/size + publisher label so every quality is clearly distinguishable and clearly matches what was requested.

---

# 15. Stremio Add-on (served by StreamBridge)

Implement the real Stremio Add-on Protocol (reference: the SDK `protocol.md`, Appendix E). A generic video URL is NOT sufficient. All add-on routes live under `/stremio/` and MUST set `Access-Control-Allow-Origin: *` (required by the protocol, including `/manifest.json`). JSON responses: `Cache-Control: public, max-age=300` for catalog/meta, `no-store` for stream.

## 15.1 Endpoints

```text
GET /stremio/manifest.json
GET /stremio/catalog/{movie|series}/{catalogId}[/{extra}].json     extra: search=…&skip=N (urlencoded)
GET /stremio/meta/{movie|series}/{id}.json
GET /stremio/stream/{movie|series}/{id}.json                       series id: "{seriesId}:{season}:{episode}"
GET /stremio/subtitles/{movie|series}/{id}.json                    optional; only when subtitle assets exist
```

## 15.2 Add-on manifest (exact shape)

```jsonc
{
  "id": "org.mediavault.streambridge",          // config `stremio.addon_id`
  "version": "3.0.0",
  "name": "StreamBridge",
  "description": "MediaVault publishers over Telegram",
  "types": ["movie", "series"],
  "resources": [
    "catalog",
    { "name": "meta",     "types": ["movie","series"], "idPrefixes": ["mv"] },
    { "name": "stream",   "types": ["movie","series"], "idPrefixes": ["tt","mv"] },
    { "name": "subtitles","types": ["movie","series"], "idPrefixes": ["tt","mv"] }
  ],
  "catalogs": [
    { "type": "movie",  "id": "library", "name": "MediaVault", "extra": [ {"name":"search"}, {"name":"skip"} ] },
    { "type": "series", "id": "library", "name": "MediaVault", "extra": [ {"name":"search"}, {"name":"skip"} ] }
  ],
  "behaviorHints": { "adult": false }
}
```

## 15.3 ID scheme

- **Title ids**: when a trusted IMDb id exists → `tt…` (Stremio's Cinemeta then supplies meta and posters automatically; our meta endpoint is still authoritative for `mv` ids). Otherwise → `mv` + 16 hex of the local title key. `idPrefixes` matches exactly `["tt","mv"]`.
- **Series stream id**: `{seriesId}:{season}:{episode}` (Stremio convention). Movie stream id = the title id.
- Meta for `mv` ids MUST be served by us (that is why `meta` declares the `mv` prefix).
- v3.2: requests MAY also arrive as `tmdb:…`/`tvdb:…` through the local JSON API and internal resolution (§14.10); the add-on manifest still declares only `["tt","mv"]` prefixes (Stremio protocol requirement). External ids are matched TYPED — an imdb id never satisfies a tmdb request (§11.1).

## 15.4 Catalog response

```jsonc
{ "metas": [ {
    "id": "tt1234567",                // or "mv…"
    "type": "movie",
    "name": "Example Film (2024)",
    "poster": "https://…",            // from title.poster_url when present; omitted otherwise
    "releaseInfo": "2024",            // or "2021-2024" for series; omitted when unknown
    "imdbRating": null                // never invented; omit when null
} ] }
```

Paging: 100 metas per page via `skip`; `search` filters through local FTS5. Series entries aggregate their episodes (a title with episodes becomes one series meta).

## 15.5 Meta response (movies + series)

```jsonc
{ "meta": {
    "id": "tt1234567", "type": "movie",
    "name": "Example Film (2024)", "releaseInfo": "2024",
    "poster": "…|omitted", "background": "…|omitted",
    "description": "synopsis|omitted", "genres": ["…"],
    "runtime": "2h 15m",              // only when duration_seconds is known
    // series only:
    "videos": [ { "id": "tt123:1:2", "title": "S1:E2 Episode title", "season": 1, "episode": 2,
                  "released": "2026-12-25T00:00:00.000Z", "overview": "…|omitted",
                  "thumbnail": "…|omitted" } ]
} }
```

`releaseInfo`/`released` derive from confirmed metadata only; unknown → omit (never `null` strings, never invented dates).

## 15.6 Stream response

One stream object per playable release (across all publishers, sorted by resolution then size, best first):

```jsonc
{ "streams": [
  { "name": "MV • Shelf A",
    "description": "2160p • HEVC • HDR10 • en+hi • 18.0 GB",
    "url": "http://127.0.0.1:9750/m/<session-token>",
    "behaviorHints": { "notWebReady": false }
  }
] }
```

Rules:
- `name` = fixed prefix + publisher display name; `description` = the release label + langs + size. Both built from manifest fields; unknowns omitted, never guessed.
- `url` host:port is `network.advertise_host` (default `127.0.0.1`) + the media server port; path is the opaque session token (Section 14.3). Tokens are created per stream request, cached per (release, TTL), and rotate; keys are NEVER in the URL.
- `notWebReady`: `false` when `container ∈ {mp4, m4v, webm}`, else `true` (desktop Stremio plays via mpv; web Stremio needs web-safe containers). When container is unknown → `false` (desktop-first behavior; documented).
- All qualities remain separate streams (never collapse or silently substitute a different quality/encode).
- v3.2: the stream list is produced by the §14.10 resolution ladder — EVERY quality variant of the matched title is listed, each labeled with its own resolution/codec/HDR/languages/size badge derived from manifest fields, and sorted best-first. A request by `tt…`/`tmdb:…`/`tvdb:…` or by name resolves the same title group and yields the same multi-quality list.
- `subtitles` response (when assets exist): `{ "subtitles": [ { "url": "http://…/s/<token>", "lang": "en", "name": "English" } ] }` — external asset files only; NEVER claim to extract embedded subtitles.

## 15.7 Verification

`streambridge stremio test` must hit all endpoints locally, validate every response against the exact shapes above (including CORS headers), and exit non-zero on any mismatch. End-to-end acceptance (Section 23) requires the REAL Stremio desktop client (and, when available, the Android client) to browse, start, pause, resume, seek forward/backward, and switch qualities.

---

# 16. Local HTTP Media Server

## 16.1 Media endpoint `GET|HEAD /m/{token}`

Required behavior:

| Aspect | Requirement |
|---|---|
| `HEAD` | Same headers as GET, no body, NO media download triggered |
| `GET` without Range | `200 OK`, `Content-Length: N`, streamed body (records fetched on the fly; never whole-file buffering) |
| `GET` with single `Range: bytes=a-b` | `206 Partial Content`, `Content-Range: bytes a-b/N`, `Content-Length: b-a+1` |
| `Range: bytes=a-` (open end) | Serve `a..N-1` with 206 |
| `Range: bytes=-k` (suffix) | Serve last k bytes with 206 |
| Invalid / unsatisfiable range | `416`, `Content-Range: bytes */N` |
| Multi-range requests | NOT supported in v1: respond `416` with `Content-Range: bytes */N` and a diagnostic (documented behavior) |
| Headers | `Accept-Ranges: bytes`, `Content-Type` per §16.2, `Cache-Control: no-store`, `Connection: keep-alive` supported |
| Concurrency | Concurrent requests per session MUST work (players open parallel connections for index + tail reads); bounded by `playback.max_concurrent_range_requests` (default 4) with 429 + Retry-After beyond it |
| Cancellation | Client disconnect cancels in-flight Telegram work (CancellationToken) within one part timeout |
| Errors | Upstream Telegram failure mid-body: abort the connection (players retry); surface diagnostics; NEVER send wrong bytes or padded data |

Content-Range arithmetic MUST be exact (`/N` = original file size from the manifest, not the encrypted size).

## 16.2 Content-Type map (extension-derived; default `application/octet-stream`)

`mp4/m4v → video/mp4`, `webm → video/webm`, `mkv → video/x-matroska`, `mov → video/quicktime`, `avi → video/x-msvideo`, `ts → video/mp2t`, `ogv → video/ogg`.

## 16.3 Security

- Bind `127.0.0.1` (and `[::1]` when `network.bind_ipv6 = true`) by default. LAN exposure is opt-in (`network.lan = true` + `network.advertise_host`) and then REQUIRES `network.lan_token` (random bearer) on every request + a startup warning; the token applies to the media endpoint and API, while Stremio add-on routes stay token-free but read-only.
- Session tokens: 128-bit random, base64url, constant-time comparison, TTL + idle timeouts (Section 14.3), never logged, never in query strings.
- No directory listing, no path parameters, no static file serving beyond the spec.

---

# 17. Performance Requirements and Engineering Targets

**Honesty clause:** Telegram throughput is externally bounded by Telegram infrastructure, account type, DC, and network path. The system CANNOT guarantee "never throttled" — it is engineered to (a) never TRIGGER avoidable throttling (governors, live caps, bounded concurrency, membership hygiene), (b) degrade gracefully and transparently when throttled, and (c) maximize throughput within the rules (replica striping, 1 MiB parts, pipelining).

| Metric | Target | Measured how |
|---|---|---|
| Catalog search (local) | p95 < 50 ms @ 100k entries | benchmark test, M6 gate |
| Manifest fetch + verify + DEK unwrap (cached manifest) | < 20 ms + < 1 ms unwrap | instrumented, M6 gate |
| Time to first byte (new session, warm network) | < 2 s typical | live test, M6 |
| Time to first frame | < 5 s typical | live test with real Stremio, M6 |
| Seek to arbitrary position | < 2 s typical (head/tail prefetch makes index seeks ~instant) | live test, M6 |
| Sustained download (healthy network, 2 replicas striped, 1 MiB parts) | 30–80 Mbps typical | live measurement; reported as measured, not as guarantee |
| Playback memory | bounded; ≤ ~150 MiB RSS streaming state regardless of file size | automated assertion in e2e tests |
| Upload throughput | report actual; honor governor | live test, M4 |

Default tuning (all config-overridable, Appendix A): record cache 64 MiB; disk cache 1 GiB; download workers 4; part bytes 1 MiB; inflight upload parts 3; target buffer 32 MiB (cap 64 MiB); head/tail prefetch 2+2 records; parallel uploads 1; snapshot interval 50 events.

The engine MUST measure and expose (diagnostics endpoint + `streambridge doctor`): per-session throughput, RTT EWMA per location, cache hit ratio, flood-wait counts by class, CDN redirect count, refresh count. `IMPLEMENTATION_NOTES.md` records the measured defaults after live testing; production defaults may then be tuned ONCE, with before/after numbers.

---

# 18. Error Handling, Failure States, Diagnostics

## 18.1 Typed error taxonomy (both apps; single shared enum surface)

`config`, `io`, `crypto_auth` (AEAD/signature failure — never retried on same data), `telegram_flood{wait_s}`, `telegram_speed_capped{wait_s}`, `telegram_file_reference_expired`, `telegram_migrate{dc}`, `telegram_cdn_redirect`, `network`, `timeout`, `nostr_relay{url, phase}`, `bootstrap_invalid`, `manifest_invalid`, `manifest_version_unsupported`, `catalog_chain_broken`, `channel_access_denied`, `channel_join_limit`, `replica_unhealthy`, `object_missing`, `upload_part{code}`, `verification_failed`, `session_expired`, `range_invalid`, `storage_full`, `unsupported`.

Every network operation: timeout, bounded retries (default 4) with exponential backoff + jitter, cancellation support, `Retry-After`/flood-wait honored exactly. Permanent errors (crypto_auth, manifest_invalid) are NEVER retried silently.

## 18.2 Replica/channel failure handling

v3.2 additions:
- Directory-channel failures (unreachable, deleted, unjoinable, post denied) are RETRIABLE discovery states; discovery falls back to the Nostr fabric (§8.7.6) and NEVER interprets a directory outage as publisher withdrawal.
- Nostr-relay failures (connect, timeout, OK-false, malformed event) are isolated per relay: logged to `nostr_relay_state` with backoff, the tier write still succeeds at quorum (§8.7.5), discovery continues with the remaining relays + root failover (§8.7.6). A relay outage is NEVER interpreted as publisher withdrawal.
- AI enrichment failures (HTTP error, timeout, invalid JSON, rate limit) are no-op states: publish continues with `ai_enrichment: null` (§11.4.4).

Failover order per object: primary → replicas by health score; on failure of one location: mark unhealthy (Section 14.6), refresh file reference if that was the cause, retry the SAME record on the next location, continue the stream. Never mix bytes from different locations for one record (one record = one location, AEAD-verified).

## 18.3 Never-misinterpret rules

Missing message ≠ withdrawal. Deleted channel ≠ withdrawal. Permission failure ≠ withdrawal. Only a valid signed `release_withdrawn` event (or manifest `status: withdrawn`) is withdrawal. Publisher offline ≠ publisher malicious. Local catalog state survives all of the above.

## 18.4 Diagnostics

`diagnostic_event` table + `doctor` subcommand (both apps) covering: telegram connectivity, channel access (per channel: member? can read? can write?), Nostr relay reachability (per configured relay: connect, subscribe, last OK latency), disk space, crypto KAT self-check (Ed25519 + BIP-340), FTS5 self-check, config validity. Structured logs (`tracing`) with redaction filter that MUST drop: session tokens, file references, DEKs, catalog secrets, phone numbers. A crash-or-error report feature is NOT required; logs suffice.

---

# 19. Security Requirements (consolidated)

1. Authenticated encryption on every record; authenticate before exposing any plaintext byte (A1).
2. Signatures: bootstrap, registry, snapshots, events, manifests, keyrotate, and every Nostr discovery event (id recompute + BIP-340 + Ed25519 content + key binding, §8.7.3) — all verified before any content is trusted (A2).
3. Canonical serialization for all signatures (Section 6.6); re-serialization equality is a tested property.
4. No nonce reuse under one key (by construction, Section 6.3; tested).
5. AAD binds release id + record index + plaintext length (tested with negative vectors: flipped index/length/id MUST fail).
6. Untrusted input: ALL Telegram/relay bytes. Bounds: manifest ≤ 8 MiB; envelope ≤ 16 MiB; nostr event ≤ 128 KiB; JSON nesting depth ≤ 16; object count ≤ 4096/release; location count ≤ 16/object; checked arithmetic everywhere.
7. Secrets: zeroized key material; no keys/tokens in URLs, logs, or Telegram names/captions (opaque names only); owner-only file modes on data dir, session, and identity.
8. Local HTTP: loopback default; LAN opt-in with mandatory token; constant-time token compare; no method beyond GET/HEAD on media, read-only add-on routes.
9. Publisher signing key never used for encryption; DEK never equals a derived key; catalog secret never in Telegram plaintext (open mode carries it in bootstrap only — accepted, documented, not DRM).
10. Key rotation continuity verified; lost key without rotation = dead identity, stated plainly (Section 7.3).
11. Session tokens unguessable (CSPRNG), TTL'd, invalidated on server shutdown.
12. Update chain: reject rollback (lower seq), reject fork (conflicting same-seq), tombstone semantics enforced.
13. Disk cache encrypted at rest by default; plaintext opt-in requires explicit config + startup warning.
14. Dependencies: audited/maintained crates only; no custom crypto primitives; `cargo audit` runs clean (or exceptions documented in IMPLEMENTATION_NOTES.md).

---

# 20. Rust Module Contracts (normative trait shapes)

These shapes are binding in spirit; adjust only for async-trait/edition mechanics. The HTTP layer MUST NOT bypass these boundaries.

```rust
// mv-telegram
#[async_trait::async_trait]
pub trait TelegramTransport: Send + Sync {
    async fn login(&self, credentials: LoginFlow) -> Result<(), TelegramError>;
    async fn resolve_or_join_channel(&self, invite_hash: &str) -> Result<ChannelRef, TelegramError>;
    async fn upload_document(
        &self,
        channel: &ChannelRef,
        source: &mut (dyn AsyncRead + Unpin + Send),   // streamed, never whole-file in RAM
        size: u64,
        journal: &dyn UploadJournalSink,
    ) -> Result<UploadedDocument, TelegramError>;
    async fn download_range(
        &self,
        doc: &DocumentRef,
        offset: u64,                                    // pre-aligned by the engine
        length: u32,
    ) -> Result<bytes::Bytes, TelegramError>;
    async fn refresh_file_reference(&self, doc: &DocumentRef) -> Result<DocumentRef, TelegramError>;
}

// mv-crypto
pub trait RecordCipher {
    fn encrypt_record(&self, release: &ReleaseCtx, index: u64, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError>;
    fn decrypt_record(&self, release: &ReleaseCtx, index: u64, wire: &[u8]) -> Result<Vec<u8>, CryptoError>;
}
pub fn wrap_dek(kwk: &[u8; 32], release_id: &[u8; 12], dek: &[u8; 32]) -> DekEnvelope;
pub fn unwrap_dek(kwk: &[u8; 32], release_id: &[u8; 12], env: &DekEnvelope) -> Result<Zeroizing<[u8; 32]>, CryptoError>;

// mv-engine
#[async_trait::async_trait]
pub trait RangeSource: Send + Sync {
    async fn read_plaintext_range(
        &self,
        release: &VerifiedManifest,
        start: u64,
        length: u64,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<bytes::Bytes, EngineError>;
}

// mv-nostr (Section 8.3, v3.4): NostrTransport trait + mock relay + (live-nostr) ws client;
// event.rs: NostrEvent {id, pubkey, created_at, kind, tags, content, sig}, event_id() per NIP-01;
// keys.rs: nostr_keypair_from_seed(ed25519_seed) -> (x-only pk, sk) per §7.1;
// fabric.rs: shard(), relay sets, redundant publish with quorum+failover, parallel shard scan;
// verify.rs: verify_event_chain() implementing §8.7.3 checks 1–5.
// mv-store repositories: per Section 5.1 ownership.
```

`RangeSource` returns a stream-friendly Bytes; the HTTP layer maps it to chunked/Content-Length responses.

---

# 21. Testing Requirements (part of the definition of done)

## 21.1 Cryptography (unit, `mv-crypto`)
KATs from Section 6.7 + negative tests: corrupted tag, truncated wire, wrong index, wrong release id, wrong length, wrong nonce prefix, non-final short record rejected. Deterministic two-implementation cross-check (openssl CLI) documented in the fixture.

## 21.2 Metadata parser (unit, `mv-meta`)
Table-driven: 30+ real-world filename patterns (movies, SxxExx variants, multi-episode, `tt` ids, quality strings, HDR tags, language tags, malformed). Every case asserts extracted fields AND provenance. Malformed ⇒ empty result, never panic (proptest/fuzz over random filenames, no panic invariant).

## 21.3 Layout/mapping (unit + property, `mv-engine`)
For every `record_size ∈ {1,2,4} MiB` and sizes {0, 1, rs−1, rs, rs+1, 2·rs+123, 1_800_000_000, 4_000_000_000}: record_count math; object cutting at record boundaries; tail-record wire-size derivation; byte-offset inversion (a → record → object → offset → back). Property: `first_covering_record(a) == a / rs` and reassembly of all records equals the original byte stream (round-trip test with random data, mock transport).

## 21.4 Telegram (mock transport, default CI; live behind `--features live-telegram`)
Mock faults injected: FLOOD_WAIT, FILE_REFERENCE_EXPIRED, FILE_MIGRATE_X, FILE_PART_X_MISSING, CDN redirect, permission loss, missing message, truncated part, size mismatch. Live checklist (manual, real account + private channel + real 2 GB-ish file) is a separate documented runbook in `docs/OPERATIONS.md`; results recorded in IMPLEMENTATION_NOTES.md.

## 21.5 Byte preservation (e2e over mock + live)
For a matrix of containers (mp4 with head/tail moov, mkv, webm, ts, avi, unknown extension) and sizes (empty, 1 byte, exactly rs, rs+1, multi-object, >2 objects): full-decrypt and assert `SHA256(original) == SHA256(decrypted)`; plus range reads at 10 scattered offsets (including 0, N−1, crossing record boundaries) equal the original file slice.

## 21.6 HTTP + Stremio (integration)
GET/HEAD/206/416 matrix (exact headers, incl. `Content-Range: bytes */N`), suffix ranges, concurrent ranges, token expiry → 404, cancellation on dropped client, CORS `*` on every add-on route, exact add-on response shapes (Section 15) validated by schema-strict tests, search/skip paging. FTS benchmark: 100k synthetic entries, p95 < 50 ms asserted in CI (release profile).

## 21.7 Resilience e2e (mock)
Kill-and-restart upload at every 10% part boundary → journal resumes, no duplicate parts, manifest published only after verification. Chain break → rescan to snapshot. Replica failover mid-stream without data corruption. Seek storm (100 random seeks/s) → bounded memory, no cross-session leaks, correct bytes always.

## 21.8 Static hygiene (CI gates)
`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` green, `cargo audit` clean-or-documented, no `unwrap()`/`expect()` in network/crypto/HTTP paths (allow in tests + main bootstrap), no `TODO`/`unimplemented!` in shipped code paths.

---

## 21.9 Directory channel, AI enrichment, multi-quality resolution (v3.2)

- **Directory**: sign/verify round-trip; publisher-id-from-key mismatch rejected; sequence regression rejected; `previous_record_hash` chain break detected; directory-first ordering over the mock transport; fabric fallback fires on directory outage; `accept_publishers` allowlist gating; `mvd-*.json` filename convention; directory publish after release publish (ordering test).
- **AI enrichment**: normalization fixtures — THREE different mock "model" outputs (verbose, terse, malformed) normalize to the SAME `mv.ai-meta` document; array bounds clipping; invalid id/lang dropped WITH warnings; `fill_gaps` never overwrites parser fields; `override` mode respects `publisher_confirmed`; provider failure ⇒ null enrichment and publish proceeds; cache hit ⇒ zero HTTP calls (mocked server); privacy test asserts the request body contains filename/hints ONLY (no path, no file bytes).
- **Resolution**: ladder unit tests — imdb exact; tmdb/tvdb typed match (no cross-provider matches); alias; fuzzy ≥ 0.8 accepted, < 0.8 rejected; no-match ⇒ empty list; series episode filtering; movie-never-returned-for-episode; multi-quality ordering (resolution rank → size); dedupe by `manifest_hash`.

## 21.10 Nostr discovery fabric (v3.4, M11)

- **Event KAT**: for a fixed seed, the derived Nostr keypair, the event id (sha256 over the NIP-01 array) and the Schnorr signature are asserted against a vector generated with a REFERENCE Nostr implementation; a second independently-written verifier in the test re-checks the id serialization rules (compact separators, escape set).
- **Verification chain negatives**: flipped content byte (id mismatch), wrong sig, key-binding mismatch (valid event, `nostr_pubkey` ≠ event pubkey), oversized event, wrong kind, wrong `d` format, pre-v3.4 unbound record — EACH rejected with its exact typed error, catalog untouched.
- **Mock-relay semantics**: replacement by `(kind, pubkey, d)` keeps only the latest; `duplicate:` OK counts as success; filters (`#t`, `authors`, `kinds`, `since`, `limit`) evaluated per NIP-01.
- **Bootstrap-from-nothing**: consumer with NO directory channel configured discovers N ≥ 3 publishers across ≥ 3 shards via the fabric alone; sync lands their catalogs (full §8.5 pipeline).
- **Parallel shard learning**: publishers spread over `shard_count = 4` shards are all learned in ONE fabric cycle with concurrent relay scans; correctness = the same publisher set as a sequential scan.
- **Redundancy + failover**: with `relays_per_shard = 2`, killing one shard relay (mock fault) does NOT lose the record; killing the ENTIRE shard fabric (all shard relays down) degrades discovery to the root failover copies — same publisher set learned, root-scan diagnostic logged.
- **Quorum write**: publish succeeds when ≥ `write_quorum_shard` shard acks arrive and the rest time out; zero quorum → retriable failure state, release publish unaffected.
- **Local websocket integration** (default CI): a minimal in-test NIP-01 relay server over `tokio-tungstenite` (OK/EOSE/REQ semantics) against the LIVE client code path — proves frame-level compatibility without touching public relays. A separate MANUAL live checklist (read-only against public relays: connect, REQ, receive) is documented in OPERATIONS.md.
- **Merge rules**: fabric-discovered record can NEVER regress a fresher directory-learned publisher (highest `registry_sequence` wins, §8.7.6 step 5).
- **Test-isolation rule (learned live)**: any test that publishes MUST set `nostr.enabled = false` or configure `mock://` relay pools — default configs point at REAL public relays, and a test with default `[nostr]` under `live-nostr` writes real events to the public network. Every workspace test is audited against this rule.

# 22. Build, Packaging, Delivery Milestones

## 22.1 Build & packaging

- `cargo build --release` produces `mediavault` and `streambridge` binaries.
- Targets for v1: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `x86_64-apple-darwin`, `aarch64-apple-darwin`. Cross-compile check: `aarch64-linux-android` (library targets only; no APK in scope — Section 23.2).
- Per-OS packages (zip/tar.gz) containing the binary + `docs/EXAMPLES/*.toml` + README.
- `--version` prints semver + git hash; config validation errors are explicit at startup with key names.

## 22.2 Milestones (strict order; each gate = compiling workspace + its tests green + notes updated)

| M | Deliverable | Gate (must pass) |
|---|---|---|
| M0 | Workspace, `mv-protocol` (schemas, canonical JSON), `mv-crypto` (record cipher, DEK wrap, HKDF, KATs) | KATs pass; canonical-JSON round-trip property tests; negative crypto tests |
| M1 | `mv-identity` (create/rotate/backup), bootstrap create/verify | identity + backup/restore round-trip; bootstrap negative tests (bad sig, seq regression, key/id mismatch) |
| M2 | `mv-store` (DDL, migrations, FTS5, repos), `mv-meta` parser | migrations idempotent; parser table tests; FTS search correctness |
| M3 | `mv-telegram`: login/session, channel resolve/join (private only), upload engine + journal, download engine (alignment, MiB straddle, file-ref refresh, migrate), governor, mock transport + fault injection | all mock fault tests; alignment property tests |
| M4 | `mediavault` binary end-to-end vs mock, then live: add → encrypt → pack → upload → verify → manifest → catalog → bootstrap publish | e2e byte-preservation over mock; live checklist with real account/channel/file executed and documented |
| M5 | `mv-engine`: mapping, range assembly, prefetch, caches, replica health | mapping property tests; range-assembly round-trips; cache eviction tests |
| M6 | `streambridge` binary: sync (discovery→catalog), serve (media server + Stremio add-on), session lifecycle | HTTP/Stremio integration suite; real Stremio desktop client plays + seeks a real file (recorded) |
| M7 | Hardening: failover mid-stream, seek storm, restart mid-upload, speed-cap/flood states, diagnostics/doctor, `cargo audit` | resilience e2e suite; audit clean/documented |
| M8 | Packaging: release builds for all targets, example configs, OPERATIONS.md, final end-to-end acceptance run | Section 23 checklist fully green; binaries packaged |
| M9 | v3.2 enhancements: directory channel (publisher + consumer), OpenRouter metadata enrichment (`mv.ai-meta`), multi-quality resolution ladder | §21.9 suite green; live directory publish + directory-first sync exercised against real channels (or the live checklist documented in BLOCKERS.md / IMPLEMENTATION_NOTES.md) |
| M10 | v3.3 parallel publisher sync (§12.7 phased execution, `sync.max_publishers_parallel`): plan/fetch/apply split, bounded concurrent fetch pool, serialized apply | §21.9 suite green incl. the parallel-vs-sequential e2e gate; live re-verified: multi-publisher directory sync completes with per-publisher isolation and printed wall time |
| M11 | v3.4 Nostr discovery fabric (§8.7): `mv-nostr` crate (events, BIP-340 keys/signatures, mock relay transport, live-nostr ws client, shard fabric), publisher fabric writes (shard + root tiers, quorum, failover), consumer fabric discovery (shard index, parallel shard scan, root failover, merge rules), paste-mirror removal (§8.8), bootstrap `nostr_pubkey` (minor 2) | §21.10 suite green; `cargo test --workspace` green; local websocket integration passes; live read-only relay connectivity documented in OPERATIONS.md/IMPLEMENTATION_NOTES.md |

If any gate is not fully verifiable (e.g., no live credentials), complete everything verifiable with the mock transport, then write the live checklist into BLOCKERS.md/IMPLEMENTATION_NOTES.md — do NOT fake live results.

---

# 23. Definition of Done

## 23.1 End-to-end acceptance (the v1 ship gate)

1. `mediavault init` + identity + Telegram login + private channel setup (+ optional Nostr fabric config).
2. `mediavault add` + publish a real multi-object test release (~4 GB MKV) with 2 replicas across 2 storage channels.
3. `streambridge init` + Telegram login + `sync`: publisher discovered via the directory channel and/or the Nostr fabric, identity verified through the §8.7.3 chain, catalog populated.
4. Stremio (real desktop client; Android client additionally when available) installs the add-on URL, browses, searches, opens the title, sees all quality releases.
5. Playback starts; pause/resume; seek forward and backward (including near-EOF); quality switch to another release.
6. Network interruption mid-playback recovers (bounded retries, no wrong bytes).
7. A storage channel outage triggers replica failover with the stream continuing.
8. Fully-downloaded file's SHA-256 equals the original's.
9. Memory stays bounded throughout (log-verified).
10. `streambridge doctor` green; `cargo test --workspace` green; Section 21 suite green.

## 23.2 Out of scope for v1 (explicit)

Android Kotlin UI + APK (the Rust core must cross-compile to `aarch64-linux-android`); torrent/TorBox ingestion; IPFS/DHT/GossipSub/blockchain; transcoding/remux/FFprobe; mandatory external metadata services (AI/OpenRouter, TMDB/TVDB — post-v1 optional behind the config of Appendix A.4); recipient-wrapped per-user keys (DRM-ish restricted mode refinement); CDN-hosted add-on (loopback only); background daemons; global Telegram search; multi-account pools.

---

# Appendix A — Configuration Schemas (TOML, with defaults)

## A.1 `mediavault` config (path: `<data_dir>/config.toml`)

```toml
[general]
data_dir = "~/.local/share/mediavault"        # default per-OS via `directories`

[telegram]
api_id = 0                                    # from my.telegram.org; required
api_hash = ""                                 # required
session_file = "session"                      # under data_dir

[publish]
record_size_mib = 1                           # 1 | 2 | 4
object_target_bytes = 1800000000
distribution_policy = "spread"                # fill-first | round-robin | spread
replica_count = 2
upload_part_bytes = 524288                    # default 512 KiB (Telegram max); validated: multiple of 1024 that divides 512 KiB
upload_inflight_parts = 3                     # 1..=8
parallel_uploads = 1
verify_full_hash = false
snapshot_interval_events = 50
keep_staged_days = 7

[nostr]                                       # v3.4: Nostr discovery fabric (§8.7)
enabled = true                                 # false = directory-channel/manual-import only (restricted mode may want this)
relay_pool = [                                 # operator relay pool; shard sets are drawn from it (§8.7.4)
  "wss://relay.damus.io", "wss://nos.lol", "wss://nostr.wine",
  "wss://relay.primal.net", "wss://relay.nostr.band", "wss://offchain.pub",
]
root_relays = []                               # override the root tier (empty = pool[0..4])
shard_count = 16                               # 1..=256
relays_per_shard = 2                           # redundancy inside a shard set
write_quorum_shard = 1                         # acks required for the shard-tier write to count as success
write_quorum_root = 1                          # acks required for the root-tier write
read_timeout_seconds = 5
publish_timeout_seconds = 5
max_parallel_relays = 8                        # consumer-side scan concurrency (streambridge reads this too)

[storage]
channels = []                                 # labels of configured channels (set via CLI)

[directory]                                   # v3.2: Telegram directory/registry channel (§8.6)
enabled = false
channel = ""                                  # label of the channel added with `channel add --kind directory`
publish_on_release = true                     # bump registry_sequence + publish after EVERY release publish

[ai]                                          # v3.2: OpenRouter metadata enrichment (§11.4)
enabled = false
provider = "openrouter"
base_url = "https://openrouter.ai/api/v1"
api_key = ""                                  # required when enabled; treated as a secret, never logged
model = ""                                    # REQUIRED when enabled; any OpenRouter model id; free-tier ids
                                              # end in ":free" and change over time — never hardcoded
mode = "fill_gaps"                            # fill_gaps | override (publisher_confirmed always wins)
request_timeout_seconds = 30
max_retries = 2
cache_days = 30
send_folder_name = true                       # parent-folder NAME as context (never full paths)
extra_context = ""                            # optional publisher hint appended to every prompt
metadata_fields = []                          # optional allowlist of fields the AI may fill; empty = all

[security]
identity_protection = "keyfile"               # keychain | keyfile | passphrase

[logging]
level = "info"
redact = true                                 # always true; cannot disable redaction
```

## A.2 `streambridge` config (path: `<data_dir>/config.toml`)

```toml
[general]
data_dir = "~/.local/share/streambridge"

[telegram]
api_id = 0
api_hash = ""
session_file = "session"

[sync]
interval_seconds = 900
eager_manifests = false
max_publishers_parallel = 4

[directory]                                   # v3.2: directory channel to scan (§8.6, §14.9)
enabled = false
channel = ""                                  # invite (@name / t.me/… / +hash) or channel id of the directory channel

[discovery]
order = "directory-first"                     # directory-first | nostr-first | nostr-only (v3.4)
refresh_seconds = 900
accept_publishers = "any"                     # any | allowlist
allowlist = []                                # publisher ids when accept_publishers = "allowlist"

[network]
bind = "127.0.0.1"
port = 9750
bind_ipv6 = false
lan = false                                   # opt-in; requires lan_token
lan_token = ""
advertise_host = "127.0.0.1"                  # host used in stream/subtitle URLs

[download]
part_bytes = 524288                           # 262144 | 524288; 1048576 FORBIDDEN (v3.1 live-verified: a 1 MB reply blob overflows MTProto Message::MAX_BODY_SIZE)
workers = 4                                   # 1..=8
timeout_seconds = 120

[playback]
head_prefetch_records = 2
tail_prefetch_records = 2
target_buffer_bytes = 33554432                # cap 67108864
max_concurrent_range_requests = 4
session_ttl_hours = 12
session_idle_timeout_seconds = 60

[cache]
memory_mib = 64
disk_enabled = true
disk_mib = 1024
allow_plaintext = false                       # NEVER default true; startup warning when true

[stremio]
addon_id = "org.mediavault.streambridge"

[nostr]                                       # v3.4: Nostr discovery fabric consumer side (§8.7.6)
enabled = true
root_relays = []                               # empty = the same defaults as §8.7.4
trusted_operator = ""                          # 64-hex x-only; empty = accept any signed shard index + warn
[[nostr.shard_relays_override]]                # repeatable; wins over the fetched shard index
shard = 0
relays = ["wss://…", "wss://…"]
shard_count = 16
max_parallel_relays = 8
read_timeout_seconds = 5
max_shard_index_age_secs = 2592000             # 30 days
```

## A.3 Shared rules
Unknown keys: startup ERROR with the offending key (typo detection). Every value documented; `config show` prints the effective (default-merged) config with secrets redacted.

## A.4 Optional enrichment (updated v3.2)
The AI portion of this hook is now fully specified and implemented as `[ai]` in A.1 (OpenRouter, §11.4) — still OFF unless explicitly configured, and not part of any acceptance gate. External-database enrichment (`tmdb.api_key`, provenance `external_database`) remains post-v1 optional and reserved.

---

# Appendix B — Database Schemas (SQLite, normative DDL)

## B.1 MediaVault (selected tables; full set in `mv-store` migrations)

```sql
CREATE TABLE identity (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  publisher_id TEXT NOT NULL,
  public_key BLOB NOT NULL,
  protected_seed BLOB NOT NULL,          -- encrypted seed per Section 7.2
  catalog_secret BLOB NOT NULL,         -- encrypted at rest with local key
  catalog_salt BLOB NOT NULL,
  created_at TEXT NOT NULL
);
CREATE TABLE channel (
  label TEXT PRIMARY KEY, kind TEXT NOT NULL,        -- storage | metadata
  invite_hash TEXT, tg_channel_id INTEGER, verified INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE title (
  title_id TEXT PRIMARY KEY, kind TEXT NOT NULL, primary_title TEXT NOT NULL,
  original_title TEXT, year INTEGER, end_year INTEGER, external_ids TEXT, -- JSON
  synopsis TEXT, genres TEXT, poster_url TEXT, background_url TEXT
);
CREATE TABLE release (
  release_id TEXT PRIMARY KEY, title_id TEXT NOT NULL REFERENCES title,
  label TEXT, original_filename TEXT, file_size INTEGER NOT NULL,
  file_sha256 TEXT NOT NULL, record_size INTEGER NOT NULL, record_count INTEGER NOT NULL,
  encrypted_size INTEGER NOT NULL, nonce_prefix BLOB NOT NULL,
  dek_envelope TEXT NOT NULL, video TEXT, audio_tracks TEXT, subtitle_tracks TEXT,
  provenance TEXT, status TEXT NOT NULL DEFAULT 'publishing',   -- publishing|active|withdrawn
  manifest_hash TEXT, published_at TEXT
);
CREATE TABLE upload_job (
  id INTEGER PRIMARY KEY, release_id TEXT NOT NULL, object_id TEXT NOT NULL,
  replica_index INTEGER NOT NULL, channel_label TEXT NOT NULL,
  state TEXT NOT NULL, file_id INTEGER, next_part INTEGER NOT NULL DEFAULT 0,
  part_acks BLOB, error TEXT, updated_at TEXT
);
-- + nostr_relay_state, setting, diagnostic_event, staged_object
```

## B.2 StreamBridge (selected tables)

```sql
CREATE TABLE publisher (
  publisher_id TEXT PRIMARY KEY, display_name TEXT,
  signing_public_key BLOB NOT NULL, mode TEXT NOT NULL,        -- open|restricted
  catalog_secret BLOB,                                          -- encrypted at rest (local key); null in restricted until imported
  catalog_salt BLOB, trust INTEGER NOT NULL, last_seq INTEGER, last_cursor INTEGER,
  status TEXT NOT NULL                                          -- ok|stale|unverified|error
);
CREATE TABLE catalog_entry (
  title_id TEXT NOT NULL, release_id TEXT NOT NULL, publisher_id TEXT NOT NULL,
  kind TEXT NOT NULL, primary_title TEXT NOT NULL, year INTEGER,
  external_ids TEXT, search_blob TEXT NOT NULL,
  resolution TEXT, codec TEXT, hdr TEXT, size INTEGER NOT NULL,
  audio_langs TEXT, subtitle_langs TEXT, season INTEGER, episode INTEGER,
  manifest_hash TEXT NOT NULL, status TEXT NOT NULL,
  PRIMARY KEY (publisher_id, release_id)
);
CREATE VIRTUAL TABLE catalog_fts USING fts5(
  search_blob, title, publisher,
  content='', contentless_delete=1
);                                            -- maintained by application code on upsert/delete
CREATE INDEX ce_title ON catalog_entry(title_id);
CREATE INDEX ce_filter_res ON catalog_entry(resolution, codec, hdr);
CREATE TABLE manifest_cache (
  manifest_hash TEXT PRIMARY KEY, release_id TEXT NOT NULL, verified INTEGER NOT NULL,
  fetched_at TEXT NOT NULL, envelope BLOB NOT NULL
);
CREATE TABLE channel_membership (
  publisher_id TEXT NOT NULL, invite_hash TEXT NOT NULL, label TEXT,
  tg_channel_id INTEGER, member INTEGER NOT NULL DEFAULT 0, last_error TEXT,
  PRIMARY KEY (publisher_id, invite_hash)
);
CREATE TABLE replica_health (location TEXT PRIMARY KEY, state TEXT, ewma_rtt_ms REAL,
  consecutive_failures INTEGER NOT NULL DEFAULT 0, opened_until TEXT);
-- + nostr_relay_state, bootstrap_cache, publisher_key_history, playback_session, setting, diagnostic_event
```

FTS maintenance is application-side (contentless): upsert = insert rowid-keyed entries; delete tombstones. Rebuild command: `streambridge cache reindex` (rebuilds FTS from `catalog_entry`).

---

## B.3 v3.2 tables (selected DDL additions)

```sql
-- MediaVault: AI enrichment cache (§11.4.4)
CREATE TABLE ai_cache (
  cache_key TEXT PRIMARY KEY,            -- hex(sha256(name ‖ folder ‖ model ‖ prompt_version ‖ hints))
  model TEXT NOT NULL,
  prompt_version INTEGER NOT NULL,
  response_json TEXT NOT NULL,           -- normalized mv.ai-meta document
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL
);

-- StreamBridge: directory scan state (§14.9), one row per directory channel
CREATE TABLE directory_state (
  channel_ref TEXT PRIMARY KEY,          -- normalized invite/id as configured
  last_cursor INTEGER NOT NULL DEFAULT 0,
  records_seen INTEGER NOT NULL DEFAULT 0,
  last_scan_at TEXT
);
```

# Appendix C — Telegram Constraint Cheat Sheet (verify against live appConfig)

| Constraint | Value / rule | Source |
|---|---|---|
| Upload part size | 512 KiB max; `part_size % 1024 == 0`; `524288 % part_size == 0`; constant per file; last part may be smaller | core.telegram.org/api/files |
| Upload method | `upload.saveBigFilePart` for > 10 MB; parts 0..max-1 | core.telegram.org/api/files |
| Max parts | `upload_max_fileparts_default` (4000 ⇒ 2000 MiB) / `upload_max_fileparts_premium` (8000 ⇒ 4000 MiB) via appConfig | core.telegram.org/api/files |
| Temp upload lifetime | minutes-to-hours; `FILE_PART_X_MISSING` → resend part | core.telegram.org/api/files |
| Download (`upload.getFile`, non-precise) | offset % 4096 == 0; limit % 4096 == 0; 1 MiB % limit == 0 ⇒ limit ∈ {256,512,1024} KiB; never straddle a 1 MiB boundary | core.telegram.org/method/upload.getFile |
| Download parallel caps | `small_queue_max_active_operations_count` (<20 MB) / `large_queue_max_active_operations_count` (≥20 MB) per DC | core.telegram.org/api/files |
| Flood | `FLOOD_WAIT_X` (wait X s); `FLOOD_PREMIUM_WAIT_X` (non-premium speed cap, after tens of GB) | core.telegram.org/api/files |
| File references | expire; refresh via `channels.getMessages`-class calls; per-message | core.telegram.org/api/file-references + /api/files |
| CDN | `upload.fileCdnRedirect` → `upload.getCdnFile` + AES-CTR + `upload.getCdnFileHashes` verification | core.telegram.org/api/cdn |
| Channel joins | ~500 channels+groups (1000 Premium); lazy join; housekeeping `channel leave` | limits.tginfo.me/en |

---

# Appendix D — Non-Functional and Operational Rules

- Both binaries MUST run on a machine with ≤ 512 MiB free RAM while streaming (bounded buffers).
- Startup < 2 s to serving-ready with a 100k-entry catalog (cold SQLite open + FTS warm check).
- No file handles or sockets leak across session close (test-asserted).
- Config changes require restart except: cache limits, log level (hot-reload allowed).
- Backwards data compatibility: SQLite migrations only ever ADD; never destructive without a backup copy at `data_dir/migrations-backup/`.

# Appendix E — References (all URLs verified December 2026)

1. Telegram files API: https://core.telegram.org/api/files
2. upload.getFile: https://core.telegram.org/method/upload.getFile
3. upload.saveBigFilePart: https://core.telegram.org/method/upload.saveBigFilePart
4. Telegram CDN: https://core.telegram.org/api/cdn
5. File references: https://core.telegram.org/api/file-references
6. appConfig limits context: https://core.telegram.org/api/config
7. Stremio Add-on Protocol: https://github.com/Stremio/stremio-addon-sdk/blob/master/docs/protocol.md
8. Stremio addon guide (basics): https://github.com/Stremio/stremio-addon-guide/blob/master/docs/basics.md
9. Stremio manifest reference: https://stremio.github.io/stremio-addon-sdk/api/responses/manifest.html
10. Telegram limits overview (secondary source): https://limits.tginfo.me/en
11. grammers (Rust MTProto): https://github.com/Lonami/grammers and https://docs.rs/grammers-client

---

**Final reminder to the implementer:** treat this document as the contract. Build M0→M8 in order, keep every gate green, write BLOCKERS.md instead of improvising around a frozen decision, and do not declare success for anything you did not test. The deliverable is two working binaries and a real Stremio playback with seeking of a real published file.
