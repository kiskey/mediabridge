
//! mv-identity: publisher identity creation, key rotation statements, encrypted
//! backup/restore (SRD §7).

use argon2::Argon2;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::SigningKey;
use mv_crypto::CryptoError;
use mv_protocol::{b64, unb64, ProtocolError};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupPayload {
    signing_seed_b64: String,
    catalog_secret_b64: String,
    catalog_salt_b64: String,
    key_history: Vec<KeyRotationEntry>,
}

#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("crypto: {0}")]
    Crypto(#[from] CryptoError),
    #[error("protocol: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("identity backup format invalid: {0}")]
    BadBackup(String),
    #[error("passphrase must not be empty")]
    EmptyPassphrase,
}

/// Publisher identity: Ed25519 signing key + catalog secret material (SRD §6.2, §7.1).
#[derive(Clone)]
pub struct PublisherIdentity {
    pub signing: SigningKey,
    /// 256-bit catalog secret (S). Never serialized in plaintext.
    pub catalog_secret: Zeroizing<Vec<u8>>, // 32 bytes
    /// 128-bit catalog salt (public, stored in bootstrap).
    pub catalog_salt: [u8; 16],
    /// Signed key-rotation statements accepted so far.
    pub key_history: Vec<KeyRotationEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyRotationEntry {
    pub from: String,
    pub to: String,
    pub new_key_b64: String,
    pub signed_statement: String, // base64 of the signed mv.keyrotate envelope
}

impl PublisherIdentity {
    /// Generate a fresh identity (SRD §7.1).
    pub fn generate() -> Self {
        let signing = SigningKey::generate(&mut rand::rngs::OsRng);
        let mut cs = vec![0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut cs);
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        Self {
            signing,
            catalog_secret: Zeroizing::new(cs),
            catalog_salt: salt,
            key_history: Vec::new(),
        }
    }

    pub fn publisher_id(&self) -> String {
        mv_protocol::publisher_id_from_public_key(&self.signing.verifying_key().to_bytes())
    }

    /// fingerprint = SHA-256(pubkey)[0..16], hex (SRD §7.1).
    pub fn fingerprint(&self) -> String {
        let h = Sha256::digest(self.signing.verifying_key().to_bytes());
        h[..16].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A publisher signing key is NEVER used to derive any encryption key (SRD §6.2):
    /// catalog_key and key_wrap_key derive from catalog_secret only.
    /// v3.4 (SRD §7.1): the seed material for the DERIVED Nostr signing key —
    /// sha256("mv.nostr.v1" ‖ ed25519_seed). mv-nostr turns this into the
    /// BIP-340 keypair. Deterministic across backup/restore; treated as key
    /// material (never logged, never in URLs).
    pub fn nostr_seed(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"mv.nostr.v1");
        h.update(&self.signing.to_bytes());
        h.finalize().into()
    }

    pub fn derive_catalog_key(&self) -> Result<Zeroizing<[u8; 32]>, IdentityError> {
        Ok(mv_crypto::derive_catalog_key(&self.catalog_secret, &self.catalog_salt)?)
    }

    pub fn derive_key_wrap_key(&self) -> Result<Zeroizing<[u8; 32]>, IdentityError> {
        Ok(mv_crypto::derive_key_wrap_key(&self.catalog_secret, &self.catalog_salt)?)
    }

    /// Sign a rotation statement with the OLD key (SRD §7.3). Returns the
    /// signed envelope bytes and the new signing key.
    pub fn rotate(&mut self) -> Result<(Vec<u8>, SigningKey), IdentityError> {
        let old_id = self.publisher_id();
        let new = SigningKey::generate(&mut rand::rngs::OsRng);
        let new_id = mv_protocol::publisher_id_from_public_key(&new.verifying_key().to_bytes());
        let statement = mv_protocol::KeyRotate {
            schema: "mv.keyrotate".into(),
            from: old_id.clone(),
            to: new_id.clone(),
            new_key: b64(&new.verifying_key().to_bytes()),
            issued_at: chrono_now(),
            signature: None,
        };
        let envelope = mv_protocol::sign_document(&statement, &self.signing)?;
        self.key_history.push(KeyRotationEntry {
            from: old_id,
            to: new_id,
            new_key_b64: b64(&new.verifying_key().to_bytes()),
            signed_statement: b64(&envelope),
        });
        self.signing = new;
        Ok((envelope, self.signing.clone()))
    }

    /// Argon2id(m=64MiB,t=3,p=1) → KEK → XChaCha20-Poly1305 wrap (SRD §7.4).
    pub fn backup(&self, passphrase: &str) -> Result<Vec<u8>, IdentityError> {
        if passphrase.is_empty() {
            return Err(IdentityError::EmptyPassphrase);
        }
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let kek = restore_kek(passphrase, &salt, 65536, 3, 1)?;
        let mut nonce = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let payload = BackupPayload {
            signing_seed_b64: b64(&self.signing.to_bytes()),
            catalog_secret_b64: b64(&self.catalog_secret),
            catalog_salt_b64: b64(&self.catalog_salt),
            key_history: self.key_history.clone(),
        };
        let plaintext =
            serde_json::to_vec(&payload).map_err(|e| IdentityError::BadBackup(e.to_string()))?;
        let aad = b"mv.identitybackup.v1";
        let sealed = XChaCha20Poly1305::new_from_slice(&kek[..])
            .map_err(|_| IdentityError::BadBackup("kek len".into()))?
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: &plaintext, aad })
            .map_err(|_| IdentityError::BadBackup("seal".into()))?;
        #[derive(Serialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            schema: String,
            version: u16,
            kdf: KdfParams,
            nonce: String,
            ciphertext: String,
        }
        #[derive(Serialize)]
        #[serde(deny_unknown_fields)]
        struct KdfParams {
            algo: String,
            m_kib: u32,
            t: u32,
            p: u32,
            salt_b64: String,
        }
        let doc = File {
            schema: "mv.identitybackup".into(),
            version: 1,
            kdf: KdfParams {
                algo: "argon2id".into(),
                m_kib: 65536, // 64 MiB
                t: 3,
                p: 1,
                salt_b64: b64(&salt),
            },
            nonce: b64(&nonce),
            ciphertext: b64(&sealed),
        };
        serde_json::to_vec_pretty(&doc).map_err(|e| IdentityError::BadBackup(e.to_string()))
    }

    pub fn restore(bytes: &[u8], passphrase: &str) -> Result<Self, IdentityError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            schema: String,
            version: u16,
            kdf: KdfParams,
            nonce: String,
            ciphertext: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct KdfParams {
            algo: String,
            m_kib: u32,
            t: u32,
            p: u32,
            salt_b64: String,
        }
        
        let file: File = serde_json::from_slice(bytes)
            .map_err(|e| IdentityError::BadBackup(format!("json: {e}")))?;
        if file.schema != "mv.identitybackup" || file.version != 1 {
            return Err(IdentityError::BadBackup("unsupported schema/version".into()));
        }
        if file.kdf.algo != "argon2id" {
            return Err(IdentityError::BadBackup("kdf must be argon2id".into()));
        }
        let salt: [u8; 16] = unb64(&file.kdf.salt_b64)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| IdentityError::BadBackup("salt".into()))?;
        let kek = restore_kek(passphrase, &salt, file.kdf.m_kib, file.kdf.t, file.kdf.p)?;
        let nonce: [u8; 24] = unb64(&file.nonce)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| IdentityError::BadBackup("nonce".into()))?;
        let sealed =
            unb64(&file.ciphertext).ok_or_else(|| IdentityError::BadBackup("ciphertext".into()))?;
        let plaintext = XChaCha20Poly1305::new_from_slice(&kek[..])
            .map_err(|_| IdentityError::BadBackup("kek".into()))?
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload { msg: &sealed, aad: b"mv.identitybackup.v1" },
            )
            .map_err(|_| IdentityError::BadBackup("authentication failed (wrong passphrase?)".into()))?;
        let payload: BackupPayload = serde_json::from_slice(&plaintext)
            .map_err(|e| IdentityError::BadBackup(format!("payload: {e}")))?;
        let seed: [u8; 32] = unb64(&payload.signing_seed_b64)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| IdentityError::BadBackup("seed".into()))?;
        let cs = unb64(&payload.catalog_secret_b64)
            .filter(|v| v.len() == 32)
            .ok_or_else(|| IdentityError::BadBackup("catalog_secret".into()))?;
        let salt16: [u8; 16] = unb64(&payload.catalog_salt_b64)
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| IdentityError::BadBackup("catalog_salt".into()))?;
        Ok(Self {
            signing: SigningKey::from_bytes(&seed),
            catalog_secret: Zeroizing::new(cs),
            catalog_salt: salt16,
            key_history: payload.key_history,
        })
    }
}

fn restore_kek(
    passphrase: &str,
    salt: &[u8],
    m_kib: u32,
    t: u32,
    p: u32,
) -> Result<Zeroizing<[u8; 32]>, IdentityError> {
    if m_kib > 1_048_576 || t > 10 || p > 8 {
        return Err(IdentityError::BadBackup("kdf params".into()));
    }
    let params = argon2::Params::new(m_kib, t, p, Some(32))
        .map_err(|e| IdentityError::BadBackup(format!("argon2 params: {e}")))?;
    let a2 = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut okm = [0u8; 32];
    a2.hash_password_into(passphrase.as_bytes(), salt, &mut okm)
        .map_err(|e| IdentityError::BadBackup(format!("argon2: {e}")))?;
    Ok(Zeroizing::new(okm))
}

fn chrono_now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| format_rfc3339(d.as_secs()))
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

fn format_rfc3339(secs: u64) -> String {
    // days since epoch -> civil date (Howard Hinnant's algorithm)
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_id_independent_of_infrastructure() {
        let id = PublisherIdentity::generate();
        assert!(id.publisher_id().starts_with("pub_"));
        assert_eq!(id.publisher_id().len(), 36); // pub_ + 32 hex
        assert_eq!(id.fingerprint().len(), 32);
    }

    #[test]
    fn backup_restore_roundtrip() {
        let id = PublisherIdentity::generate();
        let blob = id.backup("correct horse").unwrap();
        let back = PublisherIdentity::restore(&blob, "correct horse").unwrap();
        assert_eq!(back.publisher_id(), id.publisher_id());
        assert_eq!(&*back.catalog_secret, &*id.catalog_secret);
        assert_eq!(back.catalog_salt, id.catalog_salt);
        assert!(PublisherIdentity::restore(&blob, "wrong").is_err());
    }

    #[test]
    fn rotation_statement_signed_by_old_key() {
        let mut id = PublisherIdentity::generate();
        // keep a copy of the old verifying key via a pre-rotation clone
        let old_vk = id.signing.verifying_key();
        let old_id = id.publisher_id();
        let (env, new_key) = id.rotate().unwrap();
        let stmt: mv_protocol::KeyRotate = serde_json::from_slice(&env).unwrap();
        assert_eq!(stmt.from, old_id);
        assert_eq!(
            stmt.to,
            mv_protocol::publisher_id_from_public_key(&new_key.verifying_key().to_bytes())
        );
        // envelope verifies against the OLD key (signed continuity, SRD §7.3)
        let back: mv_protocol::KeyRotate =
            mv_protocol::verify_document(&env, &old_vk).unwrap();
        assert_eq!(back.to, stmt.to);
    }

    #[test]
    fn rfc3339_format() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339(1_000_000_000), "2001-09-09T01:46:40Z");
    }

    #[test]
    fn restore_rejects_unbounded_kdf_params() {
        let salt = [0u8; 16];
        assert!(restore_kek("pw", &salt, 1_048_577, 1, 1).is_err());
        assert!(restore_kek("pw", &salt, 65_536, 11, 1).is_err());
        assert!(restore_kek("pw", &salt, 65_536, 1, 9).is_err());
    }
}
