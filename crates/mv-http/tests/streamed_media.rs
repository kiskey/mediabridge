//! v3.6 §0.2 integration tests (SB-102/SB-110 remainders): true streamed
//! media bodies and HTTP client-disconnect propagation into the read
//! cancellation token.
//!
//! NOTE (multi-thread runtime): the axum media handler must not run on a
//! current-thread runtime — see IMPLEMENTATION_NOTES 2026-12-25 (e2e HTTP
//! hang); these tests use multi_thread explicitly.

use bytes::Bytes;
use futures::StreamExt;
use mv_http::{
    CatalogMeta, MetaResponse, RecordStream, ResolvedSession, ServerCore, StreamResponse,
    SubtitleResponse,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct FakeCore {
    /// token received by the LAST read_range_stream call (disconnect test)
    last_token: Mutex<Option<CancellationToken>>,
    /// per-chunk delay injected by the fake stream ("network latency")
    chunk_delay_ms: u64,
    /// number of chunks the fake range produces
    chunks: usize,
    chunk_size: usize,
    /// full release size reported by the manifest
    file_size: u64,
}

impl FakeCore {
    /// deterministic patterned body for the byte range [start, start+length)
    fn body(start: u64, length: u64) -> Vec<u8> {
        (0..length).map(|i| (start + i) as u8).collect()
    }

    fn manifest(file_size: u64) -> mv_protocol::Manifest {
        use mv_protocol::{
            ClientInfo, DekEnvelopeField, EncryptionInfo, Manifest, ObjectEntry,
            PublishConfigSnapshot, ReleaseInfo, TelegramLimitsAtPublish, TitleMeta, VideoInfo,
        };
        let enc = 1048576 + 16;
        Manifest {
            ai_enrichment: None,
            records_merkle_root: None,
            schema: "mv.manifest".into(),
            major: 1,
            minor: 0,
            manifest_hash: "0".repeat(64),
            release_id: format!("rl_{}", "11".repeat(12)),
            revision: 1,
            title_id: format!("ti_{}", "cd".repeat(16)),
            publisher_id: format!("pub_{}", "ef".repeat(16)),
            created_at: "2026-01-01T00:00:00Z".into(),
            published_at: "2026-01-01T00:00:00Z".into(),
            previous_manifest_hash: None,
            title: TitleMeta {
                kind: "movie".into(),
                primary_title: "T".into(),
                original_title: None,
                aliases: vec![],
                year: Some(2026),
                end_year: None,
                genres: vec![],
                synopsis: None,
                external_ids: vec![],
                poster_url: None,
                background_url: None,
            },
            series: None,
            release: ReleaseInfo {
                label: "test".into(),
                original_filename: "t.bin".into(),
                container: None,
                file_size,
                file_sha256: "0".repeat(64),
                duration_seconds: None,
                video: VideoInfo { resolution: None, width: None, height: None, codec: None, hdr: None, frame_rate: None },
                audio_tracks: vec![],
                subtitle_tracks: vec![],
                edition: None,
                source: None,
                release_group: None,
            },
            provenance: mv_protocol::Provenance {
                primary_title: None,
                year: None,
                extra: mv_protocol::ProvenanceExtra::default(),
            },
            encryption: EncryptionInfo {
                aead: "XChaCha20-Poly1305".into(),
                format_version: 1,
                record_size: 1048576,
                record_count: 1,
                nonce_prefix: mv_protocol::b64(&[7u8; 16]),
                dek_envelope: DekEnvelopeField { wrap_nonce: String::new(), wrapped_dek: String::new() },
                encrypted_size: enc,
                content_hash_algo: "sha256".into(),
            },
            objects: vec![ObjectEntry {
                object_id: "ob_0".into(),
                object_index: 0,
                encrypted_size: enc,
                object_sha256: "0".repeat(64),
                record_first: 0,
                record_count: 1,
                record_wire_size: enc,
                locations: vec![],
            }],
            publish_config: PublishConfigSnapshot {
                distribution_policy: "spread".into(),
                replica_count: 1,
                object_target_bytes: 1_800_000_000,
                telegram_limits_at_publish: TelegramLimitsAtPublish {
                    upload_max_fileparts: 4000,
                    effective_max_object_bytes: 2_097_152_000,
                },
                upload_part_bytes: 524288,
                client: ClientInfo { app: "test".into(), version: "0".into() },
            },
            subtitle_assets: vec![],
            status: "active".into(),
            signature: None,
        }
    }
}

#[async_trait::async_trait]
impl ServerCore for FakeCore {
    fn session(&self, _t: &str) -> Option<ResolvedSession> {
        Some(ResolvedSession { publisher_id: "p".into(), release_id: "rl_x".into() })
    }
    fn create_session(&self, _p: &str, _r: &str) -> String {
        "tok".into()
    }
    fn container_of(&self, _r: &str) -> Option<String> {
        None
    }
    fn catalog(&self, _k: &str, _s: Option<&str>, _skip: usize) -> Vec<CatalogMeta> {
        Vec::new()
    }
    fn meta(&self, _k: &str, _id: &str) -> Option<MetaResponse> {
        None
    }
    fn streams(&self, _k: &str, _id: &str) -> Vec<StreamResponse> {
        Vec::new()
    }
    fn subtitles(&self, _k: &str, _id: &str) -> Vec<SubtitleResponse> {
        Vec::new()
    }
    async fn read_range(
        &self,
        _r: &str,
        _s: u64,
        _l: u64,
        _c: CancellationToken,
    ) -> Result<Bytes, String> {
        Err("streaming core: use read_range_stream".into())
    }
    async fn read_range_stream(
        &self,
        _release_id: &str,
        start: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Result<RecordStream, String> {
        *self.last_token.lock().unwrap() = Some(cancel.clone());
        let chunks = self.chunks;
        let size = self.chunk_size;
        let delay = self.chunk_delay_ms;
        let items: Vec<Bytes> = (0..chunks)
            .map(|i| {
                let lo = start + (i * size) as u64;
                let hi = (start + length).min(lo + size as u64);
                Bytes::from(Self::body(lo, hi.saturating_sub(lo)))
            })
            .collect();
        Ok(Box::pin(
            futures::stream::iter(items).then(move |slice| {
                let cancel = cancel.clone();
                async move {
                    if cancel.is_cancelled() {
                        return Err("cancelled".to_string());
                    }
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    Ok::<Bytes, String>(slice)
                }
            }),
        ))
    }
    fn manifest_of(&self, _r: &str) -> Option<Arc<mv_protocol::Manifest>> {
        Some(Arc::new(Self::manifest(self.file_size)))
    }
}

async fn spawn_server(core: Arc<dyn ServerCore>) -> String {
    let router = mv_http::router(core, "org.test".into(), "127.0.0.1".into(), 9750);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streamed_body_reaches_client_chunk_by_chunk() {
    // SB-102 remainder: the body STREAMS — the first bytes arrive after the
    // FIRST record, while later records are still "downloading" (injected
    // per-chunk delay). A fully-materialized body could not answer before
    // every chunk had completed.
    let fake = Arc::new(FakeCore {
        last_token: Mutex::new(None),
        chunk_delay_ms: 100,
        chunks: 5,
        chunk_size: 1024,
        file_size: 5 * 1024,
    });
    let base = spawn_server(fake.clone() as Arc<dyn ServerCore>).await;
    let client = reqwest::Client::new();
    let t0 = std::time::Instant::now();
    let r = client.get(format!("{base}/m/tok")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-length"], "5120");
    let mut stream = r.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    let ttfb = t0.elapsed();
    assert!(
        ttfb < Duration::from_millis(260),
        "TTTFB {ttfb:?} — first chunk must arrive after one chunk delay (~100 ms), \
         not after the whole body (~300 ms)"
    );
    assert_eq!(first.len(), 1024);
    let mut all = first.to_vec();
    while let Some(item) = stream.next().await {
        all.extend_from_slice(&item.unwrap());
    }
    assert_eq!(all, FakeCore::body(0, 5 * 1024), "streamed bytes intact");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn range_206_content_range_and_bytes_streamed() {
    let fake = Arc::new(FakeCore {
        last_token: Mutex::new(None),
        chunk_delay_ms: 5,
        chunks: 2,
        chunk_size: 256,
        file_size: 2048,
    });
    let base = spawn_server(fake.clone() as Arc<dyn ServerCore>).await;
    let client = reqwest::Client::new();
    let r = client
        .get(format!("{base}/m/tok"))
        .header("Range", "bytes=100-611")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 206);
    // v3.6 §16.1: exact wire shape `bytes s-e/n`
    assert_eq!(r.headers()["content-range"], "bytes 100-611/2048");
    assert_eq!(r.headers()["content-length"], "512");
    let b = r.bytes().await.unwrap();
    assert_eq!(b.to_vec(), FakeCore::body(100, 512));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_disconnect_cancels_read_token() {
    // SB-110 remainder: a client that abandons the transfer mid-body must
    // cancel the engine's read token — the in-flight download stops instead
    // of feeding a closed connection. The body is larger than the socket
    // buffers and produced slowly, so the drop lands MID-TRANSFER.
    let fake = Arc::new(FakeCore {
        last_token: Mutex::new(None),
        chunk_delay_ms: 15,
        chunks: 64,
        chunk_size: 16384,
        file_size: 64 * 16384,
    });
    let base = spawn_server(fake.clone() as Arc<dyn ServerCore>).await;
    let client = reqwest::Client::new();
    let r = client.get(format!("{base}/m/tok")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let mut stream = r.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert!(!first.is_empty(), "received part of the body");
    // abandon mid-transfer: dropping the reader closes the connection
    drop(stream);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let cancelled = fake
            .last_token
            .lock()
            .unwrap()
            .as_ref()
            .map(|t| t.is_cancelled())
            .unwrap_or(false);
        if cancelled {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "client disconnect did not cancel the read token within 5 s"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_stream_idle_timeout_aborts_body_and_cancels_token() {
    // Separate cold-start and mid-stream idle policies: first chunk arrives
    // quickly (200 OK), then the second chunk stalls longer than
    // mid_stream_idle — body MUST abort promptly and cancel the engine token.
    struct StallAfterFirstCore {
        last_token: Mutex<Option<CancellationToken>>,
        file_size: u64,
    }
    #[async_trait::async_trait]
    impl ServerCore for StallAfterFirstCore {
        fn session(&self, _t: &str) -> Option<ResolvedSession> {
            Some(ResolvedSession { publisher_id: "p".into(), release_id: "rl_x".into() })
        }
        fn create_session(&self, _p: &str, _r: &str) -> String { "tok".into() }
        fn container_of(&self, _r: &str) -> Option<String> { None }
        fn catalog(&self, _k: &str, _s: Option<&str>, _skip: usize) -> Vec<CatalogMeta> { Vec::new() }
        fn meta(&self, _k: &str, _id: &str) -> Option<MetaResponse> { None }
        fn streams(&self, _k: &str, _id: &str) -> Vec<StreamResponse> { Vec::new() }
        fn subtitles(&self, _k: &str, _id: &str) -> Vec<SubtitleResponse> { Vec::new() }
        async fn read_range(
            &self, _r: &str, _s: u64, _l: u64, _c: CancellationToken,
        ) -> Result<Bytes, String> {
            Err("use read_range_stream".into())
        }
        async fn read_range_stream(
            &self, _release_id: &str, _start: u64, _length: u64, cancel: CancellationToken,
        ) -> Result<RecordStream, String> {
            *self.last_token.lock().unwrap() = Some(cancel);
            let s = futures::stream::unfold(0u8, |step| async move {
                match step {
                    0 => Some((Ok(Bytes::from(vec![0x42u8; 1024])), 1)),
                    1 => {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        Some((Ok(Bytes::from(vec![0x43u8; 1024])), 2))
                    }
                    _ => None,
                }
            });
            Ok(Box::pin(s))
        }
        fn manifest_of(&self, _r: &str) -> Option<Arc<mv_protocol::Manifest>> {
            Some(Arc::new(FakeCore::manifest(self.file_size)))
        }
    }

    let core = Arc::new(StallAfterFirstCore {
        last_token: Mutex::new(None),
        file_size: 2048,
    });
    let deadlines = mv_http::StreamingDeadlines {
        cold_start: Duration::from_secs(5),
        mid_stream_idle: Duration::from_millis(200),
    };
    let router = mv_http::router_with_deadlines(
        core.clone() as Arc<dyn ServerCore>,
        "org.test".into(),
        "127.0.0.1".into(),
        9750,
        deadlines,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let client = reqwest::Client::new();
    let t0 = std::time::Instant::now();
    let r = client.get(format!("http://{addr}/m/tok")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let mut stream = r.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first.len(), 1024);
    let mut aborted = false;
    while let Some(item) = stream.next().await {
        if item.is_err() {
            aborted = true;
            break;
        }
    }
    assert!(aborted, "mid-stream idle stall must abort the HTTP body");
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "body aborted too slowly: {:?}",
        t0.elapsed()
    );
    let cancelled = core
        .last_token
        .lock()
        .unwrap()
        .as_ref()
        .map(|t| t.is_cancelled())
        .unwrap_or(false);
    assert!(cancelled, "mid-stream idle timeout must cancel the engine token");
}
