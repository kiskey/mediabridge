//! Real NIP-01 relay client over WebSocket (`live-nostr` feature, SRD §8.3).
//! One pooled connection per operation; JSON frames per NIP-01; rustls TLS.
//!
//! Live-verify rules (M11): read-only against public relays is safe to run
//! automatically; PUBLISHING to public relays is an operator decision and is
//! never performed by tests.

use crate::error::NostrError;
use crate::event::NostrEvent;
use crate::transport::NostrFilter;
use crate::transport::{NostrTransport, RelayAck};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct LiveNostrTransport {
    /// Backoff between reconnect attempts inside one operation (ms).
    pub retry_delay_ms: u64,
}

impl LiveNostrTransport {
    pub fn new() -> Self {
        Self { retry_delay_ms: 250 }
    }
}

impl Default for LiveNostrTransport {
    fn default() -> Self {
        Self::new()
    }
}

fn ws_error(relay: &str, e: impl std::fmt::Display) -> NostrError {
    NostrError::Network { relay: relay.to_string(), detail: e.to_string() }
}

async fn connect_ws(relay: &str) -> Result<
    tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    NostrError,
> {
    let (ws, _resp) = connect_async(relay).await.map_err(|e| ws_error(relay, e))?;
    Ok(ws)
}

async fn timed<F, T>(dur: std::time::Duration, relay: &str, phase: &'static str, f: F) -> Result<T, NostrError>
where
    F: std::future::Future<Output = Result<T, NostrError>>,
{
    tokio::time::timeout(dur, f)
        .await
        .map_err(|_| NostrError::Timeout { relay: relay.to_string(), phase })?
}

#[async_trait]
impl NostrTransport for LiveNostrTransport {
    async fn publish(
        &self,
        relay_url: &str,
        event: &NostrEvent,
        timeout: std::time::Duration,
        _cancel: CancellationToken,
    ) -> Result<RelayAck, NostrError> {
        let mut ws = timed(timeout, relay_url, "connect", connect_ws(relay_url)).await?;
        let frame = json!(["EVENT", serde_json::to_value(event).map_err(|e| ws_error(relay_url, e))?]).to_string();
        timed(timeout, relay_url, "send", async { ws.send(Message::Text(frame.into())).await.map_err(|e| ws_error(relay_url, e)) }).await?;
        loop {
            let msg = timed(timeout, relay_url, "await-ok", async {
                match ws.next().await {
                    Some(Ok(m)) => Ok(m),
                    Some(Err(e)) => Err(ws_error(relay_url, e)),
                    None => Err(ws_error(relay_url, "connection closed before OK")),
                }
            })
            .await?;
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => return Err(ws_error(relay_url, "relay closed connection")),
                _ => continue,
            };
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| ws_error(relay_url, e))?;
            if v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) == Some("OK") {
                let accepted = v.get(2).and_then(|x| x.as_bool()).unwrap_or(false);
                let message = v.get(3).and_then(|x| x.as_str()).unwrap_or("").to_string();
                let id = v.get(1).and_then(|x| x.as_str()).unwrap_or("").to_string();
                return if accepted {
                    Ok(RelayAck { event_id: id, duplicate: message.starts_with("duplicate:"), message })
                } else {
                    let (code, detail) = message.split_once(':').unwrap_or(("error", &message));
                    Err(NostrError::Rejected { relay: relay_url.into(), code: code.to_string(), detail: detail.trim().to_string() })
                };
            }
            // NOTICE / EVENT / EOSE frames before the OK are skipped.
        }
    }

    async fn query(
        &self,
        relay_url: &str,
        filter: &NostrFilter,
        read_timeout: std::time::Duration,
        cancel: CancellationToken,
    ) -> Result<Vec<NostrEvent>, NostrError> {
        let mut ws = timed(read_timeout, relay_url, "connect", connect_ws(relay_url)).await?;
        let sub = format!("mv{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0));
        let frame = json!(["REQ", sub, filter.to_json()]).to_string();
        timed(read_timeout, relay_url, "send", async { ws.send(Message::Text(frame.into())).await.map_err(|e| ws_error(relay_url, e)) }).await?;
        let mut out = Vec::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(read_timeout) => break, // EOSE may never come on public relays
                msg = ws.next() => {
                    let msg = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => return Err(ws_error(relay_url, e)),
                        None => break,
                    };
                    let text = match msg {
                        Message::Text(t) => t.to_string(),
                        Message::Ping(_) | Message::Pong(_) => continue,
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| ws_error(relay_url, e))?;
                    let arr = match v.as_array() { Some(a) => a.clone(), None => continue };
                    match arr.first().and_then(|x| x.as_str()) {
                        Some("EVENT") => {
                            if let Some(evv) = arr.get(2) {
                                let ev: NostrEvent = serde_json::from_value(evv.clone()).map_err(|e| ws_error(relay_url, e))?;
                                out.push(ev);
                                if out.len() >= filter.limit.unwrap_or(500).max(1) {
                                    break;
                                }
                            }
                        }
                        Some("EOSE") => break,
                        Some("CLOSED") | Some("NOTICE") => continue,
                        _ => continue,
                    }
                }
            }
        }
        let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            let close = json!(["CLOSE", sub]).to_string();
            let _ = ws.send(Message::Text(close.into())).await;
        }).await;
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// M11.1 (SRD v3.5 §8.7.6 rule 2): persistent SUBSCRIPTION listener. One task
// per relay keeps a NIP-01 SUB open, forwards matching EVENT frames over a
// channel and reconnects with a `since` cursor on drop — turning fabric
// discovery from poll-cadence into near-realtime while the poll cycle stays
// as the correctness fallback.
// ---------------------------------------------------------------------------

/// Events seen on a persistent subscription, ready for the consumer to verify.
pub type UpdateRx = tokio::sync::mpsc::UnboundedReceiver<NostrEvent>;

/// Per-listener event-ID dedup capacity (v3.6 SB-105). Beyond this the set
/// is simply cleared — correctness never depends on it, only duplicate
/// suppression within the reconnect overlap window.
const SEEN_EVENT_CAP: usize = 8192;

/// Keep ONE subscription open on ONE relay until `cancel` fires. Reconnects
/// with backoff and an OVERLAPPING `since` cursor (v3.6 SB-105, review §5):
/// `since = now - overlap_secs` — never `since = now`, which silently drops
/// every event published between the disconnect and the reconnect. Events
/// re-delivered inside the overlap are suppressed by event-id dedup, so the
/// consumer sees each event exactly once without losing the outage window.
/// Errors are logged, never fatal (§18.2). Synchronous: spawns the listener
/// task and returns its receiver at once.
pub fn subscribe_updates(
    relay: String,
    filter: NostrFilter,
    retry_delay_ms: u64,
    overlap_secs: u64,
    cancel: CancellationToken,
) -> UpdateRx {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut backoff = retry_delay_ms.max(250);
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut first_attempt = true;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            // Cursor (v3.6 SB-105): the first connect uses the caller's filter
            // (may carry the PERSISTED consumer cursor minus overlap — see
            // streambridge nostr.rs); every RECONNECT uses
            // `since = now - overlap_secs`, covering the outage window.
            let mut cur = filter.clone();
            if !first_attempt {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                cur.since = Some(now.saturating_sub(overlap_secs));
            }
            first_attempt = false;
            let sub = format!("mvsub{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0));
            match connect_ws(&relay).await {
                Ok(mut ws) => {
                    backoff = retry_delay_ms.max(250);
                    let frame = json!(["REQ", sub, cur.to_json()]).to_string();
                    if ws.send(Message::Text(frame.into())).await.is_err() {
                        continue; // reconnect below
                    }
                    loop {
                        tokio::select! {
                            _ = cancel.cancelled() => {
                                let _ = tokio::time::timeout(std::time::Duration::from_millis(300), async {
                                    let _ = ws.send(Message::Text(json!(["CLOSE", sub]).to_string().into())).await;
                                }).await;
                                return;
                            }
                            msg = ws.next() => {
                                let msg = match msg {
                                    Some(Ok(m)) => m,
                                    Some(Err(_)) | None => break, // reconnect below
                                    Some(Ok(Message::Close(_))) => break,
                                };
                                let text = match msg {
                                    Message::Text(t) => t.to_string(),
                                    Message::Ping(_) | Message::Pong(_) => continue,
                                    _ => continue,
                                };
                                let v: serde_json::Value = match serde_json::from_str(&text) {
                                    Ok(v) => v,
                                    Err(_) => continue,
                                };
                                let arr = match v.as_array() { Some(a) => a.clone(), None => continue };
                                if arr.first().and_then(|x| x.as_str()) == Some("EVENT") {
                                    if let Some(evv) = arr.get(2) {
                                        match serde_json::from_value::<NostrEvent>(evv.clone()) {
                                            Ok(ev) => {
                                                // v3.6 SB-105: dedup by event id — the
                                                // overlap window deliberately re-delivers
                                                // events; the consumer must see each once.
                                                if seen.contains(&ev.id) {
                                                    continue;
                                                }
                                                if seen.len() >= SEEN_EVENT_CAP {
                                                    seen.clear();
                                                }
                                                seen.insert(ev.id.clone());
                                                let _ = tx.send(ev);
                                            }
                                            Err(_) => continue,
                                        }
                                    }
                                }
                                // EOSE is NOT terminal here — the SUB stays open.
                            }
                        }
                    }
                }
                Err(_) => { /* fall through to backoff */ }
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(backoff)) => {}
            }
            backoff = (backoff * 2).min(30_000);
        }
    });
    rx
}

