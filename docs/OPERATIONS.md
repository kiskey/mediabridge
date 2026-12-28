# OPERATIONS

## Publisher runbook (mediavault)
1. `mediavault init --data-dir ~/mv-data`
2. `mediavault identity create` — prints publisher_id/fingerprint.
3. Configure `telegram.api_id`/`api_hash` (my.telegram.org) in `<data-dir>/config.toml`.
4. Build with `--features live-telegram`; `mediavault telegram login` (interactive: phone → code → 2FA).
5. `mediavault channel add --invite "t.me/+<hash>"` for each PRIVATE storage channel (public channels rejected, D5); mark the metadata channel first; then `mediavault channel verify <label>`.
6. `mediavault channel set-policy --policy spread --replicas 2`.
7. (optional) Nostr discovery fabric: `[nostr]` defaults already point at public relays; private deployments set `relay_pool`/`root_relays` (SRD v3.4 §8.7).
8. `mediavault add <file> --publish --yes` — encrypts, packs, uploads with replicas, verifies first/last parts, publishes signed manifest + catalog to the metadata channel.
9. `mediavault nostr publish` — signed bootstrap to shard + root relays (also automatic after every publish).
10. `mediavault doctor` — KATs, channels, nostr relays, disk.

## Consumer runbook (streambridge)
1. `streambridge init`
2. Configure telegram credentials; build with `--features live-telegram`; login.
3. `streambridge nostr discover` — one fabric discovery cycle (shard index → parallel shard scan).
4. `streambridge publisher import <file>` (manual, always available).
5. `streambridge serve` → install `http://127.0.0.1:9750/stremio/manifest.json` in Stremio.
6. `streambridge stremio test` — endpoint + CORS self-check.

## Live checklist (BLOCKER-2; run with real credentials and record results in IMPLEMENTATION_NOTES.md)
- [ ] login + 2FA
- [ ] publish a ~2 GB MKV with 2 replicas across 2 private channels
- [ ] full-download SHA-256 == original
- [ ] seek to head/tail/middle in real Stremio desktop; pause/resume
- [ ] replica failover mid-stream (disable one channel)
- [ ] memory bounded (<150 MiB) throughout
- [ ] flood-wait recovery (governor logs, no stalls)
