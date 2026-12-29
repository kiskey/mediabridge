//! 30.6 deep troubleshooting: LOCAL STREAMING proof for the Android
//! "downloaded 1 MB / served 0 B / Source error" report.
//!
//! Reproduces the live failure mode with a controllable transport:
//!  - record 0 downloads instantly (the 1 MB the user's diagnostics show);
//!  - records ≥ 1 stall exactly like a Telegram FLOOD_PREMIUM_WAIT: every
//!    GetFile attempt hangs ~1 s then errors (the engine retries ×4);
//!  - asserts: the FIRST record still reaches the client (bytes on the wire),
//!    the body then aborts CLEANLY (never wrong bytes, no hang),
//!    and after the "cooldown" clears a follow-up request streams the whole
//!    file BYTE-EXACT with bytes_served > 0.

use mediavault::config::Config;
use mv_engine::{EngineConfig, RangeSource};
use mv_identity::PublisherIdentity;
use mv_protocol::Manifest;
use mv_telegram::{DocumentRef, MockTransport, TelegramError, TelegramTransport};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Wraps MockTransport: every download_range with offset ≥ first_record_wire
/// hangs `stall_ms` then errors (Telegram premium-wait stall), until
/// `unblocked` flips — then it delegates to the mock (cooldown cleared).
struct ThrottledTransport {
    inner: Arc<MockTransport>,
    first_record_wire: u64,
    stall_ms: u64,
    unblocked: Arc<AtomicBool>,
    attempts: AtomicU64,
}

#[async_trait::async_trait]
impl TelegramTransport for ThrottledTransport {
    async fn login(&mut self, p: &str, c: &str, pw: &str) -> Result<(), TelegramError> {
        // delegate via interior mutability is unavailable (&self) — the mock's
        // login is only used by interactive flows, unused here.
        let _ = (p, c, pw);
        Err(TelegramError::NotLoggedIn)
    }
    async fn resolve_or_join_channel(&self, invite: &str) -> Result<mv_telegram::ChannelRef, TelegramError> {
        self.inner.resolve_or_join_channel(invite).await
    }
    async fn list_dialog_channels(&self) -> Result<Vec<mv_telegram::DialogChannel>, TelegramError> {
        self.inner.list_dialog_channels().await
    }
    async fn begin_upload(
        &self,
        file_id: i64,
        resumed: bool,
        size: u64,
        part_size: u32,
    ) -> Result<i64, TelegramError> {
        self.inner.begin_upload(file_id, resumed, size, part_size).await
    }
    async fn send_upload_part(
        &self,
        file_id: i64,
        part: i32,
        total_parts: i32,
        bytes: Vec<u8>,
        big: bool,
        cancel: CancellationToken,
    ) -> Result<(), TelegramError> {
        self.inner.send_upload_part(file_id, part, total_parts, bytes, big, cancel).await
    }
    async fn finalize_upload(
        &self,
        channel: &mv_telegram::ChannelRef,
        file_id: i64,
        total_parts: i32,
        big: bool,
        md5_hex: &str,
        cancel: CancellationToken,
    ) -> Result<mv_telegram::UploadedDocument, TelegramError> {
        self.inner.finalize_upload(channel, file_id, total_parts, big, md5_hex, cancel).await
    }
    async fn download_range(
        &self,
        doc: &DocumentRef,
        offset: u64,
        length: u32,
        _cancel: CancellationToken,
    ) -> Result<bytes::Bytes, TelegramError> {
        if offset >= self.first_record_wire && !self.unblocked.load(Ordering::SeqCst) {
            // simulate the Telegram server-side premium-wait stall
            self.attempts.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(self.stall_ms)).await;
            return Err(TelegramError::Other("FLOOD_PREMIUM_WAIT_300 (simulated)".into()));
        }
        self.inner.download_range(doc, offset, length, _cancel).await
    }
    async fn refresh_file_reference(&self, doc: &DocumentRef) -> Result<DocumentRef, TelegramError> {
        self.inner.refresh_file_reference(doc).await
    }
    async fn send_document_named(
        &self,
        channel: &mv_telegram::ChannelRef,
        name: &str,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<mv_telegram::UploadedDocument, TelegramError> {
        self.inner.send_document_named(channel, name, bytes, cancel).await
    }
    async fn list_metadata_messages(
        &self,
        channel: &mv_telegram::ChannelRef,
        after_message_id: i64,
        limit: u32,
        cancel: CancellationToken,
    ) -> Result<Vec<(i64, Vec<u8>)>, TelegramError> {
        self.inner.list_metadata_messages(channel, after_message_id, limit, cancel).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streaming_survives_throttled_second_record_and_recovers() {
    // ---------- publish (same shape as full_loop) ----------
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.general.data_dir = dir.path().to_string_lossy().to_string();
    cfg.nostr.enabled = false;
    // keep the whole release in ONE object so record indices map 1:1
    cfg.publish.object_target_bytes = 1_800_000_000;
    let pdb = dir.path().join("mediavault.db");
    let conn = mv_store::open(&pdb).unwrap();
    mv_store::migrate(&conn, "mediavault").unwrap();
    let identity = PublisherIdentity::generate();
    let mock = Arc::new(MockTransport::new());
    let transport: Arc<dyn TelegramTransport> = mock.clone();

    conn.execute(
        "INSERT INTO channel(label, kind, invite_hash, verified) VALUES ('store-a','storage','t.me/+mock_store_a',1)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS channel_access(ch_key TEXT PRIMARY KEY, state TEXT NOT NULL, checked_at TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO channel_access(ch_key, state, checked_at, detail) VALUES ('L:store-a', 'can_post', '2026-01-01T00:00:00Z', 'test-seeded')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO channel(label, kind, invite_hash, verified) VALUES ('meta','metadata','t.me/+mock_meta',1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO channel_access(ch_key, state, checked_at, detail) VALUES ('L:meta', 'can_post', '2026-01-01T00:00:00Z', 'test-seeded')",
        [],
    )
    .unwrap();

    let rs = 1_048_576u64;
    let data_len = 3 * rs + 700_000; // 4 records
    let data: Vec<u8> = (0..data_len).map(|i| (i % 253) as u8).collect();
    let src = dir.path().join("Movie.2024.1080p.WEB-DL.x264-GROUP.mkv");
    std::fs::write(&src, &data).unwrap();

    let manifest: Manifest = mediavault::pipeline::publish_path(
        &cfg,
        &pdb,
        &identity,
        transport.clone(),
        &conn,
        &src,
        None,
        true,
        CancellationToken::new(),
    )
    .await
    .expect("publish over mock");

    // metadata channel → bootstrap → consumer sync (so a REAL synced manifest drives the engine)
    let meta_invite = mediavault::pipeline::metadata_channel_cli(&conn).unwrap();
    let bootstrap =
        mediavault::publishers::build_bootstrap(&identity, &meta_invite, "Throttle Shelf", 1, None, None);
    let _ = mv_protocol::sign_document(&bootstrap, &identity.signing).unwrap();
    let cdb = dir.path().join("streambridge.db");
    let cconn = mv_store::open(&cdb).unwrap();
    mv_store::migrate(&cconn, "streambridge").unwrap();
    streambridge::sync::import_bootstrap(&cconn, &bootstrap).unwrap();
    let applied = streambridge::sync::sync_publisher(
        &bootstrap,
        transport.clone(),
        &cconn,
        CancellationToken::new(),
    )
    .await
    .expect("sync");
    assert!(applied >= 1);

    let (secret, salt) = {
        let b64s = bootstrap.catalog.catalog_secret.clone().unwrap();
        (
            mv_protocol::unb64(b64s.as_str()).unwrap(),
            {
                let s: [u8; 16] = mv_protocol::unb64(&bootstrap.catalog.catalog_salt)
                    .unwrap()
                    .try_into()
                    .unwrap();
                s
            },
        )
    };
    let kwk = mv_crypto::derive_key_wrap_key(&secret, &salt).unwrap();
    let rid_bytes = mv_engine::range::release_id_bytes(&manifest).unwrap();
    let dek = mv_engine::session::unwrap_session_dek(&manifest, &kwk, &rid_bytes).expect("dek unwrap");

    // ---------- the throttled engine ----------
    let first_record_wire = rs + 16; // all chunks of record 0 are below this offset
    let unblocked = Arc::new(AtomicBool::new(false));
    let tt = Arc::new(ThrottledTransport {
        inner: mock.clone(),
        first_record_wire,
        stall_ms: 300,
        unblocked: unblocked.clone(),
        attempts: AtomicU64::new(0),
    });
    let engine: RangeSource = RangeSource::new(
        manifest.clone(),
        dek.clone(),
        tt.clone() as Arc<dyn TelegramTransport>,
        EngineConfig {
            download: mv_telegram::engine::DownloadEngineConfig {
                timeout_seconds: 2, // fast test timeouts (prod default 120)
                max_retries: 2,
                ..Default::default()
            },
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap();


    let engine_stats = engine.stats.clone();
    // the synced manifest_cache row must match the attached engine's envelope
    // (freshness token) or engine_for evicts + rebuilds WITHOUT a transport
    cconn
        .execute(
            "INSERT OR REPLACE INTO manifest_cache(manifest_hash, release_id, verified, fetched_at, envelope)
             VALUES (?1,?2,1,?3,?4)",
            rusqlite::params![
                manifest.manifest_hash,
                manifest.release_id,
                mv_store::now_rfc3339(),
                serde_json::to_vec(&manifest).unwrap()
            ],
        )
        .unwrap();
    let core = std::sync::Arc::new(
        streambridge::serve::BridgeCore::new(streambridge::config::Config::default(), cdb.clone()).unwrap(),
    );
    let release_id = manifest.release_id.clone();
    streambridge::serve::attach_engine(&core, &release_id, engine);
    let router = mv_http::router(core.clone(), "org.test".into(), "127.0.0.1".into(), 9750);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { let _ = axum::serve(listener, router).await; });
    let client = reqwest::Client::new();
    let token = mv_http::ServerCore::create_session(core.as_ref(), "", &release_id);
    let url = format!("http://{addr}/m/{token}");

    // ---------- phase 1: throttled — first record streams, body then aborts ----------
    let r = client
        .get(&url)
        .header("Range", "bytes=0-")
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .expect("headers must arrive (first record served)");
    assert_eq!(r.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    // read the body: chunk 0's bytes must arrive BEFORE the abort
    use futures_util::StreamExt;
    let mut stream = r.bytes_stream();
    let mut got_first_record_bytes = 0usize;
    let mut aborted = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(45);
    while let Some(item) = tokio::time::timeout_at(deadline, stream.next()).await.expect("no hang") {
        match item {
            Ok(b) => got_first_record_bytes += b.len(),
            Err(_) => {
                aborted = true;
                break;
            }
        }
    }
    assert!(
        got_first_record_bytes >= (rs as usize) - 1024,
        "first record must reach the client before the abort (got {got_first_record_bytes})"
    );
    assert!(aborted, "body must abort cleanly (never hang, never wrong bytes)");
    assert!(
        tt.attempts.load(Ordering::SeqCst) > 0,
        "the throttled records were actually attempted (stall simulated)"
    );

    // ---------- phase 2: cooldown clears → full byte-exact streaming ----------
    unblocked.store(true, Ordering::SeqCst);
    eprintln!("RECOVERY: attempts={} stats_before={:?}", tt.attempts.load(Ordering::SeqCst), engine_stats.snapshot());
    let r = client
        .get(&url)
        .header("Range", "bytes=0-")
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .expect("recovery request responds");
    eprintln!("RECOVERY: headers arrived; stats={:?}", engine_stats.snapshot());
    assert_eq!(r.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let got = match r.bytes().await {
        Ok(b) => b,
        Err(e) => {
            eprintln!("RECOVERY FAILED: body error {e}; stats={:?}", engine_stats.snapshot());
            panic!("full body: {e}");
        }
    };
    assert_eq!(got.len() as u64, data_len, "full length after recovery");
    assert_eq!(got.to_vec(), data, "byte-exact streaming after the throttle clears");

    // ---------- telemetry truth ----------
    let stats = engine_stats.snapshot();

    assert!(
        stats.bytes_served >= data_len,
        "streaming path must count bytes_served (was the served=0 telemetry gap), got {}",
        stats.bytes_served
    );
    assert!(stats.bytes_downloaded > 0);
    println!(
        "THROTTLE E2E: downloaded={} served={} mem_hits={} disk_hits={}",
        stats.bytes_downloaded, stats.bytes_served, stats.mem_hits, stats.disk_hits
    );
}
