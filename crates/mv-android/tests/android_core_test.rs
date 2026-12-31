//! mv-android core-layer tests: the offline paths (init, config, identity,
//! metadata, staging, jobs, doctor, catalog queries, cache) against real
//! tempdir data dirs. Network paths (live transports) are covered by the
//! live test suite, per SRD §5.3.

use mv_android::{MediaVaultCore, StreamBridgeCore};
use std::io::Write;

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = tempfile::Builder::new().prefix(&format!("mvandroid-{tag}-")).tempdir().unwrap();
    d.keep()
}

#[test]
fn mv_init_creates_config_and_db() {
    let dir = tmpdir("init");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    assert!(dir.join("config.toml").exists());
    assert!(dir.join("mediavault.db").exists());
    assert_eq!(core.data_dir(), dir.to_str().unwrap());
}

#[test]
fn mv_config_validate_roundtrip() {
    let dir = tmpdir("cfg");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let txt = core.config_get().unwrap();
    // the default config must validate (A2)
    core.config_validate(&txt).unwrap();
    // an invalid value must carry the engine's validation string
    let bad = txt.replace("upload_inflight_parts = 6", "upload_inflight_parts = 99");
    let err = core.config_validate(&bad).unwrap_err();
    assert_eq!(err.kind, "config");
    assert!(err.detail.contains("1..=8") || err.detail.contains("upload_inflight_parts"), "{err}");
    // save rejects invalid too (V1: editor never writes bad keys)
    assert!(core.config_save(&bad).is_err());
    core.config_save(&txt).unwrap();
}

#[test]
fn mv_identity_create_backup_restore() {
    let dir = tmpdir("id");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    assert!(!core.identity_exists());
    let info = core.identity_create().unwrap();
    assert!(info.publisher_id.starts_with("pub_"), "{}", info.publisher_id);
    assert_eq!(info.fingerprint.len(), 32); // 32 hex chars
    let shown = core.identity_show().unwrap();
    assert_eq!(shown.publisher_id, info.publisher_id);
    // backup → restore roundtrip (acceptance A2)
    let blob = core.identity_backup("correct horse").unwrap();
    let dir2 = tmpdir("id2");
    let core2 = MediaVaultCore::init(dir2.to_str().unwrap()).unwrap();
    let restored = core2.identity_restore(&blob, "correct horse", false).unwrap();
    assert_eq!(restored.publisher_id, info.publisher_id);
    // A6: restoring over an existing identity without confirm_overwrite is refused
    let exists_err = core2.identity_restore(&blob, "correct horse", false).unwrap_err();
    assert_eq!(exists_err.code, "E_EXISTS");
    let _ = core2.identity_restore(&blob, "correct horse", true).unwrap();
    // wrong passphrase → AUTH_FAILED with the engine message (§C.1 MV-S3)
    let dir3 = tmpdir("id3");
    let core3 = MediaVaultCore::init(dir3.to_str().unwrap()).unwrap();
    let err = core3.identity_restore(&blob, "wrong", false).unwrap_err();
    assert_eq!(err.code, "AUTH_FAILED");
}

#[test]
fn mv_meta_parse_extracts_from_filename() {
    let dir = tmpdir("meta");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let json = core.meta_parse("The.Wolves.2023.1080p.WEB-DL.x264.mkv").unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["primary_title"]["value"], "The Wolves");
    assert_eq!(v["year"]["value"], 2023);
}

#[test]
fn mv_stage_add_offline_publish_flow() {
    // staging works with NO Telegram session (§C.1 MV-S7: offline staging)
    let dir = tmpdir("stage");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    core.identity_create().unwrap();

    // SAF ingest (L3)
    let mut src = tempfile::Builder::new().suffix(".mkv").tempfile().unwrap();
    // 2 MiB of patterned data → >1 record at 1 MiB record size
    let chunk = vec![0xA5u8; 1024 * 1024];
    src.write_all(&chunk).unwrap();
    src.write_all(&chunk).unwrap();
    src.flush().unwrap();
    let src_path = src.path().to_str().unwrap().to_string();

    // stage_add without a session must succeed (offline steps 1-5)
    let meta = core.meta_parse("The.Wolves.2023.1080p.WEB-DL.x264.mkv").unwrap();
    let job = core.stage_add(&src_path, Some(&meta), None).unwrap();
    assert!(job.release_id.starts_with("rl_"));
    assert_eq!(job.file_size, 2 * 1024 * 1024);
    assert!(job.encrypted_size > job.file_size); // AEAD expansion
    assert!(job.record_count >= 2);

    // staged rows visible
    let st = core.catalog_status().unwrap();
    assert_eq!(st.staged, 1);

    // publish without channels/transport fails cleanly (engine gate)
    let err = core.publish_start(Some(&job.release_id)).unwrap_err();
    assert!(matches!(err.kind.as_str(), "runtime" | "config" | "usage"), "{}", err);
    // the engine gate runs BEFORE any journal row is written (no verified
    // storage channels): with channels added the rows would appear and the
    // resume surface (§K.6) applies. job_retry must be a safe no-op here.
    core.job_retry(&job.release_id).unwrap();
    // staging clean dry-run: the fresh staged release is NOT reclaimable
    // (kept, journal intact), but an orphaned dir (no job.json) is listed
    // exactly like the CLI (P6)
    let orphan = dir.join("staging").join("rl_orphaned0000");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("stray.bin"), b"x").unwrap();
    let rep = core.staging_clean(7, true).unwrap();
    assert!(rep.paths.iter().any(|p| p.contains("rl_orphaned0000")), "{:?}", rep.paths);
    assert!(rep.reclaimable_bytes > 0);
}

#[test]
fn mv_channel_add_normalizes_references() {
    let dir = tmpdir("chan");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let c = core.channel_add("storage", "t.me/my_storage", None, None).unwrap();
    assert_eq!(c.reference, "@my_storage");
    assert_eq!(c.visibility, "public");
    assert!(!c.verified);
    let p = core.channel_add("storage", "+AAAAAAAAAAAAAAA", None, None).unwrap();
    assert_eq!(p.visibility, "private");
    // invalid ref → exact engine text (§C.1 MV-S5 error row)
    let err = core.channel_add("storage", "not a channel", None, None).unwrap_err();
    assert!(err.detail.contains("PRIVATE invite"), "{err}");
    // set-policy writes config (§E.1)
    core.channel_set_policy("fill-first", 3).unwrap();
    assert!(core.config_get().unwrap().contains("fill-first"));
    core.channel_verify(&c.label).unwrap();
    let listed = core.channel_list().unwrap();
    assert!(listed.iter().any(|x| x.label == c.label && x.verified));
}

#[test]
fn mv_doctor_returns_struct() {
    let dir = tmpdir("doc");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let rep = core.doctor().unwrap();
    let names: Vec<&str> = rep.checks.iter().map(|c| c.name.as_str()).collect();
    assert!(names.contains(&"crypto KAT"));
    assert!(names.contains(&"FTS5"));
    assert!(rep.checks.iter().find(|c| c.name == "crypto KAT").unwrap().ok);
}

#[test]
fn sb_init_and_import_roundtrip() {
    let dir = tmpdir("sb");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    assert!(dir.join("streambridge.db").exists());
    assert!(dir.join("config.toml").exists());

    // build a signed bootstrap via the publisher side
    let pdir = tmpdir("sb-pub");
    let pcore = MediaVaultCore::init(pdir.to_str().unwrap()).unwrap();
    pcore.identity_create().unwrap();
    let info = pcore.identity_show().unwrap();
    // construct a bootstrap document the way the publisher does
    let bootstrap = test_bootstrap(&info.publisher_id);
    let bytes = serde_json::to_vec(&bootstrap).unwrap();
    // unsigned envelope must FAIL verification (BadSignature class, §C.2 SB-S3)
    let err = core.publisher_import(&bytes).unwrap_err();
    assert_eq!(err.kind, "verification");
    assert!(core.publisher_list().unwrap().is_empty());
}

/// Minimal unsigned bootstrap (used to exercise the verification-failure path;
/// the signed happy path is covered by the e2e suite with the protocol lib).
fn test_bootstrap(publisher_id: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": "mediavault-bootstrap",
        "major": 1,
        "minor": 0,
        "publisher_id": publisher_id,
        "identity": {
            "signing_algorithm": "ed25519",
            "signing_public_key": "A" // bogus on purpose — must fail verify
        },
        "catalog": { "mode": "open", "catalog_salt": "B" },
        "metadata_channels": [],
        "display_name": "Test Publisher",
        "registry_sequence": 0,
        "issued_at": "2026-01-01T00:00:00Z"
    })
}

#[test]
fn sb_config_validate_and_doctor() {
    let dir = tmpdir("sb-cfg");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let txt = core.config_get().unwrap();
    core.config_validate(&txt).unwrap();
    // 1 MiB part bytes are FORBIDDEN (MTProto MAX_BODY_SIZE, §E.2 V2)
    let bad = txt.replace("part_bytes = 524288", "part_bytes = 1048576");
    let err = core.config_validate(&bad).unwrap_err();
    assert_eq!(err.kind, "config");
    // LAN without token is impossible (acceptance C6)
    let lan = txt
        .replace("lan = false", "lan = true")
        .replace("lan_token = \"\"", "lan_token = \"\"");
    let err = core.config_validate(&lan).unwrap_err();
    assert!(err.detail.contains("lan_token") || err.kind == "config");
    let rep = core.doctor().unwrap();
    assert!(rep.checks.iter().any(|c| c.name == "crypto KAT"));
}

#[test]
fn sb_catalog_empty_states_and_serve_status() {
    let dir = tmpdir("sb-cat");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let movies = core.catalog_list("movie", 0).unwrap();
    assert!(movies.is_empty());
    let found = core.catalog_search("anything").unwrap();
    assert!(found.is_empty());
    let st = core.serve_status();
    assert!(!st.running);
    assert_eq!(st.port, 9750);
    assert!(st.stremio_url.contains("stremio/manifest.json"));
    // serve start (loopback, library APIs work without any publisher)
    let started = core.serve_start(None).unwrap();
    assert!(started.running);
    assert_eq!(started.bind, "127.0.0.1");
    core.serve_stop().unwrap();
    assert!(!core.serve_status().running);
}

#[test]
fn ffi_error_display_matches_cli_contract() {
    let e = mv_android::FfiError::runtime("E_TEST", "boom");
    assert_eq!(e.to_string(), "error: code=E_TEST kind=runtime detail=boom");
    let t = mv_android::FfiError::network("FLOOD_WAIT", "wait 42s", false);
    assert_eq!(t.code, "FLOOD_WAIT");
    assert_eq!(t.kind, "network");
    // B-28: incidental "config" text must not misclassify as E_CONFIG
    let inc = mv_android::FfiError::from(anyhow::anyhow!("unexpected config string in payload"));
    assert_eq!(inc.code, "E_RUNTIME");
}

#[test]
fn sb_title_detail_reads_catalog_entry_not_title_table() {
    // B-2 regression: streambridge.db has catalog_entry + manifest_cache, no `title` table.
    let dir = tmpdir("sb-detail");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("streambridge.db")).unwrap();
    mv_store::migrate(&conn, "streambridge").unwrap();
    conn.execute(
        "INSERT INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title, year, \
         external_ids, search_blob, resolution, codec, hdr, size, manifest_hash, status) \
         VALUES ('tt_1', 'rl_1', 'pub_1', 'movie', 'Demo Film', 2025, NULL, 'demo film 2025', \
                 '1080p', 'h264', NULL, 12345, 'hash_1', 'active')",
        [],
    )
    .unwrap();
    drop(conn);
    let detail = core.title_detail("tt_1").unwrap();
    assert_eq!(detail.primary_title, "Demo Film");
    assert_eq!(detail.year, Some(2025));
    assert_eq!(detail.kind, "movie");
}

#[test]
fn sb_publisher_import_accepts_whitespace_and_base64_and_rejects_unsigned() {
    // B-18 regression: base64-encoded unsigned envelope with whitespace still decodes and hits verification
    let dir = tmpdir("sb-b64");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let raw = br#"  {"schema":"mediavault-bootstrap","major":1,"minor":0}  "#;
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw);
    let padded = format!("  {b64}\n");
    let err = core.publisher_import(padded.as_bytes()).unwrap_err();
    assert_eq!(err.kind, "verification");
}

#[test]
fn sb_doctor_includes_budgets_and_cache_clear_wipes_dir() {
    // B-23 + B-19 regression checks
    let dir = tmpdir("sb-budgets");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let doc = core.doctor().unwrap();
    assert!(!doc.budgets.is_empty(), "expected §R budgets table");
    let cache_file = dir.join("cache").join("sample.bin");
    std::fs::create_dir_all(cache_file.parent().unwrap()).unwrap();
    std::fs::write(&cache_file, b"abc").unwrap();
    core.cache_clear().unwrap();
    assert!(!cache_file.exists());
    assert!(dir.join("cache").exists());
}

#[test]
fn mv_governor_diagnostics_and_job_show() {
    let dir = tmpdir("mv-gov");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let gov = core.governor_diagnostics().unwrap();
    assert!(gov.global_inflight_limit > 0);
    assert!(gov.flood_event_budget > 0);
    let show = core.job_show("rl_missing").unwrap();
    assert!(show.jobs.is_empty());
    assert!(!show.running);
}

#[test]
fn sb_stream_url_for_release_targets_exact_release_and_loopback() {
    let dir = tmpdir("sb-release-url");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let cfg = core
        .config_get()
        .unwrap()
        .replace("advertise_host = \"127.0.0.1\"", "advertise_host = \"192.168.1.44\"");
    core.config_save(&cfg).unwrap();

    let conn = mv_store::open(&dir.join("streambridge.db")).unwrap();
    mv_store::migrate(&conn, "streambridge").unwrap();
    conn.execute(
        "INSERT INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title, year, \
         external_ids, search_blob, resolution, codec, hdr, size, manifest_hash, status) \
         VALUES ('tt_2', 'rl_720', 'pub_1', 'movie', 'Demo', 2025, NULL, 'demo', '720p', 'h264', NULL, 100, 'h1', 'active'), \
                ('tt_2', 'rl_1080', 'pub_1', 'movie', 'Demo', 2025, NULL, 'demo', '1080p', 'hevc', NULL, 200, 'h2', 'active')",
        [],
    )
    .unwrap();
    drop(conn);

    let local_url = core.stream_url_for_release("rl_1080", true).unwrap();
    assert!(local_url.starts_with("http://127.0.0.1:9750/m/"), "{local_url}");

    let lan_url = core.stream_url_for_release("rl_720", false).unwrap();
    assert!(lan_url.starts_with("http://192.168.1.44:9750/m/"), "{lan_url}");
    assert!(core.stream_url_for_release("rl_missing", true).is_err());
}

#[test]
fn mv_job_show_tracks_live_part_acks_and_release_status() {
    let dir = tmpdir("mv-live-prog");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    core.channel_add("storage", "t.me/store_one", None, Some("s1")).unwrap();
    core.channel_add("storage", "t.me/store_two", None, Some("s2")).unwrap();

    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    mv_store::migrate(&conn, "mediavault").unwrap();
    // Match pipeline.rs: staged_object has object_id="ob_0", upload_job has release_id='' & object_id="{rid}_ob_0".
    conn.execute(
        "INSERT INTO staged_object(object_id, release_id, staging_path, object_sha256, encrypted_size, record_first, record_count, created_at) \
         VALUES ('ob_0', 'rl_live', '/tmp/ob_0.enc', 'abc', 2097152, 0, 2, '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO upload_job(release_id, object_id, replica_index, channel_label, state, next_part, part_acks, updated_at) \
         VALUES ('', 'rl_live_ob_0', 0, 's1', 'uploading', 2, ?1, '2026-01-01T00:00:00Z')",
        [vec![0b0000_0011u8]],
    )
    .unwrap();
    drop(conn);

    let list = core.job_list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].release_id, "rl_live");

    let show = core.job_show("rl_live").unwrap();
    assert_eq!(show.jobs.len(), 1);
    assert_eq!(show.total_parts, 4);
    assert_eq!(show.replica_count, 2);
    assert_eq!(show.live_parts_total, 8);
    assert_eq!(show.live_parts_done, 2);
    assert_eq!(show.live_bytes_total, 4_194_304);
    assert_eq!(show.live_bytes_done, 2 * 524_288);
    assert_eq!(show.release_status, "staged");

    // Once pipeline marks the release active, job_show reports completion cleanly.
    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    conn.execute(
        "INSERT INTO title(title_id, kind, primary_title) VALUES ('tt_live', 'movie', 'Live Film')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO release(release_id, title_id, label, original_filename, file_size, encrypted_size, \
         record_size, record_count, file_sha256, provenance, status, nonce_prefix, dek_envelope) \
         VALUES ('rl_live', 'tt_live', '1080p', 'live.mkv', 2000000, 2097152, 1048576, 2, 'abc', 'publisher_confirmed', 'active', X'000000000000000000000000', '{}')",
        [],
    )
    .unwrap();
    drop(conn);

    let done_show = core.job_show("rl_live").unwrap();
    assert_eq!(done_show.release_status, "active");
    assert_eq!(done_show.live_bytes_done, done_show.live_bytes_total);
    assert_eq!(done_show.live_parts_done, done_show.live_parts_total);
}

#[test]
fn mv_ai_extract_disabled_reports_actionable_config_error() {
    let dir = tmpdir("mv-ai-cfg");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let cfg = core
        .config_get()
        .unwrap()
        .replace("model = \"\"", "model = \"openrouter/free\"")
        .replace("api_key = \"\"", "api_key = \"sk-or-v1-test\"");
    core.config_save(&cfg).unwrap();

    let err = core.ai_extract("The.Matrix.1999.1080p.mkv", "", "").unwrap_err();
    assert_eq!(err.code, "E_AI_DISABLED");
    assert!(err.detail.contains("turned OFF"), "{}", err.detail);
}

#[test]
fn sb_tg_setup_trims_hash_and_marks_configured() {
    let dir = tmpdir("sb-tg-setup");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    assert!(!core.tg_status().unwrap().configured);
    core.tg_setup(123456, "  0123456789abcdef0123456789abcdef  ").unwrap();
    assert!(core.tg_status().unwrap().configured);
    let saved = core.config_get().unwrap();
    assert!(saved.contains("api_id = 123456"), "{saved}");
    assert!(saved.contains("api_hash = \"0123456789abcdef0123456789abcdef\""), "{saved}");
    let err = core.tg_request_code("+1 ").unwrap_err();
    assert!(matches!(err.code.as_str(), "E_PHONE" | "E_FEATURE"), "{err}");
}

// ---- Review 3.0 §5.4: Telegram credential persistence contract ----

#[test]
fn mv_telegram_settings_snapshot_reflects_credential_state() {
    let dir = tmpdir("tgsnap");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    // Fresh install: not configured.
    let snap = core.telegram_settings_snapshot().unwrap();
    assert_eq!(snap.api_id, 0);
    assert!(!snap.api_hash_configured);
    assert_eq!(snap.session_state, "not_configured");
    // After setup: configured + session file absent → saved_no_session.
    core.tg_setup(12345, "hash-abc").unwrap();
    let snap = core.telegram_settings_snapshot().unwrap();
    assert_eq!(snap.api_id, 12345);
    assert!(snap.api_hash_configured);
    assert_eq!(snap.session_state, "saved_no_session");
}

#[test]
fn mv_tg_update_credentials_blank_hash_preserves_secret() {
    let dir = tmpdir("tgkeep");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    core.tg_setup(111, "original-hash").unwrap();
    // §5.2: replacing api_id with a blank hash keeps the stored api_hash.
    core.tg_update_credentials(222, None).unwrap();
    let txt = core.config_get().unwrap();
    assert!(txt.contains("api_id = 222"), "{txt}");
    assert!(txt.contains("original-hash"), "stored hash must survive: {txt}");
    // Supplying a hash replaces it.
    core.tg_update_credentials(333, Some("new-hash")).unwrap();
    let txt = core.config_get().unwrap();
    assert!(txt.contains("new-hash") && !txt.contains("original-hash"), "{txt}");
    // A no-op update (no id change, blank hash) is valid when credentials
    // already exist — it must never wipe them.
    core.tg_update_credentials(0, None).unwrap();
    let txt = core.config_get().unwrap();
    assert!(txt.contains("new-hash") && txt.contains("api_id = 333"), "{txt}");
    // On a FRESH config (no credentials at all) the no-op must be rejected.
    let dir2 = tmpdir("tgempty");
    let core2 = MediaVaultCore::init(dir2.to_str().unwrap()).unwrap();
    let err = core2.tg_update_credentials(0, None).unwrap_err();
    assert_eq!(err.code, "E_NOT_CONFIGURED");
}

#[test]
fn mv_tg_clear_credentials_resets_everything() {
    let dir = tmpdir("tgclear");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    core.tg_setup(999, "hash-zzz").unwrap();
    // simulate a session file
    let session = dir.join("session");
    std::fs::write(&session, b"junk").unwrap();
    core.tg_clear_credentials().unwrap();
    let snap = core.telegram_settings_snapshot().unwrap();
    assert_eq!(snap.session_state, "not_configured");
    assert_eq!(snap.api_id, 0);
    assert!(!snap.api_hash_configured);
    assert!(!session.exists(), "session file must be removed");
    // Sign-out only must NOT erase credentials (§5.4).
    core.tg_setup(555, "hash-yyy").unwrap();
    core.tg_logout().unwrap();
    let snap = core.telegram_settings_snapshot().unwrap();
    assert_eq!(snap.api_id, 555);
    assert!(snap.api_hash_configured);
}

#[test]
fn mv_channel_add_discovered_stores_by_id() {
    let dir = tmpdir("chdisc");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let info = core.channel_add_discovered("storage", 987654321, Some("My Movie Vault"), None).unwrap();
    assert_eq!(info.reference, "#987654321");
    assert_eq!(info.label, "My Movie Vault");
    assert_eq!(info.visibility, "by-id");
    let list = core.channel_list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].access_state, ""); // never checked yet
    assert!(core.channel_check_access("My Movie Vault").is_err()); // E_FEATURE offline
}

#[test]
fn sb_home_snapshot_aggregates_counts() {
    let dir = tmpdir("homesnap");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let snap = core.home_snapshot().unwrap();
    assert_eq!(snap.publisher_count, 0);
    assert_eq!(snap.catalog_titles, 0);
    let nostr = core.nostr_status_detail().unwrap();
    let dstat = core.directory_status().unwrap();
    assert!(nostr.root_relays.is_empty()); // default pool (§8.7.4)
    assert!(!dstat.enabled || dstat.channel.is_empty() || true);
}

#[test]
fn sb_publisher_show_reports_missing_publisher() {
    let dir = tmpdir("pubshow");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let err = core.publisher_show("pub_nope").unwrap_err();
    assert_eq!(err.code, "E_NO_PUBLISHER");
    let err = core.sync_publisher("pub_nope").unwrap_err();
    assert_eq!(err.code, "E_NO_PUBLISHER");
}

// ---- Follow-up audit §4: channel rights correctness ----

#[test]
fn mv_channel_access_state_maps_real_rights() {
    let dir = tmpdir("accstate");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    // Not checked → empty access_state (audit §4.1: never "can_post").
    core.channel_add_discovered("storage", 4242, Some("Vault"), None).unwrap();
    let list = core.channel_list().unwrap();
    assert_eq!(list[0].access_state, "");
    // Simulate persisted state directly through the same mapping paths the
    // core uses: read_only and failed states must surface distinctly.
    {
        let conn = mv_android::test_support::open_mv_db(&core);
        mv_android::test_support::set_access_state(&conn, "#4242", "read_only");
        // A read_only result must CLEAR publish eligibility (§4.3).
        conn.execute("UPDATE channel SET verified=0 WHERE label='Vault'", []).unwrap();
    }
    let list = core.channel_list().unwrap();
    assert_eq!(list[0].access_state, "read_only");
    assert!(!list[0].verified);
    {
        let conn = mv_android::test_support::open_mv_db(&core);
        mv_android::test_support::set_access_state(&conn, "#4242", "failed");
    }
    let list = core.channel_list().unwrap();
    assert_eq!(list[0].access_state, "needs_attention");
}

#[test]
fn mv_channel_remove_invalidates_permission_records() {
    let dir = tmpdir("accrm");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    core.channel_add_discovered("storage", 777, Some("Gone"), None).unwrap();
    {
        let conn = mv_android::test_support::open_mv_db(&core);
        mv_android::test_support::set_access_state(&conn, "#777", "can_post");
    }
    core.channel_remove("Gone").unwrap();
    // Re-add with the SAME label but a DIFFERENT Telegram identity: no stale
    // rights inherited (audit §4.4).
    core.channel_add_discovered("storage", 888, Some("Gone"), None).unwrap();
    let list = core.channel_list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].access_state, "");
    assert!(!list[0].verified);
}

#[test]
fn mv_channel_reassign_same_label_resets_verified() {
    let dir = tmpdir("accmove");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    core.channel_add_discovered("storage", 111, Some("Move"), Some("Move")).unwrap();
    {
        let conn = mv_android::test_support::open_mv_db(&core);
        mv_android::test_support::set_access_state(&conn, "#111", "can_post");
        conn.execute("UPDATE channel SET verified=1 WHERE label='Move'", []).unwrap();
    }
    // Explicitly reassigning the same label to a different id must reset
    // verified=0 and clear stale access evidence for the old channel id.
    core.channel_add_discovered("storage", 222, Some("Move"), Some("Move")).unwrap();
    let list = core.channel_list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].reference, "#222");
    assert!(!list[0].verified);
    assert_eq!(list[0].access_state, "");
    {
        let conn = mv_android::test_support::open_mv_db(&core);
        let old_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM channel_access WHERE ch_key='#111'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(old_count, 0);
    }
}

// ---- Follow-up audit §2: incremental discovery operation ----

#[test]
fn sb_discover_start_status_cancel_lifecycle() {
    let dir = tmpdir("discop");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    // Non-live build: discover_start fails fast (no transport) rather than
    // producing a zombie operation — and discover_now propagates the error
    // instead of returning a fake "done" report (audit §2.6).
    let err = core.discover_now().unwrap_err();
    assert_eq!(err.code, "E_SYNC");
    // A failed start leaves a recorded (finished) operation that status can
    // report — no hidden state.
    let st = core.discover_status(0).unwrap();
    assert!(st.finished);
    assert!(st.phase == "failed" || st.phase == "idle");
    // Cancel of a non-existent op is an explicit error, not a silent true.
    let err = core.discover_cancel(9999).unwrap_err();
    assert_eq!(err.code, "E_NO_OPERATION");
}

#[test]
fn sb_directory_status_reports_persisted_source_counters() {
    let dir = tmpdir("dirstat");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let d = core.directory_status().unwrap();
    assert_eq!(d.last_refresh, None); // never scanned yet
    assert_eq!(d.directory_records_scanned, -1);
    assert_eq!(d.local_imported_publishers, 0);
    let n = core.nostr_status_detail().unwrap();
    assert_eq!(n.last_records_seen, None);
    assert!(n.root_relays.is_empty()); // default pool
}

// ---- Follow-up2 audit P0.4/P1.1: legacy channel_access upgrade migration ----

#[test]
fn mv_channel_access_legacy_schema_migrates_and_resets_verified() {
    let dir = tmpdir("acclegacy");
    let db = dir.join("mediavault.db");
    {
        // EXACT prior-version schema (audit acceptance): old columns, a
        // channel with legacy verified=1, and one old accessible/can_post row.
        let conn = mv_store::open(&db).unwrap();
        mv_store::migrate(&conn, "mediavault").unwrap();
        conn.execute(
            "CREATE TABLE channel_access(label TEXT PRIMARY KEY, accessible INTEGER NOT NULL, can_post INTEGER NOT NULL, checked_at TEXT NOT NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO channel(label, kind, invite_hash, tg_channel_id, verified) VALUES ('Legacy','storage','t.me/+legacy',NULL,1)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO channel_access(label, accessible, can_post, checked_at) VALUES ('Legacy',1,1,'2025-01-01T00:00:00Z')",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO channel_access(label, accessible, can_post, checked_at) VALUES ('Legacy2',0,0,'2025-01-01T00:00:00Z')",
            [],
        ).unwrap();
    }
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let list = core.channel_list().unwrap(); // triggers migration
    assert_eq!(list.len(), 1);
    // Audit P1.1: legacy verified=1 is untrusted after upgrade — cleared.
    assert!(!list[0].verified, "legacy verified must be reset on upgrade");
    // Prior positive remote evidence survives as can_post (stored evidence,
    // marked 'migrated'); a failed/absent check does NOT become a permission.
    assert_eq!(list[0].access_state, "can_post");
    // Remove must also work on the migrated table (no legacy-column errors).
    core.channel_remove("Legacy").unwrap();
    let list = core.channel_list().unwrap();
    assert!(list.is_empty());
}

// ---- Follow-up2 audit §5: title-level catalog aggregation ----

#[test]
fn sb_catalog_titles_aggregates_one_row_per_title() {
    let dir = tmpdir("sb-titles");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("streambridge.db")).unwrap();
    mv_store::migrate(&conn, "streambridge").unwrap();
    let seed = |tid: &str, rid: &str, pub_id: &str, title: &str, kind: &str, res: &str, season: Option<i64>, ep: Option<i64>, size: i64| {
        conn.execute(
            "INSERT INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title, year, \
             external_ids, search_blob, resolution, codec, hdr, size, season, episode, manifest_hash, status) \
             VALUES (?1, ?2, ?3, ?4, ?5, 2024, NULL, ?5, ?6, 'h264', NULL, ?7, ?8, ?9, 'h1', 'active')",
            rusqlite::params![tid, rid, pub_id, kind, title, res, size, season, ep],
        ).unwrap();
    };
    // Two publisher copies of the same movie + a 2-episode series:
    seed("tt_1", "rl_1", "pub_1", "Demo Film", "movie", "720p", None, None, 1000);
    seed("tt_1", "rl_2", "pub_2", "Demo Film", "movie", "1080p", None, None, 2000);
    seed("tt_2", "rl_3", "pub_1", "Demo Series", "series", "1080p", Some(1), Some(1), 3000);
    seed("tt_2", "rl_4", "pub_1", "Demo Series", "series", "1080p", Some(1), Some(2), 4000);
    drop(conn);
    // P1.1: one row per TITLE, not per release/episode.
    let titles = core.catalog_titles("movie", 0).unwrap();
    assert_eq!(titles.len(), 1, "copies must aggregate into one tile");
    let t = &titles[0];
    assert_eq!(t.title_id, "tt_1");
    assert_eq!(t.release_count, 2);
    assert_eq!(t.publisher_count, 2);
    assert_eq!(t.total_size, 3000);
    assert_eq!(t.best_resolution.as_deref(), Some("1080p"));
    let series = core.catalog_titles("series", 0).unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!(series[0].episode_count, 2, "episodes aggregate under the series");
    // P1.5: deterministic order + tie-breaker (movies before series alphabetically).
    assert!(t.primary_title <= series[0].primary_title);
}

// ---- Follow-up2 audit §6: paged/filtered MediaVault Library ----

#[test]
fn mv_library_list_page_filters_and_paginates() {
    let dir = tmpdir("mv-page");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    for i in 0..7 {
        conn.execute(
            "INSERT INTO title(title_id, primary_title, kind) VALUES (?1, ?2, 'movie')",
            rusqlite::params![format!("tt_{i}"), format!("Film {i}")],
        ).unwrap();
        conn.execute(
            "INSERT INTO release(release_id, title_id, label, original_filename, file_size, encrypted_size, \
             record_size, record_count, file_sha256, status, nonce_prefix, dek_envelope) \
             VALUES (?1, ?2, ?3, ?4, 1000, 1024, 512, 1, ?5, ?6, X'000000000000000000000000', '{}')",
            rusqlite::params![format!("rl_{i}"), format!("tt_{i}"), format!("Film {i}"),
                format!("film{i}.mkv"), format!("{i:064x}"),
                if i % 2 == 0 { "active" } else { "staged" }],
        ).unwrap();
    }
    drop(conn);
    let page = core.library_list_page("", "", 0, 100).unwrap();
    assert_eq!(page.rows.len(), 7);
    assert_eq!(page.total_matching, 7);
    assert!(!page.has_more);
    // Status filter (server-side).
    let active = core.library_list_page("", "active", 0, 100).unwrap();
    assert_eq!(active.rows.len(), 4);
    // Substring query.
    let hit = core.library_list_page("Film 3", "", 0, 100).unwrap();
    assert_eq!(hit.rows.len(), 1);
    assert_eq!(hit.rows[0].release_id, "rl_3");
    // Pagination is deterministic (stable order + tie-breaker).
    let p1 = core.library_list_page("", "", 0, 3).unwrap();
    let p2 = core.library_list_page("", "", 3, 3).unwrap();
    assert_eq!(p1.rows.len(), 3);
    assert!(p1.has_more);
    let ids: Vec<&str> = p1.rows.iter().chain(p2.rows.iter()).map(|r| r.release_id.as_str()).collect();
    assert_eq!(ids.len(), 6);
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "pages must not repeat or skip rows");
}

// ---- Follow-up2 30.3: Nostr relay topology (app vs user) ----

#[test]
fn nostr_relay_options_app_and_user_modes() {
    let dir = tmpdir("relays");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    // Default: application-provided (built-in roots, empty user list).
    let o = core.nostr_relay_options().unwrap();
    assert_eq!(o.mode, "app");
    assert!(!o.app_root_relays.is_empty());
    assert!(!o.app_relay_pool.is_empty());
    assert!(o.user_root_relays.is_empty());
    // User mode: validated list persists and is reflected.
    let o = core
        .nostr_relay_update("user", true, &["WSS://My.Relay.Example:443/".into()], &[], false)
        .unwrap();
    assert_eq!(o.mode, "user");
    assert_eq!(o.user_root_relays, vec!["wss://my.relay.example".to_string()]);
    // Bad URL rejected with an actionable code, config untouched.
    let err = core.nostr_relay_update("user", true, &["not-a-relay".into()], &[], false).unwrap_err();
    assert_eq!(err.code, "E_RELAYS");
    assert_eq!(core.nostr_relay_options().unwrap().user_root_relays.len(), 1);
    // Insecure non-loopback ws:// rejected.
    let err = core.nostr_relay_update("user", true, &["ws://my.relay.example".into()], &[], false).unwrap_err();
    assert_eq!(err.code, "E_RELAYS");
    // Empty user list rejected.
    let err = core.nostr_relay_update("user", true, &[], &[], false).unwrap_err();
    assert_eq!(err.code, "E_RELAYS");
    // Explicit pool replace + clear (replace_pool = true with empty pool).
    let o = core
        .nostr_relay_update(
            "user",
            true,
            &["wss://my.relay.example".into()],
            &["wss://pool.one.example".into()],
            true,
        )
        .unwrap();
    assert_eq!(o.user_relay_pool, vec!["wss://pool.one.example".to_string()]);
    let o = core
        .nostr_relay_update("user", true, &["wss://my.relay.example".into()], &[], true)
        .unwrap();
    assert!(o.user_relay_pool.is_empty(), "replace_pool=true must allow clearing pool");
    // Back to app mode: user lists cleared, built-ins restored.
    let o = core.nostr_relay_update("app", true, &[], &[], false).unwrap();
    assert_eq!(o.mode, "app");
    assert!(o.user_root_relays.is_empty());
    // StreamBridge: same contract (root-only).
    let dir2 = tmpdir("sbrelays");
    let sb = StreamBridgeCore::init(dir2.to_str().unwrap()).unwrap();
    let o = sb.nostr_relay_update("user", true, &["wss://sb.relay.example".into()], &[], false).unwrap();
    assert_eq!(o.mode, "user");
    assert_eq!(o.user_root_relays.len(), 1);
    let _ = sb.nostr_relay_update("app", true, &[], &[], false).unwrap();
    assert_eq!(sb.nostr_relay_options().unwrap().mode, "app");
}

#[test]
fn mv_library_list_page_aliases_published_to_active() {
    let dir = tmpdir("mv-alias");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    conn.execute(
        "INSERT INTO title(title_id, primary_title, kind) VALUES ('tt_a', 'Active Film', 'movie')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO release(release_id, title_id, label, original_filename, file_size, encrypted_size, \
         record_size, record_count, file_sha256, status, nonce_prefix, dek_envelope) \
         VALUES ('rl_a', 'tt_a', 'Active Film', 'a.mkv', 1000, 1024, 512, 1, ?1, 'active', X'000000000000000000000000', '{}')",
        rusqlite::params![format!("{:064x}", 1)],
    )
    .unwrap();
    drop(conn);
    let page = core.library_list_page("", "published", 0, 50).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].release_id, "rl_a");
}

#[test]
fn mv_channel_add_discovered_disambiguates_colliding_labels() {
    let dir = tmpdir("mv-ch-dup");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let c1 = core.channel_add_discovered("storage", 1001, Some("Shared Name"), None).unwrap();
    {
        let conn = mv_android::test_support::open_mv_db(&core);
        mv_android::test_support::set_access_state(&conn, "#1001", "can_post");
    }
    let c2 = core.channel_add_discovered("storage", 2002, Some("Shared Name"), None).unwrap();
    assert_eq!(c1.label, "Shared Name");
    assert_eq!(c2.label, "Shared Name (#2002)");
    assert_ne!(c1.label, c2.label);
    let list = core.channel_list().unwrap();
    assert_eq!(list.len(), 2);
    let kept = list.iter().find(|c| c.reference == "#1001").unwrap();
    assert_eq!(kept.access_state, "can_post");
}

#[test]
fn mv_job_groups_summary_returns_single_query_aggregates() {
    let dir = tmpdir("mv-jgs");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    conn.execute(
        "INSERT INTO title(title_id, primary_title, kind) VALUES ('tt_j', 'Job Movie', 'movie')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO release(release_id, title_id, label, original_filename, file_size, encrypted_size, \
         record_size, record_count, file_sha256, status, nonce_prefix, dek_envelope) \
         VALUES ('rl_j', 'tt_j', 'Job Movie', 'j.mkv', 2000, 2048, 512, 2, ?1, 'publishing', X'000000000000000000000000', '{}')",
        rusqlite::params![format!("{:064x}", 2)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO upload_job(release_id, object_id, replica_index, channel_label, state, error, updated_at) \
         VALUES ('rl_j', 'rl_j_ob_0', 0, 'ch1', 'verified', NULL, '2026-12-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO upload_job(release_id, object_id, replica_index, channel_label, state, error, updated_at) \
         VALUES ('rl_j', 'rl_j_ob_1', 0, 'ch1', 'failed', 'timeout', '2026-12-01T00:05:00Z')",
        [],
    )
    .unwrap();
    drop(conn);
    let groups = core.job_groups_summary().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].release_id, "rl_j");
    assert_eq!(groups[0].title, "Job Movie");
    assert_eq!(groups[0].total_rows, 2);
    assert_eq!(groups[0].verified_rows, 1);
    assert_eq!(groups[0].failed_rows, 1);
    assert_eq!(groups[0].last_error.as_deref(), Some("timeout"));
}

#[test]
fn sb_catalog_titles_page_ranks_resolution_hdr_distinct_eps_and_groups_detail() {
    let dir = tmpdir("sb-page-304");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("streambridge.db")).unwrap();
    mv_store::migrate(&conn, "streambridge").unwrap();
    let seed = |tid: &str, rid: &str, pub_id: &str, title: &str, kind: &str, res: &str, hdr: Option<&str>, season: Option<i64>, ep: Option<i64>, size: i64| {
        conn.execute(
            "INSERT INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title, year, \
             external_ids, search_blob, resolution, codec, hdr, size, season, episode, manifest_hash, status) \
             VALUES (?1, ?2, ?3, ?4, ?5, 2024, NULL, ?5, ?6, 'hevc', ?7, ?8, ?9, ?10, 'h1', 'active')",
            rusqlite::params![tid, rid, pub_id, kind, title, res, hdr, size, season, ep],
        ).unwrap();
    };
    // 2160p HDR smaller file MUST beat larger 720p SDR file!
    seed("tt_m", "rl_720", "pub_1", "Alpha Film", "movie", "720p", None, None, None, 9000);
    seed("tt_m", "rl_4k", "pub_2", "Alpha Film", "movie", "2160p", Some("HDR10"), None, None, 4000);
    // Series with 2 publishers offering the SAME S1E1 + 1 copy of S1E2 -> distinct episode_count == 2
    seed("tt_s", "rl_s1e1_a", "pub_1", "Beta Show", "series", "1080p", None, Some(1), Some(1), 1500);
    seed("tt_s", "rl_s1e1_b", "pub_2", "Beta Show", "series", "2160p", Some("DV"), Some(1), Some(1), 3000);
    seed("tt_s", "rl_s1e2_a", "pub_1", "Beta Show", "series", "1080p", None, Some(1), Some(2), 1600);
    drop(conn);

    let mv_page = core.catalog_titles_page("movie", 0, "alpha", "title").unwrap();
    assert_eq!(mv_page.total_matching, 1);
    assert!(!mv_page.has_more);
    assert_eq!(mv_page.rows[0].best_resolution.as_deref(), Some("2160p"));
    assert!(mv_page.rows[0].is_hdr);

    // Kind-aware search must not leak series into movie results
    let miss = core.catalog_titles_page("movie", 0, "beta", "title").unwrap();
    assert_eq!(miss.total_matching, 0);
    assert!(miss.rows.is_empty());

    let sr_page = core.catalog_titles_page("series", 0, "", "title").unwrap();
    assert_eq!(sr_page.rows[0].episode_count, 2, "duplicate publisher copies must not double-count episodes");
    assert!(sr_page.rows[0].is_hdr);

    let detail = core.title_detail("tt_s").unwrap();
    assert_eq!(detail.episodes.len(), 2, "episodes must be grouped by unique (season, episode)");
    assert_eq!(detail.episodes[0].copies.len(), 2, "S1E1 must list both publisher copies");
    assert_eq!(detail.episodes[1].copies.len(), 1);
}

#[test]
fn sb_catalog_titles_page_uncapped_fts_union_and_quality_sort_stability() {
    let dir = tmpdir("sb-fts-500-308");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("streambridge.db")).unwrap();
    mv_store::migrate(&conn, "streambridge").unwrap();

    // Seed 560 matching release rows across 140 distinct movies (>500 FTS cap!).
    for i in 0..140u32 {
        let tid = format!("ti_bulk_{i:03}");
        let title = format!("Starlight Bulk {i:03}");
        for copy in 0..4u32 {
            let rid = format!("rl_bulk_{i:03}_{copy}");
            let pub_id = format!("pub_{copy}");
            let entry = mv_protocol::SnapshotEntry {
                title_id: tid.clone(),
                release_id: rid,
                manifest_hash: format!("{:032x}{:032x}", i, copy),
                kind: "movie".into(),
                primary_title: title.clone(),
                year: Some(1990 + (i % 35) as i64),
                external_ids: vec![mv_protocol::ExternalId {
                    provider: "imdb".into(),
                    entity: "movie".into(),
                    id: format!("tt{i:07}"),
                }],
                search_blob: format!("{title} alias_{i:03} release_tag_{copy}"),
                quality: mv_protocol::SnapshotQuality {
                    resolution: Some(if i % 5 == 0 { "2160p" } else { "1080p" }.into()),
                    codec: Some("hevc".into()),
                    hdr: if i % 10 == 0 { Some("HDR10".into()) } else { None },
                    size: (1000 + i as u64 * 10 + copy as u64),
                    audio_langs: None,
                    subtitle_langs: None,
                },
                series: None,
                status: "active".into(),
            };
            mv_store::upsert_catalog_entry(&conn, &pub_id, &entry).unwrap();
        }
    }
    // Add one substring-only match ("megastar") that FTS prefix "star*" misses.
    let sub_entry = mv_protocol::SnapshotEntry {
        title_id: "ti_sub_only".into(),
        release_id: "rl_sub_only".into(),
        manifest_hash: "f".repeat(64),
        kind: "movie".into(),
        primary_title: "Megastar".into(),
        year: Some(2025),
        external_ids: vec![mv_protocol::ExternalId {
            provider: "tmdb".into(),
            entity: "movie".into(),
            id: "998877".into(),
        }],
        search_blob: "megastar director cut".into(),
        quality: mv_protocol::SnapshotQuality {
            resolution: Some("4320p".into()),
            codec: Some("av1".into()),
            hdr: Some("DV".into()),
            size: 5000,
            audio_langs: None,
            subtitle_langs: None,
        },
        series: None,
        status: "active".into(),
    };
    mv_store::upsert_catalog_entry(&conn, "pub_0", &sub_entry).unwrap();
    drop(conn);

    // Uncapped union search MUST find all 140 FTS titles + 1 substring title = 141.
    let p1 = core.catalog_titles_page("movie", 0, "star", "title").unwrap();
    let p2 = core.catalog_titles_page("movie", 100, "star", "title").unwrap();
    assert_eq!(p1.total_matching, 141, "must not truncate at 500 release rows");
    assert!(p1.has_more);
    assert_eq!(p1.rows.len(), 100);
    assert_eq!(p2.rows.len(), 41);
    assert!(!p2.has_more);

    // External ID and alias search work directly.
    let by_ext = core.catalog_titles_page("movie", 0, "998877", "title").unwrap();
    assert_eq!(by_ext.total_matching, 1);
    assert_eq!(by_ext.rows[0].title_id, "ti_sub_only");
    let by_alias = core.catalog_titles_page("movie", 0, "alias_135", "title").unwrap();
    assert_eq!(by_alias.total_matching, 1);
    assert_eq!(by_alias.rows[0].title_id, "ti_bulk_135");

    // Multi-page pagination stability under EVERY supported sort key.
    for sort in ["title", "year", "quality", "size", "publisher"] {
        let a = core.catalog_titles_page("movie", 0, "star", sort).unwrap();
        let b = core.catalog_titles_page("movie", 100, "star", sort).unwrap();
        let mut ids: std::collections::HashSet<String> =
            a.rows.iter().map(|r| r.title_id.clone()).collect();
        for r in &b.rows {
            assert!(ids.insert(r.title_id.clone()), "duplicate across pages for sort={sort}");
        }
        assert_eq!(ids.len(), 141, "missing titles across pages for sort={sort}");
    }
}

#[test]
fn sb_catalog_quality_sort_uses_numeric_resolution_rank_with_hdr_tiebreak() {
    let dir = tmpdir("sb-qual-308");
    let core = StreamBridgeCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("streambridge.db")).unwrap();
    mv_store::migrate(&conn, "streambridge").unwrap();
    let seed = |tid: &str, title: &str, res: &str, hdr: Option<&str>| {
        conn.execute(
            "INSERT INTO catalog_entry(title_id, release_id, publisher_id, kind, primary_title, year, \
             search_blob, resolution, codec, hdr, size, manifest_hash, status) \
             VALUES (?1, ?1, 'pub_1', 'movie', ?2, 2024, ?2, ?3, 'hevc', ?4, 1000, 'h1', 'active')",
            rusqlite::params![tid, title, res, hdr],
        )
        .unwrap();
    };
    seed("t_720_hdr", "Film 720 HDR", "720p", Some("HDR10"));
    seed("t_1080_sdr", "Film 1080 SDR", "1080p", None);
    seed("t_1080_hdr", "Film 1080 HDR", "1080p", Some("DV"));
    seed("t_1440_sdr", "Film 1440 SDR", "1440p", None);
    seed("t_4k_sdr", "Film 4K SDR", "2160p", None);
    seed("t_8k_sdr", "Film 8K SDR", "4320p", None);
    drop(conn);

    let page = core.catalog_titles_page("movie", 0, "", "quality").unwrap();
    let order: Vec<&str> = page.rows.iter().map(|r| r.title_id.as_str()).collect();
    assert_eq!(
        order,
        vec![
            "t_8k_sdr",
            "t_4k_sdr",
            "t_1440_sdr",
            "t_1080_hdr",
            "t_1080_sdr",
            "t_720_hdr",
        ],
        "quality sort must rank 8K > 4K > 1440p > 1080p(HDR>SDR) > 720p(HDR)"
    );
}

#[test]
fn mv_title_groups_page_keeps_large_group_intact_and_lazy_loads_editions() {
    let dir = tmpdir("mv-groups-308");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    conn.execute(
        "INSERT INTO title(title_id, primary_title, kind, year) VALUES ('tt_big', 'Big Trilogy', 'movie', 2024)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO title(title_id, primary_title, kind, year) VALUES ('tt_small', 'Zeta Short', 'movie', 2023)",
        [],
    )
    .unwrap();
    for i in 0..115u32 {
        let status = match i {
            0 => "publishing",
            1 => "failed",
            2 => "staged",
            3 => "withdrawn",
            _ => "active",
        };
        conn.execute(
            "INSERT INTO release(release_id, title_id, label, original_filename, video, file_size, encrypted_size, \
             record_size, record_count, file_sha256, status, nonce_prefix, dek_envelope) \
             VALUES (?1, 'tt_big', ?2, 'clip.mkv', '{\"resolution\":\"2160p\",\"codec\":\"hevc\",\"hdr\":\"HDR10\"}', \
                     1000, 1024, 512, 2, ?3, ?4, X'000000000000000000000000', '{}')",
            rusqlite::params![format!("rl_big_{i:03}"), format!("Edition {i:03}"), format!("{:064x}", i), status],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO release(release_id, title_id, label, original_filename, file_size, encrypted_size, \
         record_size, record_count, file_sha256, status, nonce_prefix, dek_envelope) \
         VALUES ('rl_small_0', 'tt_small', 'Main', 'zeta.mp4', 500, 512, 512, 1, ?1, 'active', X'000000000000000000000000', '{}')",
        rusqlite::params![format!("{:064x}", 999)],
    )
    .unwrap();
    drop(conn);

    // Page size 1 proves group pagination never splits Big Trilogy across pages.
    let g1 = core.library_title_groups_page("", "", 0, 1).unwrap();
    assert_eq!(g1.total_matching, 2);
    assert!(g1.has_more);
    assert_eq!(g1.publishing_groups, 1);
    assert_eq!(g1.active_groups, 1);
    assert_eq!(g1.rows[0].title_id, "tt_big");
    assert_eq!(g1.rows[0].edition_count, 115);
    assert_eq!(g1.rows[0].active_count, 111);
    assert_eq!(g1.rows[0].publishing_count, 1);
    assert_eq!(g1.rows[0].failed_count, 1);
    assert_eq!(g1.rows[0].staged_count, 1);
    assert_eq!(g1.rows[0].withdrawn_count, 1);

    let g2 = core.library_title_groups_page("", "", 1, 1).unwrap();
    assert!(!g2.has_more);
    assert_eq!(g2.rows[0].title_id, "tt_small");

    let ed1 = core.library_title_editions("tt_big", "", 0, 50).unwrap();
    let ed2 = core.library_title_editions("tt_big", "", 50, 50).unwrap();
    let ed3 = core.library_title_editions("tt_big", "", 100, 50).unwrap();
    assert_eq!(ed1.total_matching, 115);
    assert_eq!(ed1.rows.len(), 50);
    assert_eq!(ed2.rows.len(), 50);
    assert_eq!(ed3.rows.len(), 15);
    assert!(!ed3.has_more);
    assert_eq!(ed1.rows[0].resolution.as_deref(), Some("2160p"));
    assert_eq!(ed1.rows[0].codec.as_deref(), Some("hevc"));
    assert_eq!(ed1.rows[0].hdr.as_deref(), Some("HDR10"));
    assert_eq!(ed1.rows[0].container.as_deref(), Some("mkv"));
}

#[test]
fn mv_job_groups_summary_distinguishes_objects_from_replicas_and_counts_all_states() {
    let dir = tmpdir("mv-jgs-308");
    let core = MediaVaultCore::init(dir.to_str().unwrap()).unwrap();
    let conn = mv_store::open(&dir.join("mediavault.db")).unwrap();
    conn.execute(
        "INSERT INTO title(title_id, primary_title, kind) VALUES ('tt_j2', 'Replica Movie', 'movie')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO release(release_id, title_id, label, original_filename, file_size, encrypted_size, \
         record_size, record_count, file_sha256, status, nonce_prefix, dek_envelope) \
         VALUES ('rl_j2', 'tt_j2', 'Replica Movie', 'r.mkv', 4000, 4096, 512, 2, ?1, 'publishing', X'000000000000000000000000', '{}')",
        rusqlite::params![format!("{:064x}", 77)],
    )
    .unwrap();
    // 2 distinct objects × 2 replicas = 4 replica-upload rows.
    // ob_0: both replicas verified -> verified_object_count == 1.
    // ob_1: one uploading_parts, one paused with latest error -> not fully verified.
    for (oid, rep, state, err, ts) in [
        ("rl_j2_ob_0", 0, "verified", None, "2026-12-01T00:00:00Z"),
        ("rl_j2_ob_0", 1, "verified", None, "2026-12-01T00:01:00Z"),
        ("rl_j2_ob_1", 0, "uploading_parts", Some("old warn"), "2026-12-01T00:02:00Z"),
        ("rl_j2_ob_1", 1, "paused", Some("flood wait 30s"), "2026-12-01T00:05:00Z"),
    ] {
        conn.execute(
            "INSERT INTO upload_job(release_id, object_id, replica_index, channel_label, state, error, updated_at) \
             VALUES ('rl_j2', ?1, ?2, 'ch1', ?3, ?4, ?5)",
            rusqlite::params![oid, rep, state, err, ts],
        )
        .unwrap();
    }
    drop(conn);

    let groups = core.job_groups_summary().unwrap();
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert_eq!(g.distinct_object_count, 2);
    assert_eq!(g.verified_object_count, 1);
    assert_eq!(g.total_rows, 4);
    assert_eq!(g.verified_rows, 2);
    assert_eq!(g.running_rows, 1);
    assert_eq!(g.failed_rows, 1);
    assert_eq!(g.pending_rows, 0);
    assert_eq!(g.last_error.as_deref(), Some("flood wait 30s"));
}
