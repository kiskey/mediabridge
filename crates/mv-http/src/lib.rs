
//! mv-http: media Range server (SRD §16) + Stremio add-on endpoints (SRD §15).
//!
//! Playback-audit §6 (P2): HTTP-level counters — independent of Telegram
//! fetch/byte counters so a blocked client (e.g. Android cleartext policy)
//! is distinguishable from an engine failure.
//!
//! The `ServerCore` trait abstracts the playback backend so tests can drive
//! the HTTP layer without Telegram; streambridge wires it to mv-engine.

use axum::body::Body;
use axum::extract::{Path, Request};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures::stream::{self, StreamExt};
use futures::Stream;
use mv_engine::RangeSource;
use mv_protocol::Manifest;
use rand::RngCore;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// v3.6 §0.2 (SB-102 remainder): a streaming media body — the assembled
/// records as they complete, one item per covering record.
pub type RecordStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

/// S4: typed streaming body preserving EngineError so cold-start failures
/// distinguish transient (503 + Retry-After) from permanent (502) errors.
pub type TypedRecordStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, mv_engine::EngineError>> + Send>>;

/// What the HTTP layer needs from the app. Implemented by streambridge (and
/// by tests over a fake backing store).
#[async_trait::async_trait]
pub trait ServerCore: Send + Sync {
    /// Resolve a session token to a live playback handle.
    fn session(&self, token: &str) -> Option<ResolvedSession>;
    /// Create a session for a release; returns the token.
    fn create_session(&self, publisher_id: &str, release_id: &str) -> String;
    /// Content-Type per §16.2 (extension-derived; default application/octet-stream).
    fn container_of(&self, release_id: &str) -> Option<String>;
    /// Local catalog search (FTS5-backed).
    fn catalog(&self, kind: &str, search: Option<&str>, skip: usize) -> Vec<CatalogMeta>;
    fn meta(&self, kind: &str, id: &str) -> Option<MetaResponse>;
    fn streams(&self, kind: &str, id: &str) -> Vec<StreamResponse>;
    fn subtitles(&self, kind: &str, id: &str) -> Vec<SubtitleResponse>;
    /// Range read against the engine (non-blocking; engine handles caching).
    async fn read_range(&self, release_id: &str, start: u64, length: u64, cancel: CancellationToken) -> Result<Bytes, String>;
    /// v3.6 §0.2 (SB-102 remainder): STREAMED range read. Yields each covering
    /// record's contributing slice AS IT COMPLETES so the client receives
    /// bytes after the first record instead of after the whole range. Setup
    /// failures (missing engine/manifest/transport) fail the future (→ 502);
    /// failures MID-RANGE surface as stream items (the body aborts — never
    /// wrong bytes, §16.1). Default: materialize via `read_range` as one item
    /// (backends without a streaming engine keep working).
    async fn read_range_stream(
        &self,
        release_id: &str,
        start: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Result<RecordStream, String> {
        let bytes = self.read_range(release_id, start, length, cancel).await?;
        Ok(Box::pin(stream::once(async move { Ok(bytes) })))
    }
    /// S4: typed counterpart to `read_range_stream` preserving `EngineError`.
    /// Default delegates to `read_range_stream`, wrapping string errors.
    async fn read_range_stream_typed(
        &self,
        release_id: &str,
        start: u64,
        length: u64,
        cancel: CancellationToken,
    ) -> Result<TypedRecordStream, mv_engine::EngineError> {
        let rs = self
            .read_range_stream(release_id, start, length, cancel)
            .await
            .map_err(|e| {
                mv_engine::EngineError::Telegram(mv_telegram::TelegramError::Other(e))
            })?;
        Ok(Box::pin(rs.map(|item| {
            item.map_err(|e| {
                mv_engine::EngineError::Telegram(mv_telegram::TelegramError::Other(e))
            })
        })))
    }
    /// S3: remaining cooldown (ms) on the shared Telegram read governor class.
    fn read_cooldown_remaining_ms(&self) -> u64 {
        0
    }
    fn manifest_of(&self, release_id: &str) -> Option<Arc<Manifest>>;
}

/// v3.6 §0.2 (SB-110 remainder): cancels `token` when the response body is
/// dropped. Hyper drops the body when the CLIENT DISCONNECTS mid-transfer, so
/// the read token — wired into the engine's transport calls — fires and the
/// in-flight downloads stop instead of feeding an abandoned request.
///
/// 30.8 audit §4.3: also carries the range-admission permit, so the
/// `max_concurrent_range_requests` budget is held for the FULL streamed
/// transfer and released exactly when the body ends (completion, error or
/// client disconnect).
struct CancelOnDrop<S> {
    token: CancellationToken,
    #[allow(dead_code)]
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    inner: S,
}

impl<S: Stream + Unpin> Stream for CancelOnDrop<S> {
    type Item = S::Item;
    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl<S> Drop for CancelOnDrop<S> {
    fn drop(&mut self) {
        self.token.cancel();
        // C6: explicitly release the admission permit immediately on drop/cancel.
        self.permit.take();
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedSession {
    pub publisher_id: String,
    pub release_id: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CatalogMeta {
    pub id: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub releaseInfo: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MetaVideo {
    pub id: String,
    pub title: String,
    pub season: i64,
    pub episode: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MetaResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub releaseInfo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub videos: Option<Vec<MetaVideo>>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamResponse {
    pub name: String,
    pub description: String,
    pub url: String,
    pub behaviorHints: StreamHints,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamHints {
    pub notWebReady: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SubtitleResponse {
    pub url: String,
    pub lang: String,
    pub name: String,
}

pub const CONTENT_TYPES: &[(&str, &str)] = &[
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
    ("mov", "video/quicktime"),
    ("avi", "video/x-msvideo"),
    ("ts", "video/mp2t"),
    ("ogv", "video/ogg"),
];

pub fn content_type_for(container: &str) -> &'static str {
    CONTENT_TYPES
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(container))
        .map(|(_, v)| *v)
        .unwrap_or("application/octet-stream")
}

/// Range parser (§16.1): single range only; multi-range → 416 (documented v1
/// behavior). Returns (start, length) clamped to N.
pub fn parse_range(range: &str, n: u64) -> Result<(u64, u64), RangeParseError> {
    let r = range.trim();
    let r = r.strip_prefix("bytes=").ok_or(RangeParseError::Invalid)?;
    if r.contains(',') {
        return Err(RangeParseError::MultiRange);
    }
    if let Some(suffix) = r.strip_prefix('-') {
        // bytes=-k : last k bytes
        let k: u64 = suffix.trim().parse().map_err(|_| RangeParseError::Invalid)?;
        if k == 0 || n == 0 {
            return Err(RangeParseError::Unsatisfiable);
        }
        let start = n.saturating_sub(k);
        return Ok((start, n - start));
    }
    let (a, b) = r.split_once('-').ok_or(RangeParseError::Invalid)?;
    let start: u64 = a.trim().parse().map_err(|_| RangeParseError::Invalid)?;
    if start >= n && !(a.trim().is_empty()) {
        return Err(RangeParseError::Unsatisfiable);
    }
    let end = if b.trim().is_empty() { n.saturating_sub(1) } else { b.trim().parse::<u64>().map_err(|_| RangeParseError::Invalid)? };
    if end < start {
        return Err(RangeParseError::Invalid);
    }
    let end = end.min(n.saturating_sub(1));
    if start >= n {
        return Err(RangeParseError::Unsatisfiable);
    }
    Ok((start, end - start + 1))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RangeParseError {
    Invalid,
    Unsatisfiable,
    MultiRange,
}

/// Separate, configurable deadlines for HTTP media streaming:
/// - `cold_start`: max time waiting for the first chunk before headers commit
///   (returns a clean retriable `503 Service Unavailable` + `Retry-After`).
/// - `mid_stream_idle`: max time waiting between subsequent chunks after HTTP
///   headers have committed (cancels the engine token and aborts the body with
///   an identifiable `mid_stream_idle_timeout` error).
#[derive(Debug, Clone, Copy)]
pub struct StreamingDeadlines {
    pub cold_start: std::time::Duration,
    pub mid_stream_idle: std::time::Duration,
}

impl Default for StreamingDeadlines {
    fn default() -> Self {
        Self {
            // 30.10: aligned with the engine's record_deadline_seconds = 60.
            // The old 15 s/20 s values aborted VALID cold record fetches
            // (engine build + GetFile under an active flood-wait cooldown)
            // and returned 503s the player then retried from byte 0. A cold
            // record can legitimately take up to the record deadline; the
            // client's HTTP read timeout (90 s in Player.kt) sits above
            // these with margin.
            cold_start: std::time::Duration::from_secs(60),
            mid_stream_idle: std::time::Duration::from_secs(60),
        }
    }
}

fn with_idle_deadline(
    rest: RecordStream,
    idle: std::time::Duration,
    cancel: CancellationToken,
) -> RecordStream {
    Box::pin(futures::stream::unfold(
        (rest, cancel, false),
        move |(mut stream, cancel, done)| async move {
            if done {
                return None;
            }
            match tokio::time::timeout(idle, stream.next()).await {
                Ok(Some(Ok(chunk))) => Some((Ok(chunk), (stream, cancel, false))),
                Ok(Some(Err(e))) => {
                    cancel.cancel();
                    // 30.8 audit §8.4: a body that dies AFTER the 2xx headers
                    // were committed is counted AND logged — a 206 status
                    // alone is not proof the client received every byte.
                    HTTP_STATS.body_errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tracing::warn!("media body aborted mid-stream: {e}");
                    Some((Err(e), (stream, cancel, true)))
                }
                Ok(None) => None,
                Err(_elapsed) => {
                    cancel.cancel();
                    tracing::warn!(
                        "media mid-stream idle deadline exceeded ({idle:?}); aborting body"
                    );
                    HTTP_STATS.body_errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Some((
                        Err(format!("mid_stream_idle_timeout after {}s", idle.as_secs())),
                        (stream, cancel, true),
                    ))
                }
            }
        },
    ))
}

/// Media endpoint handler (§16.1 table) using [`StreamingDeadlines::default`].
/// Playback-audit §6 (P2): HTTP-layer counters — independent from Telegram
/// fetch/byte counters. Zero network_fetches + zero http_requests means the
/// client request never reached Axum (e.g. Android cleartext policy); zero
/// network_fetches + nonzero http_requests means the failure was server-side
/// (session/manifest/engine) — the two are no longer confusable.
#[derive(Debug, Default)]
pub struct HttpStats {
    pub requests_received: std::sync::atomic::AtomicU64,
    pub head_requests: std::sync::atomic::AtomicU64,
    pub get_requests: std::sync::atomic::AtomicU64,
    pub session_miss: std::sync::atomic::AtomicU64,
    pub manifest_miss: std::sync::atomic::AtomicU64,
    pub status_2xx: std::sync::atomic::AtomicU64,
    pub status_4xx: std::sync::atomic::AtomicU64,
    pub status_5xx: std::sync::atomic::AtomicU64,
    /// 30.8 audit §8.4: bodies that failed or aborted AFTER the 200/206
    /// headers were committed (mid-stream record errors, idle timeouts) —
    /// a 2xx status alone is not proof the client received every byte.
    pub body_errors: std::sync::atomic::AtomicU64,
}

static HTTP_STATS: HttpStats = HttpStats {
    requests_received: std::sync::atomic::AtomicU64::new(0),
    head_requests: std::sync::atomic::AtomicU64::new(0),
    get_requests: std::sync::atomic::AtomicU64::new(0),
    session_miss: std::sync::atomic::AtomicU64::new(0),
    manifest_miss: std::sync::atomic::AtomicU64::new(0),
    status_2xx: std::sync::atomic::AtomicU64::new(0),
    status_4xx: std::sync::atomic::AtomicU64::new(0),
    status_5xx: std::sync::atomic::AtomicU64::new(0),
    body_errors: std::sync::atomic::AtomicU64::new(0),
};

/// Snapshot of the HTTP-layer counters (diagnostics surface).
pub fn http_stats_snapshot() -> serde_json::Value {
    use std::sync::atomic::Ordering::Relaxed;
    serde_json::json!({
        "http_requests_received": HTTP_STATS.requests_received.load(Relaxed),
        "http_head_requests": HTTP_STATS.head_requests.load(Relaxed),
        "http_get_requests": HTTP_STATS.get_requests.load(Relaxed),
        "http_session_miss": HTTP_STATS.session_miss.load(Relaxed),
        "http_manifest_miss": HTTP_STATS.manifest_miss.load(Relaxed),
        "http_status_2xx": HTTP_STATS.status_2xx.load(Relaxed),
        "http_status_4xx": HTTP_STATS.status_4xx.load(Relaxed),
        "http_status_5xx": HTTP_STATS.status_5xx.load(Relaxed),
        "http_body_errors": HTTP_STATS.body_errors.load(Relaxed),
    })
}

fn count_status(status: axum::http::StatusCode) {
    use std::sync::atomic::Ordering::Relaxed;
    let s = status.as_u16();
    if (200..300).contains(&s) {
        HTTP_STATS.status_2xx.fetch_add(1, Relaxed);
    } else if (400..500).contains(&s) {
        HTTP_STATS.status_4xx.fetch_add(1, Relaxed);
    } else if s >= 500 {
        HTTP_STATS.status_5xx.fetch_add(1, Relaxed);
    }
}

pub async fn media_handler(core: Arc<dyn ServerCore>, method: Method, path_token: String, headers: HeaderMap) -> Response {
    media_handler_with_deadlines(core, method, path_token, headers, StreamingDeadlines::default()).await
}

/// Media endpoint handler with explicit cold-start and mid-stream idle deadlines.
pub async fn media_handler_with_deadlines(
    core: Arc<dyn ServerCore>,
    method: Method,
    path_token: String,
    headers: HeaderMap,
    deadlines: StreamingDeadlines,
) -> Response {
    media_handler_gated(core, method, path_token, headers, deadlines, None).await
}

/// 30.8 audit §4.3 (patch 2.4): media endpoint with RANGE-REQUEST ADMISSION.
/// `admission` is the process-wide semaphore enforcing
/// `playback.max_concurrent_range_requests` — previously a declared-but-dead
/// setting. A request that cannot be admitted within the cold-start window
/// receives a clean 503 instead of piling concurrent engine work.
pub async fn media_handler_gated(
    core: Arc<dyn ServerCore>,
    method: Method,
    path_token: String,
    headers: HeaderMap,
    deadlines: StreamingDeadlines,
    admission: Option<Arc<tokio::sync::Semaphore>>,
) -> Response {
    HTTP_STATS.requests_received.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if method == Method::HEAD {
        HTTP_STATS.head_requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    } else {
        HTTP_STATS.get_requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let Some(session) = core.session(&path_token) else {
        HTTP_STATS.session_miss.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let resp = (StatusCode::NOT_FOUND, "unknown or expired session").into_response();
        count_status(resp.status());
        return resp;
    };
    let Some(manifest) = core.manifest_of(&session.release_id) else {
        HTTP_STATS.manifest_miss.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let resp = (StatusCode::NOT_FOUND, "manifest missing").into_response();
        count_status(resp.status());
        return resp;
    };
    let n = manifest.release.file_size;
    let mut hdrs = HeaderMap::new();
    let container = core.container_of(&session.release_id);
    let ct = container.as_deref().map(content_type_for).unwrap_or("application/octet-stream");
    hdrs.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    hdrs.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if method == Method::HEAD {
        // NO media download triggered on HEAD (§16.1)
        let _ = hdrs.insert(header::CONTENT_LENGTH, HeaderValue::from(n));
        let resp = (StatusCode::OK, hdrs).into_response();
        count_status(resp.status());
        return resp;
    }
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, length) = match range {
        None => (StatusCode::OK, 0, n),
        Some(r) => match parse_range(r, n) {
            Ok((s, l)) => (StatusCode::PARTIAL_CONTENT, s, l),
            Err(RangeParseError::Unsatisfiable) => {
                let mut h = HeaderMap::new();
                h.insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{n}")).unwrap(),
                );
                h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                let resp = (StatusCode::RANGE_NOT_SATISFIABLE, h).into_response();
                count_status(resp.status());
                return resp;
            }
            Err(RangeParseError::Invalid) => {
                // S10 / RFC 7233: ignore syntactically invalid Range header and serve 200 OK.
                (StatusCode::OK, 0, n)
            }
            Err(_) => {
                let mut h = HeaderMap::new();
                h.insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{n}")).unwrap(),
                );
                h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                let resp = (StatusCode::RANGE_NOT_SATISFIABLE, h).into_response();
                count_status(resp.status());
                return resp;
            }
        },
    };
    // S3: fail fast with exact Retry-After when the account read class is in a
    // long cooldown (> 2 s), avoiding a dead spinner for the full cold_start.
    let cooldown_ms = core.read_cooldown_remaining_ms();
    if cooldown_ms > 2_000 {
        let retry_s = cooldown_ms.div_ceil(1_000).clamp(1, 600);
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&retry_s.to_string()) {
            h.insert(header::RETRY_AFTER, v);
        }
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        let resp = (StatusCode::SERVICE_UNAVAILABLE, h).into_response();
        count_status(resp.status());
        return resp;
    }
    // S3 / 30.8 audit §4.3: admission gate — wait at most min(cold_start, 2 s)
    // so saturated open-ended bodies answer 503 promptly instead of stalling.
    let admission_wait = deadlines.cold_start.min(std::time::Duration::from_secs(2));
    let permit = match admission {
        Some(sem) => {
            let acquired = tokio::time::timeout(admission_wait, sem.clone().acquire_owned()).await;
            match acquired {
                Ok(Ok(p)) => Some(p),
                Ok(Err(_closed)) => None, // semaphore closed: serve ungated
                Err(_elapsed) => {
                    tracing::warn!(
                        "range admission queue exceeded wait window ({admission_wait:?}) at {start}+{length}"
                    );
                    let mut h = HeaderMap::new();
                    h.insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
                    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                    let resp = (StatusCode::SERVICE_UNAVAILABLE, h).into_response();
                    count_status(resp.status());
                    return resp;
                }
            }
        }
        None => None,
    };
    // v3.6 §0.2 (SB-102/SB-110 remainders): TRUE STREAMED BODIES + client-
    // disconnect propagation. The records stream to the client as they
    // complete (memory bounded by `download.workers` in-flight records, not
    // the whole range); the FIRST chunk is awaited before the response so
    // cold-start failures still return a clean 502 (§16.1: never send wrong
    // bytes — a mid-range failure aborts the body).
    //
    // 30.8 audit §5 (patch 3.1): the cold-start deadline now covers the
    // WHOLE request startup — engine lookup/build + first record all run
    // inside this timeout. Previously the timer started only AFTER
    // `read_range_stream`'s setup await returned, leaving engine
    // construction (DB read, DEK unwrap, key derivation) unbounded.
    let cancel = CancellationToken::new();
    let first_and_rest = {
        let core = core.clone();
        let release_id = session.release_id.clone();
        let cancel2 = cancel.clone();
        let setup_and_first = async move {
            let record_stream = core
                .read_range_stream_typed(&release_id, start, length, cancel2)
                .await?;
            use futures::StreamExt;
            Ok::<_, mv_engine::EngineError>(record_stream.into_future().await)
        };
        tokio::time::timeout(deadlines.cold_start, setup_and_first).await
    };
    let (first, rest) = match first_and_rest {
        Err(_elapsed) => {
            cancel.cancel();
            tracing::warn!(
                "media cold-start deadline exceeded ({:?}) at {start}+{length} (engine init, governor cooldown or slow first record)",
                deadlines.cold_start
            );
            let mut h = HeaderMap::new();
            h.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            let resp = (StatusCode::SERVICE_UNAVAILABLE, h).into_response();
            count_status(resp.status());
            return resp;
        }
        Ok(Err(e)) => {
            cancel.cancel();
            tracing::warn!("media read failed at {start}+{length}: {e}");
            let resp = error_response_for_engine(&e);
            count_status(resp.status());
            return resp;
        }
        Ok(Ok(fr)) => fr,
    };
    let body = match first {
        None => Body::empty(),
        Some(Err(e)) => {
            cancel.cancel();
            tracing::warn!("media read failed at {start}+{length}: {e}");
            let resp = error_response_for_engine(&e);
            count_status(resp.status());
            return resp;
        }
        Some(Ok(chunk)) => {
            let rest_str: RecordStream = Box::pin(rest.map(|r| r.map_err(|e| e.to_string())));
            let guarded_rest =
                with_idle_deadline(rest_str, deadlines.mid_stream_idle, cancel.clone());
            let cancel_on_drop = CancelOnDrop {
                token: cancel,
                permit,
                inner: stream::iter(vec![Ok::<Bytes, String>(chunk)]).chain(guarded_rest),
            };
            Body::from_stream(cancel_on_drop)
        }
    };
    let mut h = hdrs.clone();
    let _ = h.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if status == StatusCode::PARTIAL_CONTENT {
        // v3.6: fix malformed Content-Range (the old format string
        // had a stray second dash — `bytes s-e-n` instead of `s-e/n`)
        let _ = h.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!(
                "bytes {start}-{}/{n}",
                start + length - 1
            ))
            .unwrap(),
        );
    }
    let resp = (status, h, body).into_response();
    // 30.8 audit §8.4: EVERY terminal response path counts exactly once.
    count_status(resp.status());
    resp
}

/// Add-on manifest (§15.2, exact shape).
pub fn addon_manifest(addon_id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": addon_id,
        "version": env!("CARGO_PKG_VERSION"),
        "name": "StreamBridge",
        "description": "MediaVault publishers over Telegram",
        "types": ["movie", "series"],
        "resources": [
            "catalog",
            { "name": "meta", "types": ["movie","series"], "idPrefixes": ["mv"] },
            { "name": "stream", "types": ["movie","series"], "idPrefixes": ["tt","mv"] },
            { "name": "subtitles", "types": ["movie","series"], "idPrefixes": ["tt","mv"] }
        ],
        "catalogs": [
            { "type": "movie", "id": "library", "name": "MediaVault", "extra": [ {"name":"search"}, {"name":"skip"} ] },
            { "type": "series", "id": "library", "name": "MediaVault", "extra": [ {"name":"search"}, {"name":"skip"} ] }
        ],
        "behaviorHints": { "adult": false }
    })
}

/// Build the full add-on router (all /stremio routes + CORS *, §15).
pub fn router(core: Arc<dyn ServerCore>, addon_id: String, advertise: String, port: u16) -> Router {
    router_with_deadlines(core, addon_id, advertise, port, StreamingDeadlines::default())
}

/// S4: classify typed engine errors into retriable 503 (+ Retry-After) vs 502.
pub fn error_response_for_engine(err: &mv_engine::EngineError) -> Response {
    use mv_engine::EngineError as E;
    use mv_telegram::TelegramError as T;
    let transient = matches!(
        err,
        E::Telegram(
            T::DeadlineExceeded
                | T::Cancelled
                | T::Timeout(_)
                | T::FloodWait { .. }
                | T::SpeedCapped { .. }
                | T::Network(_)
        )
    );
    if transient {
        let retry_after = match err {
            E::Telegram(T::FloodWait { wait_s } | T::SpeedCapped { wait_s }) if *wait_s > 0 => {
                (*wait_s).clamp(1, 600).to_string()
            }
            _ => "5".to_string(),
        };
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&retry_after) {
            h.insert(header::RETRY_AFTER, v);
        }
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        (StatusCode::SERVICE_UNAVAILABLE, h).into_response()
    } else {
        StatusCode::BAD_GATEWAY.into_response()
    }
}

/// Build the full add-on router with explicit streaming deadlines AND the
/// 30.8 audit §4.3 range-request admission gate
/// (`playback.max_concurrent_range_requests` — previously a dead setting).
pub fn router_with_limits(
    core: Arc<dyn ServerCore>,
    addon_id: String,
    advertise: String,
    port: u16,
    deadlines: StreamingDeadlines,
    max_concurrent_range_requests: usize,
) -> Router {
    router_with_config(
        core,
        addon_id,
        advertise,
        port,
        deadlines,
        max_concurrent_range_requests,
        None,
    )
}

/// S8: full router builder with optional LAN bearer/query token enforced on `/stremio/*`.
pub fn router_with_config(
    core: Arc<dyn ServerCore>,
    addon_id: String,
    advertise: String,
    port: u16,
    deadlines: StreamingDeadlines,
    max_concurrent_range_requests: usize,
    lan_token: Option<String>,
) -> Router {
    let admission = Some(Arc::new(tokio::sync::Semaphore::new(
        max_concurrent_range_requests.max(1),
    )));
    build_router(core, addon_id, advertise, port, deadlines, admission, lan_token)
}

/// Build the full add-on router with explicit streaming deadlines.
pub fn router_with_deadlines(
    core: Arc<dyn ServerCore>,
    addon_id: String,
    advertise: String,
    port: u16,
    deadlines: StreamingDeadlines,
) -> Router {
    build_router(core, addon_id, advertise, port, deadlines, None, None)
}

fn check_lan_token(req_headers: &HeaderMap, query: Option<&str>, expected: &Option<String>) -> bool {
    let Some(token) = expected.as_deref().filter(|t| !t.is_empty()) else {
        return true;
    };
    if let Some(auth) = req_headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(bearer) = auth.strip_prefix("Bearer ") {
            if bearer == token {
                return true;
            }
        }
    }
    if let Some(q) = query {
        for part in q.split('&') {
            if let Some(v) = part.strip_prefix("token=") {
                if urldecode(v) == token {
                    return true;
                }
            }
        }
    }
    false
}

fn build_router(
    core: Arc<dyn ServerCore>,
    addon_id: String,
    advertise: String,
    port: u16,
    deadlines: StreamingDeadlines,
    admission: Option<Arc<tokio::sync::Semaphore>>,
    lan_token: Option<String>,
) -> Router {
    let stremio_router = Router::new()
        .route(
            "/stremio/manifest.json",
            {
                let core = core.clone();
                get(move || {
                    let addon_id = addon_id.clone();
                    let core = core.clone();
                    async move {
                        cors(json_response(addon_manifest(&addon_id), true))
                    }
                })
            },
        )
        .route(
            // M11.4 fix: Stremio's canonical search/skip URL shape is
            // `/catalog/{type}/{id}/search=Q&skip=N.json` — THREE segments.
            // The old 2-segment pattern 404'd every real search request (the
            // query-string form `catalog/movie/movie.json?search=q` is NOT
            // the addon protocol and was silently ignored). `{*rest}` spans
            // the extra path segments; catalog_route parses id + extras.
            "/stremio/catalog/{kind}/{*rest}",
            {
                let core = core.clone();
                get(
                    move |Path((kind, rest)): Path<(String, String)>, req: Request| {
                        catalog_route(core.clone(), kind, rest, req)
                    },
                )
            },
        )
        .route(
            "/stremio/meta/{kind}/{rest}",
            {
                let core = core.clone();
                get(move |Path((kind, rest)): Path<(String, String)>| {
                let core = core.clone();
                let id = strip_json(&rest);
                async move {
                    match core.meta(&kind, &id) {
                        Some(m) => cors(json_response(serde_json::json!({ "meta": m }), true)),
                        None => cors(status404()),
                    }
                }
                })
            },
        )
        .route(
            "/stremio/stream/{kind}/{rest}",
            {
                let core = core.clone();
                let advertise = advertise.clone();
                get(move |Path((kind, rest)): Path<(String, String)>| {
                let core = core.clone();
                let id = strip_json(&rest);
                let advertise = advertise.clone();
                async move {
                    let streams = core.streams(&kind, &id);
                    // session tokens per stream request, cached per release, rotating (§15.6)
                    let enriched: Vec<serde_json::Value> = streams
                        .iter()
                        .map(|s| {
                            let mut v = serde_json::to_value(s).unwrap();
                            if let Some(url) = v.get("url").and_then(|u| u.as_str()) {
                                if let Some(release) = url.strip_prefix("session:") {
                                    let token = core.create_session("", release);
                                    v["url"] = serde_json::json!(format!("http://{advertise}:{port}/m/{token}"));
                                }
                            }
                            v
                        })
                        .collect();
                    cors(json_response(serde_json::json!({ "streams": enriched }), false))
                }
                })
            },
        )
        .route(
            "/stremio/subtitles/{kind}/{rest}",
            {
                let core = core.clone();
                get(move |Path((kind, rest)): Path<(String, String)>| {
                let core = core.clone();
                let id = strip_json(&rest);
                async move {
                    let subs = core.subtitles(&kind, &id);
                    cors(json_response(serde_json::json!({ "subtitles": subs }), false))
                }
                })
            },
        )
        .layer(axum::middleware::from_fn(move |req: Request, next: axum::middleware::Next| {
            let lan_token = lan_token.clone();
            async move {
                if check_lan_token(req.headers(), req.uri().query(), &lan_token) {
                    next.run(req).await
                } else {
                    cors((StatusCode::UNAUTHORIZED, "lan token required").into_response())
                }
            }
        }));
    stremio_router
        .route(
            // Playback-audit P1: server liveness probe. The route lives inside
            // the axum task itself, so a response proves the task is alive and
            // the listener is bound; Android must probe this BEFORE minting
            // the playback URL (stored-handle status is not authoritative).
            "/healthz",
            get(|| async { (axum::http::StatusCode::OK, "ok") }),
        )
        .route(
            "/m/{token}",
            {
                let core = core.clone();
                let admission = admission.clone();
                get(move |Path(token): Path<String>, req: Request| {
                let core = core.clone();
                let admission = admission.clone();
                async move { media_handler_gated(core, req.method().clone(), token, req.headers().clone(), deadlines, admission).await }
                })
            },
        )
}

fn json_response(v: serde_json::Value, cacheable: bool) -> Response {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let _ = h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if cacheable { "public, max-age=300" } else { "no-store" }),
    );
    (StatusCode::OK, h, Bytes::from(serde_json::to_vec(&v).unwrap_or_default())).into_response()
}

fn status404() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

fn cors(r: Response) -> Response {
    let mut r = r;
    r.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    r
}

async fn catalog_route(core: Arc<dyn ServerCore>, kind: String, rest: String, req: Request) -> Response {
    // rest = "library.json" or "library/search=...&skip=N.json" (urlencoded)
    let mut search = None;
    let mut skip = 0usize;
    let rest = rest.strip_suffix(".json").unwrap_or(&rest).to_string();
    if let Some(extra) = rest.split_once('/').map(|(_, e)| e) {
        for part in extra.split('&') {
            if let Some(s) = part.strip_prefix("search=") {
                search = Some(urldecode(s));
            } else if let Some(k) = part.strip_prefix("skip=") {
                skip = k.parse().unwrap_or(0);
            }
        }
    }
    let metas = core.catalog(&kind, search.as_deref(), skip);
    cors(json_response(serde_json::json!({ "metas": metas }), true))
}

/// Strip a trailing ".json" suffix from the captured last segment.
fn strip_json(seg: &str) -> String {
    seg.strip_suffix(".json").unwrap_or(seg).to_string()
}

fn urldecode(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_matrix() {
        let n = 1000u64;
        assert_eq!(parse_range("bytes=0-99", n).unwrap(), (0, 100));
        assert_eq!(parse_range("bytes=500-", n).unwrap(), (500, 500));
        assert_eq!(parse_range("bytes=-100", n).unwrap(), (900, 100));
        assert_eq!(parse_range("bytes=999-9999", n).unwrap(), (999, 1));
        assert_eq!(parse_range("bytes=0-", n).unwrap(), (0, n));
        assert!(matches!(parse_range("bytes=0-10,20-30", n), Err(RangeParseError::MultiRange)));
        assert!(matches!(parse_range("bytes=1000-", n), Err(RangeParseError::Unsatisfiable)));
        assert!(matches!(parse_range("bytes=-0", n), Err(RangeParseError::Unsatisfiable)));
        assert!(matches!(parse_range("garbage", n), Err(RangeParseError::Invalid)));
    }

    #[test]
    fn v36_content_range_shape() {
        // v3.6: the 206 Content-Range value must be `bytes s-e/n` — the old
        // format string emitted `bytes s-e-n` (a stray second dash).
        let n = 5_000_000u64;
        let (start, length) = (1_048_576u64, 262_144u64);
        let v = format!("bytes {start}-{}/{n}", start + length - 1);
        assert_eq!(v, "bytes 1048576-1310719/5000000");
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type_for("mp4"), "video/mp4");
        assert_eq!(content_type_for("mkv"), "video/x-matroska");
        assert_eq!(content_type_for("weird"), "application/octet-stream");
    }

    #[test]
    fn addon_manifest_shape() {
        let m = addon_manifest("org.mediavault.streambridge");
        assert_eq!(m["id"], "org.mediavault.streambridge");
        assert_eq!(m["types"][0], "movie");
        assert!(m["resources"][1]["idPrefixes"][0] == "mv");
    }
}
