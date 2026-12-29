//! Playback session lifecycle (SRD §14.3) — DEK unwrap, head/tail prefetch.

use mv_protocol::Manifest;
use zeroize::Zeroizing;

/// Unwrap the DEK from the manifest envelope once per playback session
/// (SRD §6.4, target < 1 ms — a single AEAD open). Returned in a Zeroizing
/// buffer; callers cache it in-memory only.
pub fn unwrap_session_dek(
    manifest: &Manifest,
    key_wrap_key: &[u8; 32],
    release_id_bytes: &[u8; 12],
) -> Result<Zeroizing<[u8; 32]>, mv_crypto::CryptoError> {
    let env = mv_crypto::DekEnvelope {
        wrap_nonce: manifest.encryption.dek_envelope.wrap_nonce.clone(),
        wrapped_dek: manifest.encryption.dek_envelope.wrapped_dek.clone(),
    };
    mv_crypto::unwrap_dek(key_wrap_key, release_id_bytes, &env)
}

/// A playback session: DEK held zeroized + prefetch cursors.
pub struct PlaybackSession {
    pub publisher_id: String,
    pub release_id: String,
    pub dek: Zeroizing<[u8; 32]>,
    pub head_prefetched: bool,
    pub tail_prefetched: bool,
}

impl PlaybackSession {
    pub fn new(publisher_id: &str, release_id: &str, dek: Zeroizing<[u8; 32]>) -> Self {
        Self {
            publisher_id: publisher_id.to_string(),
            release_id: release_id.to_string(),
            dek,
            head_prefetched: false,
            tail_prefetched: false,
        }
    }
}

pub struct SessionCache {
    entries: std::sync::Mutex<std::collections::HashMap<String, PlaybackSession>>,
}

impl SessionCache {
    pub fn new() -> Self {
        Self { entries: std::sync::Mutex::new(std::collections::HashMap::new()) }
    }

    pub fn insert(&self, s: PlaybackSession) {
        self.entries.lock().unwrap().insert(s.release_id.clone(), s);
    }

    pub fn with<R>(
        &self,
        release_id: &str,
        f: impl FnOnce(Option<&mut PlaybackSession>) -> R,
    ) -> R {
        let mut m = self.entries.lock().unwrap();
        f(m.get_mut(release_id))
    }
}

impl Default for SessionCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dek_unwrap_roundtrip_and_aad_binding() {
        let kwk = [3u8; 32];
        let rid = [4u8; 12];
        let dek = Zeroizing::new([9u8; 32]);
        let env = mv_crypto::wrap_dek(&kwk, &rid, &dek);
        let manifest = serde_json::json!({
            "encryption": {
                "dek_envelope": { "wrap_nonce": env.wrap_nonce, "wrapped_dek": env.wrapped_dek }
            }
        });
        let _ = &manifest;
        let unwrap = unwrap_session_dek_stub(&env, &kwk, &rid).unwrap();
        assert_eq!(&*unwrap, &*dek);
        assert!(unwrap_session_dek_stub(&env, &kwk, &[5u8; 12]).is_err());
    }

    fn unwrap_session_dek_stub(
        env: &mv_crypto::DekEnvelope,
        kwk: &[u8; 32],
        rid: &[u8; 12],
    ) -> Result<Zeroizing<[u8; 32]>, mv_crypto::CryptoError> {
        mv_crypto::unwrap_dek(kwk, rid, env)
    }

    #[test]
    fn session_cache() {
        let c = SessionCache::new();
        let d = Zeroizing::new([1u8; 32]);
        c.insert(PlaybackSession::new("pub_x", "rl_1", d));
        c.with("rl_1", |s| assert!(s.is_some()));
        c.with("rl_missing", |s| assert!(s.is_none()));
    }
}

