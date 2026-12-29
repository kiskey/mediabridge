//! NIP-01 filter + transport trait shapes (SRD §8.3, frozen).

use crate::event::NostrEvent;
use crate::error::NostrError;
use async_trait::async_trait;
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// A single-letter tag filter (`"#t"`, `"#d"`); values match the FIRST tag value
/// only, exactly as relays index them (NIP-01).
#[derive(Debug, Clone, Default)]
pub struct NostrFilter {
    pub kinds: Vec<u32>,
    pub authors: Vec<String>,
    pub tag_name: Option<char>,
    pub tag_values: Vec<String>,
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub limit: Option<usize>,
}

impl NostrFilter {
    pub fn to_json(&self) -> serde_json::Value {
        let mut f = json!({});
        if !self.kinds.is_empty() {
            f["kinds"] = json!(self.kinds);
        }
        if !self.authors.is_empty() {
            f["authors"] = json!(self.authors);
        }
        if let (Some(name), false) = (self.tag_name, self.tag_values.is_empty()) {
            f[format!("#{}", name)] = json!(self.tag_values);
        }
        if let Some(s) = self.since {
            f["since"] = json!(s);
        }
        if let Some(u) = self.until {
            f["until"] = json!(u);
        }
        if let Some(l) = self.limit {
            f["limit"] = json!(l);
        }
        f
    }

    /// NIP-01 filter evaluation (client side for the mock relay).
    pub fn matches(&self, ev: &NostrEvent) -> bool {
        if !self.kinds.is_empty() && !self.kinds.contains(&ev.kind) {
            return false;
        }
        if !self.authors.is_empty() && !self.authors.contains(&ev.pubkey) {
            return false;
        }
        if let (Some(name), false) = (self.tag_name, self.tag_values.is_empty()) {
            let v = match ev.tag(&name.to_string()) {
                Some(v) => v,
                None => return false,
            };
            if !self.tag_values.contains(&v.to_string()) {
                return false;
            }
        }
        if let Some(s) = self.since {
            if ev.created_at < s {
                return false;
            }
        }
        if let Some(u) = self.until {
            if ev.created_at > u {
                return false;
            }
        }
        true
    }
}

/// A relay's OK answer for an accepted event (§8.3: `["OK", id, true, msg]`).
#[derive(Debug, Clone)]
pub struct RelayAck {
    pub event_id: String,
    pub message: String,
    /// true when the message is a `duplicate:`-prefixed ack — the relay already
    /// holds the event; this counts as SUCCESS (§8.7.5 rule 3).
    pub duplicate: bool,
}

/// The transport abstraction over Nostr relays. Mock in the default build,
/// real WebSocket behind `live-nostr` (SRD §8.3).
#[async_trait]
pub trait NostrTransport: Send + Sync {
    /// Send one NIP-01 EVENT to one relay. `Ok(ack)` = `OK true`; any
    /// `OK false`, connect/timeout or protocol fault is an Err.
    async fn publish(
        &self,
        relay_url: &str,
        event: &NostrEvent,
        timeout: std::time::Duration,
        cancel: CancellationToken,
    ) -> Result<RelayAck, NostrError>;

    /// REQ one relay, collect EVENT frames until EOSE or the read timeout,
    /// then CLOSE. Returns RAW events — verification happens in verify.rs so
    /// tests can inject malformed ones.
    async fn query(
        &self,
        relay_url: &str,
        filter: &NostrFilter,
        read_timeout: std::time::Duration,
        cancel: CancellationToken,
    ) -> Result<Vec<NostrEvent>, NostrError>;
}

