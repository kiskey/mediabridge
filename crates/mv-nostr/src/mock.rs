//! The in-memory mock Nostr relay fabric (SRD §8.3, §9.7 pattern): true NIP-01
//! relay semantics — id + Schnorr verification on receipt, `["OK", id, ok,
//! msg]` answers with the standard prefixes, parameterized-replaceable
//! replacement by `(kind, pubkey, d)`, filter evaluation, EOSE semantics, and
//! injected faults (relay down, slow relay, raw-event injection for negative
//! tests). Relays are addressed by name (`mock://<name>`) so the publisher and
//! the consumer in one test share the same store.

use crate::event::NostrEvent;
use crate::error::NostrError;
use crate::transport::NostrFilter;
use crate::keys::schnorr_verify;
use crate::transport::{NostrTransport, RelayAck};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone)]
struct RelayState {
    /// Parameterized-replaceable store: `(kind, pubkey, d)` → latest event.
    addressable: HashMap<(u32, String, String), NostrEvent>,
    /// Plain store by id (non-addressable kinds; the mock keeps both).
    by_id: HashMap<String, NostrEvent>,
    down: bool,
    slow_ms: u64,
}

#[derive(Clone, Default)]
pub struct MockNostrFabric {
    st: Arc<Mutex<HashMap<String, RelayState>>>,
    /// Counters of rejected events per relay (observability in tests).
    rejected: Arc<Mutex<HashMap<String, u64>>>,
}

impl MockNostrFabric {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self, relay: &str) -> RelayState {
        self.st.lock().unwrap().entry(relay.to_string()).or_default().clone()
    }

    fn with_state<T>(&self, relay: &str, f: impl FnOnce(&mut RelayState) -> T) -> T {
        let mut map = self.st.lock().unwrap();
        let rs = map.entry(relay.to_string()).or_default();
        f(rs)
    }

    /// Injected fault: relay refuses all connections (§21.10 failover tests).
    pub fn set_down(&self, relay: &str, down: bool) {
        let name = relay.strip_prefix("mock://").unwrap_or(relay).to_string();
        self.with_state(&name, |rs| rs.down = down);
    }

    /// Injected fault: every operation on this relay stalls `ms` milliseconds.
    pub fn set_slow(&self, relay: &str, ms: u64) {
        self.with_state(relay, |rs| rs.slow_ms = ms);
    }

    /// Test backdoor: store an event WITHOUT verification (malformed-event
    /// negative tests, §21.10). Returns the event id as stored by id.
    pub fn inject_raw(&self, relay: &str, ev: NostrEvent) {
        let relay = relay.strip_prefix("mock://").unwrap_or(relay).to_string();
        self.with_state(&relay, |rs| {
            if ev.kind >= 30000 && ev.kind < 40000 {
                let d = ev.d_tag().unwrap_or("").to_string();
                rs.addressable.insert((ev.kind, ev.pubkey.clone(), d), ev.clone());
            }
            rs.by_id.insert(ev.id.clone(), ev);
        });
    }

    pub fn relay_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.st.lock().unwrap().keys().cloned().collect();
        v.sort();
        v
    }

    pub fn rejected_count(&self, relay: &str) -> u64 {
        let name = relay.strip_prefix("mock://").unwrap_or(relay);
        self.rejected.lock().unwrap().get(name).copied().unwrap_or(0)
    }

    /// Every stored event on one relay (diagnostics/tests).
    pub fn all_events(&self, relay: &str) -> Vec<NostrEvent> {
        let name = relay.strip_prefix("mock://").unwrap_or(relay);
        self.state(name).by_id.into_values().collect()
    }

    fn slow(&self, relay: &str) {
        let ms = self.state(relay).slow_ms;
        if ms > 0 {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    /// NIP-01 receipt semantics shared by publish().
    fn accept(&self, relay: &str, ev: &NostrEvent) -> Result<RelayAck, NostrError> {
        let wire = ev.wire_size();
        if wire > crate::event::MAX_EVENT_BYTES {
            self.bump_rejected(relay);
            return Err(NostrError::Rejected {
                relay: relay.into(),
                code: "invalid".into(),
                detail: format!("event too large: {wire}"),
            });
        }
        let id_bytes = match hex::decode(&ev.id) {
            Ok(b) if b.len() == 32 => b,
            _ => {
                self.bump_rejected(relay);
                return Err(NostrError::Rejected { relay: relay.into(), code: "invalid".into(), detail: "malformed id".into() });
            }
        };
        if ev.compute_id() != ev.id {
            self.bump_rejected(relay);
            return Err(NostrError::Rejected { relay: relay.into(), code: "invalid".into(), detail: "id mismatch".into() });
        }
        let sig_bytes = match hex::decode(&ev.sig) {
            Ok(b) if b.len() == 64 => b,
            _ => {
                self.bump_rejected(relay);
                return Err(NostrError::Rejected { relay: relay.into(), code: "invalid".into(), detail: "malformed sig".into() });
            }
        };
        let msg32: [u8; 32] = id_bytes.as_slice().try_into().expect("32 bytes");
        if schnorr_verify(&ev.pubkey, &msg32, &sig_bytes.as_slice().try_into().expect("64 bytes")).is_err() {
            self.bump_rejected(relay);
            return Err(NostrError::Rejected { relay: relay.into(), code: "invalid".into(), detail: "bad signature".into() });
        }
        if self.state(relay).by_id.contains_key(&ev.id) {
            return Ok(RelayAck { event_id: ev.id.clone(), message: "duplicate: already have".into(), duplicate: true });
        }
        self.with_state(relay, |rs| {
            if ev.kind >= 30000 && ev.kind < 40000 {
                let d = ev.d_tag().unwrap_or("").to_string();
                rs.addressable.insert((ev.kind, ev.pubkey.clone(), d), ev.clone());
            }
            rs.by_id.insert(ev.id.clone(), ev.clone());
        });
        Ok(RelayAck { event_id: ev.id.clone(), message: String::new(), duplicate: false })
    }

    fn bump_rejected(&self, relay: &str) {
        *self.rejected.lock().unwrap().entry(relay.to_string()).or_insert(0) += 1;
    }

    fn eval_query(&self, relay: &str, filter: &NostrFilter) -> Vec<NostrEvent> {
        let st = self.state(relay);
        // Addressable kinds return ONLY the latest per (kind, pubkey, d) —
        // NIP-01 replaceable semantics (§8.7.2).
        if filter.kinds.iter().all(|k| (30000..40000).contains(k)) && !filter.kinds.is_empty() {
            let mut evs: Vec<NostrEvent> = st.addressable.into_values().filter(|e| filter.matches(e)).collect();
            evs.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
            if let Some(l) = filter.limit {
                evs.truncate(l);
            }
            return evs;
        }
        let mut evs: Vec<NostrEvent> = st.by_id.into_values().filter(|e| filter.matches(e)).collect();
        evs.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        if let Some(l) = filter.limit {
            evs.truncate(l);
        }
        evs
    }
}

#[async_trait]
impl NostrTransport for MockNostrFabric {
    async fn publish(
        &self,
        relay_url: &str,
        event: &NostrEvent,
        _timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<RelayAck, NostrError> {
        let name = relay_url.strip_prefix("mock://").unwrap_or(relay_url).to_string();
        if cancel.is_cancelled() {
            return Err(NostrError::Cancelled);
        }
        if self.state(&name).down {
            return Err(NostrError::Network { relay: name, detail: "connection refused (fault)".into() });
        }
        let fabric = self.clone();
        let name2 = name.clone();
        tokio::task::spawn_blocking(move || fabric.slow(&name2))
            .await
            .map_err(|e| NostrError::Io(e.to_string()))?;
        self.accept(&name, event)
    }

    async fn query(
        &self,
        relay_url: &str,
        filter: &NostrFilter,
        _read_timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Vec<NostrEvent>, NostrError> {
        let name = relay_url.strip_prefix("mock://").unwrap_or(relay_url).to_string();
        if cancel.is_cancelled() {
            return Err(NostrError::Cancelled);
        }
        if self.state(&name).down {
            return Err(NostrError::Network { relay: name, detail: "connection refused (fault)".into() });
        }
        let fabric = self.clone();
        let name2 = name.clone();
        tokio::task::spawn_blocking(move || fabric.slow(&name2))
            .await
            .map_err(|e| NostrError::Io(e.to_string()))?;
        Ok(self.eval_query(&name, filter))
    }
}

/// Test helper: a stable fake pubkey for raw injections.
pub fn fake_pubkey(seed: u8) -> String {
    hex::encode(Sha256::digest([seed; 32]))
}

static GLOBAL_FABRIC: std::sync::OnceLock<MockNostrFabric> = std::sync::OnceLock::new();

impl MockNostrFabric {
    /// Process-global fabric so the "publisher" and "consumer" halves of one
    /// process (tests, and default-build CLI runs) share the same relay store.
    pub fn global() -> &'static MockNostrFabric {
        GLOBAL_FABRIC.get_or_init(MockNostrFabric::new)
    }

    /// Reset all relay state (test isolation between scenarios).
    pub fn reset_all(&self) {
        self.st.lock().unwrap().clear();
        self.rejected.lock().unwrap().clear();
    }
}

/// Transport selection (§8.3.1): `mock://` relay names → the process-global
/// mock fabric; otherwise the real WebSocket client under `live-nostr`
/// (without the feature, wss:// targets are a clean error).
pub fn transport_for(relays: &[String]) -> Result<std::sync::Arc<dyn crate::transport::NostrTransport>, String> {
    let all_mock = !relays.is_empty() && relays.iter().all(|r| r.starts_with("mock://"));
    if all_mock {
        return Ok(std::sync::Arc::new(MockNostrFabric::global().clone()));
    }
    #[cfg(feature = "live-nostr")]
    {
        return Ok(std::sync::Arc::new(crate::live::LiveNostrTransport::new()));
    }
    #[cfg(not(feature = "live-nostr"))]
    {
        let _ = relays;
        Err("wss:// relays require --features live-nostr".to_string())
    }
}

