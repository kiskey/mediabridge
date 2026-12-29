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

