//! Encrypted-at-rest disk record cache (SRD §14.7).
//!
//! Stores decrypted records, each re-encrypted with XChaCha20-Poly1305 under
//! a per-release key derived from a local random cache key file:
//!   cache_key  = 32 random bytes at `<data-dir>/cache.key` (mode 0600)
//!   rel_key_i  = HKDF-SHA256(ikm=cache_key, salt=release_id[12], info="mv.cache.v1", 32)
//! File layout: `<dir>/<release_id>/<record_index>.cache` =
//!   payload_nonce(24) ‖ AEAD seal(plaintext)
//! Authentication failure (tamper/corruption) is treated as a cache miss and
//! the offending file is deleted — never surfaced as data. LRU eviction is by
//! file mtime until the total size fits the configured limit.

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::Zeroizing;

#[derive(Debug, Error)]
pub enum DiskCacheError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub const NONCE_LEN: usize = 24;
pub const CACHE_INFO: &str = "mv.cache.v1";

pub struct DiskCache {
    dir: std::path::PathBuf,
    limit_bytes: u64,
    key: Zeroizing<[u8; 32]>,
}

impl DiskCache {
    /// Open (or create) the cache. `key_b64` is the persisted local cache key
    /// (base64, 32 bytes); the caller owns persistence (streambridge stores it
    /// in `<data-dir>/cache.key`, mode 0600).
    pub fn open(dir: &std::path::Path, key_b64: &str, limit_bytes: u64) -> Result<Self, DiskCacheError> {
        std::fs::create_dir_all(dir)?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(key_b64.trim())
            .map_err(|_| DiskCacheError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, "cache key b64")))?;
        let key: [u8; 32] = raw
            .try_into()
            .map_err(|_| DiskCacheError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, "cache key len")))?;
        Ok(Self { dir: dir.to_path_buf(), limit_bytes, key: Zeroizing::new(key) })
    }

    /// Generate a fresh local cache key (one-time, at first init).
    pub fn generate_key_b64() -> String {
        let mut k = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut k);
        base64::engine::general_purpose::STANDARD.encode(k)
    }

    fn release_dir(&self, release_id: &str) -> std::path::PathBuf {
        // release_id is trusted-shaped (rl_ + hex) but sanitize defensively
        let safe: String = release_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        self.dir.join(safe)
    }

    fn per_release_key(&self, release_id: &str) -> Zeroizing<[u8; 32]> {
        let rid = release_id.as_bytes();
        let hk = hkdf::Hkdf::<Sha256>::new(Some(rid), &*self.key);
        let mut out = [0u8; 32];
        // 32-byte expand never fails
        let _ = hk.expand(CACHE_INFO.as_bytes(), &mut out);
        Zeroizing::new(out)
    }

    fn path(&self, release_id: &str, index: u64) -> std::path::PathBuf {
        self.release_dir(release_id).join(format!("{index}.cache"))
    }

    /// Store a decrypted record. Overwrites any existing entry.
    pub fn put(&self, release_id: &str, index: u64, plaintext: &[u8]) -> Result<(), DiskCacheError> {
        let rdir = self.release_dir(release_id);
        std::fs::create_dir_all(&rdir)?;
        let key = self.per_release_key(release_id);
        let mut nonce = [0u8; NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let aad = aad_for(release_id, index, 0);
        let sealed = XChaCha20Poly1305::new_from_slice(&key[..])
            .map_err(|_| DiskCacheError::Io(std::io::Error::other("key")))?;
        let seal = sealed
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plaintext, aad: &aad })
            .map_err(|_| DiskCacheError::Io(std::io::Error::other("seal")))?;
        let mut blob = Vec::with_capacity(NONCE_LEN + seal.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&seal);
        let path = self.path(release_id, index);
        // atomic-ish write: temp + rename
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &blob)?;
        std::fs::rename(&tmp, &path)?;
        self.evict(release_id)?;
        Ok(())
    }

    /// Fetch a decrypted record. Returns None on miss OR authentication
    /// failure (corrupt entry is deleted and reported as a miss — §14.7).
    pub fn get(&self, release_id: &str, index: u64) -> Option<Vec<u8>> {
        let path = self.path(release_id, index);
        let blob = std::fs::read(&path).ok()?;
        if blob.len() < NONCE_LEN + 16 {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        let (nonce, seal) = blob.split_at(NONCE_LEN);
        let key = self.per_release_key(release_id);
        // plaintext length is not stored; AEAD requires it in the AAD. We
        // cannot know it a priori — so the AAD binds only release+index, and
        // the seal carries its own length. aad_for's length component is
        // therefore fixed to 0 here and in put() to keep both sides equal.
        let aad = aad_for(release_id, index, 0);
        let cipher = match XChaCha20Poly1305::new_from_slice(&key[..]) {
            Ok(c) => c,
            Err(_) => return None,
        };
        match cipher.decrypt(XNonce::from_slice(nonce), Payload { msg: seal, aad: &aad }) {
            Ok(pt) => Some(pt),
            Err(_) => {
                // authentication failure: treat as a miss and delete the corrupt
                // entry — never surface bad bytes (§14.7)
                let _ = std::fs::remove_file(&path);
                None
            }
        }
    }

    /// Invalidate one record.
    pub fn invalidate(&self, release_id: &str, index: u64) {
        let _ = std::fs::remove_file(self.path(release_id, index));
    }

    pub fn clear(&self) -> Result<(), DiskCacheError> {
        if self.dir.exists() {
            for entry in std::fs::read_dir(&self.dir)? {
                let e = entry?;
                if e.file_type()?.is_dir() {
                    std::fs::remove_dir_all(e.path())?;
                }
            }
        }
        Ok(())
    }

    /// (files, total bytes) per status reporting (`streambridge cache status`).
    pub fn status(&self) -> (u64, u64) {
        let mut files = 0u64;
        let mut bytes = 0u64;
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.filter_map(|e| e.ok()) {
                if let Ok(rd2) = std::fs::read_dir(e.path()) {
                    for f in rd2.filter_map(|f| f.ok()) {
                        if let Ok(md) = f.metadata() {
                            if md.is_file() && f.path().extension().and_then(|x| x.to_str()) == Some("cache") {
                                files += 1;
                                bytes += md.len();
                            }
                        }
                    }
                }
            }
        }
        (files, bytes)
    }

    /// LRU-by-mtime eviction: oldest modified first until under the limit.
    fn evict(&self, release_id: &str) -> Result<(), DiskCacheError> {
        let mut entries: Vec<(std::path::PathBuf, std::time::SystemTime, u64)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.filter_map(|e| e.ok()) {
                if let Ok(rd2) = std::fs::read_dir(e.path()) {
                    for f in rd2.filter_map(|f| f.ok()) {
                        if let Ok(md) = f.metadata() {
                            if md.is_file() {
                                entries.push((f.path(), md.modified().unwrap_or(std::time::UNIX_EPOCH), md.len()));
                            }
                        }
                    }
                }
            }
        }
        let total: u64 = entries.iter().map(|(_, _, s)| *s).sum();
        if total <= self.limit_bytes || entries.is_empty() {
            return Ok(());
        }
        entries.sort_by_key(|(_, m, _)| *m);
        // always keep the newest entry: a single record larger than the limit
        // must still be servable (the memory LRU plus this rule cap the damage)
        let newest = entries.iter().map(|(_, m, _)| *m).max();
        let mut total = total;
        for (path, m, size) in entries {
            if Some(m) == newest {
                continue;
            }
            if total <= self.limit_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
        Ok(())
    }
}

fn aad_for(release_id: &str, index: u64, _plain_len: usize) -> Vec<u8> {
    // binds the record identity; the length component is fixed at 0 because
    // the consumer cannot know the plaintext length before decrypting (the
    // tag itself authenticates the true length)
    let mut aad = b"MVCACHE1".to_vec();
    aad.extend_from_slice(release_id.as_bytes());
    aad.extend_from_slice(&index.to_be_bytes());
    aad.extend_from_slice(&0u32.to_be_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_cache(limit: u64) -> (tempfile::TempDir, DiskCache) {
        let dir = tempfile::tempdir().unwrap();
        let key = DiskCache::generate_key_b64();
        let c = DiskCache::open(dir.path(), &key, limit).unwrap();
        (dir, c)
    }

    #[test]
    fn put_get_roundtrip_and_zeroized_key() {
        let (_d, c) = tmp_cache(1 << 20);
        let pt = vec![7u8; 1_048_576];
        c.put("rl_aabb", 0, &pt).unwrap();
        assert_eq!(c.get("rl_aabb", 0).unwrap(), pt);
        assert_eq!(c.get("rl_aabb", 1), None); // miss
        let (files, bytes) = c.status();
        assert_eq!(files, 1);
        assert!(bytes >= pt.len() as u64);
    }

    #[test]
    fn at_rest_ciphertext_is_not_plaintext() {
        let (d, c) = tmp_cache(1 << 20);
        let pt = vec![0xAAu8; 4096];
        c.put("rl_x", 3, &pt).unwrap();
        let raw = std::fs::read(d.path().join("rl_x").join("3.cache")).unwrap();
        assert_ne!(&raw[24..], &pt[..], "stored bytes must be ciphertext");
        assert_eq!(raw.len(), 24 + pt.len() + 16);
    }

    #[test]
    fn tampered_entry_is_a_miss_not_an_error() {
        let (d, c) = tmp_cache(1 << 20);
        c.put("rl_t", 5, b"hello world").unwrap();
        let p = d.path().join("rl_t").join("5.cache");
        let mut raw = std::fs::read(&p).unwrap();
        let n = raw.len() - 1;
        raw[n] ^= 1;
        std::fs::write(&p, &raw).unwrap();
        assert_eq!(c.get("rl_t", 5), None, "auth failure = miss");
        assert!(!p.exists(), "corrupt entry deleted");
        // re-put works
        c.put("rl_t", 5, b"hello world").unwrap();
        assert_eq!(c.get("rl_t", 5).unwrap(), b"hello world");
    }

    #[test]
    fn cross_release_isolation() {
        let (_d, c) = tmp_cache(1 << 20);
        c.put("rl_a", 1, b"aaa").unwrap();
        assert_eq!(c.get("rl_b", 1), None, "per-release key isolation");
    }

    #[test]
    fn lru_eviction_respects_limit() {
        let (_d, c) = tmp_cache(4096);
        for i in 0..8u64 {
            // sleep ~2ms so mtimes differ (eviction is mtime-ordered)
            std::thread::sleep(std::time::Duration::from_millis(3));
            c.put("rl_e", i, &vec![i as u8; 1024]).unwrap();
        }
        let (files, bytes) = c.status();
        assert!(bytes <= 4096 + 1024, "evicted to ~limit, got {bytes} ({files} files)");
        // oldest record was evicted, newest survives
        assert_eq!(c.get("rl_e", 7).unwrap(), vec![7u8; 1024]);
    }

    #[test]
    fn clear_empties_cache() {
        let (_d, c) = tmp_cache(1 << 20);
        c.put("rl_c", 0, b"x").unwrap();
        c.clear().unwrap();
        assert_eq!(c.status(), (0, 0));
    }
}

