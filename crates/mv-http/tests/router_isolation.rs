use mv_http::{CatalogMeta, MetaResponse, ResolvedSession, ServerCore, StreamResponse, SubtitleResponse};
use std::sync::Arc;

struct Dummy;
#[async_trait::async_trait]
impl ServerCore for Dummy {
    fn session(&self, _t: &str) -> Option<ResolvedSession> { None }
    fn create_session(&self, _p: &str, _r: &str) -> String { "tok".into() }
    fn container_of(&self, _r: &str) -> Option<String> { None }
    fn catalog(&self, _k: &str, _s: Option<&str>, _skip: usize) -> Vec<CatalogMeta> { Vec::new() }
    fn meta(&self, _k: &str, _id: &str) -> Option<MetaResponse> { None }
    fn streams(&self, _k: &str, _id: &str) -> Vec<StreamResponse> { Vec::new() }
    fn subtitles(&self, _k: &str, _id: &str) -> Vec<SubtitleResponse> { Vec::new() }
    async fn read_range(&self, _r: &str, _s: u64, _l: u64, _c: tokio_util::sync::CancellationToken) -> Result<bytes::Bytes, String> { Err("none".into()) }
    fn manifest_of(&self, _r: &str) -> Option<Arc<mv_protocol::Manifest>> { None }
}

#[tokio::test]
async fn manifest_responds() {
    let core: Arc<dyn ServerCore> = Arc::new(Dummy);
    let router = mv_http::router(core, "org.mediavault.streambridge".into(), "127.0.0.1".into(), 9750);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), client.get(format!("http://{addr}/stremio/manifest.json")).send())
        .await
        .expect("manifest responded within 5s")
        .unwrap();
    assert_eq!(r.status(), 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stremio_search_route_matches_canonical_shape() {
    // M11.4 fix: Stremio calls /catalog/{type}/{id}/search={q}.json — the old
    // 2-segment route 404'd it. The search term must reach `catalog()`.
    struct SearchEcho(std::sync::Mutex<Vec<Option<String>>>);
    #[async_trait::async_trait]
    impl ServerCore for SearchEcho {
        fn session(&self, _t: &str) -> Option<ResolvedSession> { None }
        fn create_session(&self, _p: &str, _r: &str) -> String { "tok".into() }
        fn container_of(&self, _r: &str) -> Option<String> { None }
        fn catalog(&self, _k: &str, search: Option<&str>, _skip: usize) -> Vec<CatalogMeta> {
            self.0.lock().unwrap().push(search.map(str::to_owned));
            vec![CatalogMeta {
                id: "ti_x".into(),
                type_: "movie".into(),
                name: format!("q={:?}", search),
                poster: None,
                releaseInfo: None,
            }]
        }
        fn meta(&self, _k: &str, _id: &str) -> Option<MetaResponse> { None }
        fn streams(&self, _k: &str, _id: &str) -> Vec<StreamResponse> { Vec::new() }
        fn subtitles(&self, _k: &str, _id: &str) -> Vec<SubtitleResponse> { Vec::new() }
        async fn read_range(&self, _r: &str, _s: u64, _l: u64, _c: tokio_util::sync::CancellationToken) -> Result<bytes::Bytes, String> { Err("none".into()) }
        fn manifest_of(&self, _r: &str) -> Option<Arc<mv_protocol::Manifest>> { None }
    }
    let core: Arc<dyn ServerCore> = Arc::new(SearchEcho(std::sync::Mutex::new(Vec::new())));
    let router = mv_http::router(core.clone(), "org.test".into(), "127.0.0.1".into(), 9750);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let r = client
        .get(format!("http://{addr}/stremio/catalog/movie/top/search=pinpoint.json"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "canonical Stremio search URL must match");
    let body = r.text().await.unwrap();
    assert!(body.contains("q=Some"), "search term reached the core: {body}");
    // plain catalog URL still works
    let r = client
        .get(format!("http://{addr}/stremio/catalog/movie/movie.json"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = core;
}

// 30.5 cold-start deadline: a server whose engine cannot produce the first
// record (Telegram governor cooldown / hung GetFile) must answer with a
// RETRIABLE 503 (+ Retry-After) within the deadline — never hold the
// connection silently for minutes (the pre-fix behavior behind the Android
// "Source error after ~5 minutes" report).
struct StalledEngine {
    manifest: Arc<mv_protocol::Manifest>,
}

fn test_manifest() -> mv_protocol::Manifest {
    serde_json::from_str(
        r#"{
        "schema": "mv.manifest", "major": 1, "minor": 1,
        "manifest_hash": "h", "release_id": "rl_x", "revision": 0,
        "title_id": "ti_x", "publisher_id": "pub_x",
        "created_at": "2026-01-01T00:00:00Z", "published_at": "2026-01-01T00:00:00Z",
        "title": {"kind": "movie", "primary_title": "X", "aliases": [], "genres": [], "external_ids": []},
        "release": {"label": "", "original_filename": "x.mkv", "file_size": 16, "file_sha256": "abc",
                        "video": {"codec": "h264", "resolution": "1080p"},
                        "audio_tracks": [], "subtitle_tracks": []},
        "provenance": {},
        "encryption": {"aead": "XChaCha20-Poly1305", "format_version": 1, "record_size": 1048576,
                       "record_count": 1, "nonce_prefix": "AAAAAAAAAAAAAAAAAAAAAA==",
                       "dek_envelope": {"wrap_nonce": "AAAAAAAAAAAAAAAAAAAAAA==", "wrapped_dek": "AAAAAAAAAAAAAAAAAAAAAA=="},
                       "encrypted_size": 32, "content_hash_algo": "sha256"},
        "objects": [],
        "publish_config": {"distribution_policy": "spread", "replica_count": 1, "object_target_bytes": 1800000000,
                           "telegram_limits_at_publish": {"upload_max_fileparts": 4000, "effective_max_object_bytes": 2097152000},
                           "upload_part_bytes": 524288, "client": {"app": "test", "version": "0"}},
        "status": "active"
    }"#,
    )
    .expect("test manifest parses")
}

#[async_trait::async_trait]
impl ServerCore for StalledEngine {
    fn session(&self, _t: &str) -> Option<ResolvedSession> {
        Some(ResolvedSession { publisher_id: "pub_x".into(), release_id: "rl_x".into() })
    }
    fn create_session(&self, _p: &str, _r: &str) -> String { "tok".into() }
    fn container_of(&self, _r: &str) -> Option<String> { Some("mkv".into()) }
    fn catalog(&self, _k: &str, _s: Option<&str>, _skip: usize) -> Vec<CatalogMeta> { Vec::new() }
    fn meta(&self, _k: &str, _id: &str) -> Option<MetaResponse> { None }
    fn streams(&self, _k: &str, _id: &str) -> Vec<StreamResponse> { Vec::new() }
    fn subtitles(&self, _k: &str, _id: &str) -> Vec<SubtitleResponse> { Vec::new() }
    async fn read_range(
        &self,
        _r: &str,
        _s: u64,
        _l: u64,
        _c: tokio_util::sync::CancellationToken,
    ) -> Result<bytes::Bytes, String> {
        Err("none".into())
    }
    fn manifest_of(&self, _r: &str) -> Option<Arc<mv_protocol::Manifest>> {
        Some(self.manifest.clone())
    }
    async fn read_range_stream(
        &self,
        _r: &str,
        _s: u64,
        _l: u64,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<mv_http::RecordStream, String> {
        // engine stuck: never yields and never errors (models a record fetch
        // blocked behind a governor cooldown / hung Telegram read) until the
        // handler's cancel fires.
        // RecordStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>
        // — a NEVER-yielding stream (the stalled engine).
        Ok(Box::pin(futures::stream::pending()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_first_record_returns_retriable_503_within_deadline() {
    let core: Arc<dyn ServerCore> =
        Arc::new(StalledEngine { manifest: Arc::new(test_manifest()) });
    // 30.10: use an EXPLICIT short deadline — the DEFAULT cold_start is now
    // 60 s (aligned with record_deadline_seconds); this test verifies the
    // deadline MECHANISM (stall → 503 + Retry-After within the window), not
    // the default value.
    let router = mv_http::router_with_deadlines(
        core,
        "org.test".into(),
        "127.0.0.1".into(),
        9750,
        mv_http::StreamingDeadlines {
            cold_start: std::time::Duration::from_secs(2),
            mid_stream_idle: std::time::Duration::from_secs(2),
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let t0 = std::time::Instant::now();
    let r = client
        .get(format!("http://{addr}/m/tok"))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .expect("server must ANSWER within the deadline");
    let elapsed = t0.elapsed();
    assert_eq!(r.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    assert!(r.headers().get("retry-after").is_some());
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "must answer within the (2 s) cold-start deadline (took {elapsed:?})"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s4_typed_engine_error_status_mapping() {
    struct TypedErrEngine {
        manifest: Arc<mv_protocol::Manifest>,
        transient: bool,
    }
    #[async_trait::async_trait]
    impl ServerCore for TypedErrEngine {
        fn session(&self, _t: &str) -> Option<ResolvedSession> {
            Some(ResolvedSession { publisher_id: "pub_x".into(), release_id: "rl_x".into() })
        }
        fn create_session(&self, _p: &str, _r: &str) -> String { "tok".into() }
        fn container_of(&self, _r: &str) -> Option<String> { Some("mkv".into()) }
        fn catalog(&self, _k: &str, _s: Option<&str>, _skip: usize) -> Vec<CatalogMeta> { Vec::new() }
        fn meta(&self, _k: &str, _id: &str) -> Option<MetaResponse> { None }
        fn streams(&self, _k: &str, _id: &str) -> Vec<StreamResponse> { Vec::new() }
        fn subtitles(&self, _k: &str, _id: &str) -> Vec<SubtitleResponse> { Vec::new() }
        async fn read_range(
            &self,
            _r: &str,
            _s: u64,
            _l: u64,
            _c: tokio_util::sync::CancellationToken,
        ) -> Result<bytes::Bytes, String> {
            Err("none".into())
        }
        fn manifest_of(&self, _r: &str) -> Option<Arc<mv_protocol::Manifest>> {
            Some(self.manifest.clone())
        }
        async fn read_range_stream_typed(
            &self,
            _r: &str,
            _s: u64,
            _l: u64,
            _c: tokio_util::sync::CancellationToken,
        ) -> Result<mv_http::TypedRecordStream, mv_engine::EngineError> {
            let err = if self.transient {
                mv_engine::EngineError::Telegram(mv_telegram::TelegramError::DeadlineExceeded)
            } else {
                mv_engine::EngineError::Crypto(mv_crypto::CryptoError::AuthFailed)
            };
            Err(err)
        }
    }

    let client = reqwest::Client::new();
    for (transient, expected, expect_retry_after) in [
        (true, reqwest::StatusCode::SERVICE_UNAVAILABLE, true),
        (false, reqwest::StatusCode::BAD_GATEWAY, false),
    ] {
        let core: Arc<dyn ServerCore> = Arc::new(TypedErrEngine {
            manifest: Arc::new(test_manifest()),
            transient,
        });
        let router = mv_http::router(core, "org.test".into(), "127.0.0.1".into(), 9750);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let r = client.get(format!("http://{addr}/m/tok")).send().await.unwrap();
        assert_eq!(r.status(), expected, "transient={transient}");
        assert_eq!(r.headers().get("retry-after").is_some(), expect_retry_after);
    }
}

