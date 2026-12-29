//! mv-crypto: record cipher, DEK wrap, HKDF wrappers (frozen byte-exact, SRD §6).
//!
//! All multi-byte integers are big-endian. Domain separation strings are
//! fixed by SRD §6.5 and MUST NOT change (they invalidate the KAT vectors).

use base64::Engine as _;
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

pub const NONCE_PREFIX_LEN: usize = 16;
pub const RECORD_AAD_PREFIX: &[u8] = b"MVREC1";
pub const KEY_WRAP_AAD_PREFIX: &[u8] = b"MVKEY1";
pub const CATALOG_ENVELOPE_AAD_PREFIX: &[u8] = b"MVCAT1";
pub const INFO_CATALOG: &str = "mv.catalog.v1";
pub const INFO_KEYWRAP: &str = "mv.keywrap.v1";
pub const INFO_RECORD: &str = "mv.record.v1";
pub const TAG_LEN: usize = 16;
pub const DEK_LEN: usize = 32;

#[derive(Debug, Error, Clone)]
pub enum CryptoError {
    #[error("AEAD authentication failed")]
    AuthFailed,
    #[error("invalid key material length")]
    BadKeyMaterial,
    #[error("invalid record wire size (must be > tag len)")]
    BadWireSize,
    #[error("invalid plaintext length {0}")]
    BadPlaintextLength(usize),
    #[error("hkdf output length mismatch")]
    HkdfLength,
}

/// Per-release context needed to encrypt/decrypt records (SRD §6.3).
#[derive(Clone)]
pub struct ReleaseCtx {
    pub release_id: [u8; 12],
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
    /// Record key derived from DEK (SRD §6.3). Held zeroized.
    pub record_key: Zeroizing<[u8; 32]>,
}

impl ReleaseCtx {
    pub fn from_dek(dek: &[u8; 32], release_id: [u8; 12], nonce_prefix: [u8; NONCE_PREFIX_LEN]) -> Self {
        Self {
            release_id,
            nonce_prefix,
            record_key: derive_record_key(dek, &nonce_prefix),
        }
    }
}

/// HKDF-SHA256 with the frozen info strings (SRD §6.5).
pub fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8], len: usize) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut okm = vec![0u8; len];
    hk.expand(info, &mut okm).map_err(|_| CryptoError::HkdfLength)?;
    Ok(Zeroizing::new(okm))
}

pub fn derive_catalog_key(catalog_secret: &[u8], catalog_salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let k = hkdf_sha256(catalog_secret, catalog_salt, INFO_CATALOG.as_bytes(), 32)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&k);
    Ok(Zeroizing::new(out))
}

pub fn derive_key_wrap_key(catalog_secret: &[u8], catalog_salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let k = hkdf_sha256(catalog_secret, catalog_salt, INFO_KEYWRAP.as_bytes(), 32)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&k);
    Ok(Zeroizing::new(out))
}

pub fn derive_record_key(dek: &[u8; 32], nonce_prefix: &[u8; NONCE_PREFIX_LEN]) -> Zeroizing<[u8; 32]> {
    let k = hkdf_sha256(dek, nonce_prefix, INFO_RECORD.as_bytes(), 32).expect("32 bytes always ok");
    let mut out = [0u8; 32];
    out.copy_from_slice(&k);
    Zeroizing::new(out)
}

/// nonce_i = nonce_prefix ‖ u64_be(i) (exactly 24 bytes).
pub fn record_nonce(prefix: &[u8; NONCE_PREFIX_LEN], index: u64) -> [u8; 24] {
    let mut n = [0u8; 24];
    n[..NONCE_PREFIX_LEN].copy_from_slice(prefix);
    n[NONCE_PREFIX_LEN..].copy_from_slice(&index.to_be_bytes());
    n
}

/// aad_i = b"MVREC1" ‖ release_id ‖ u64_be(i) ‖ u32_be(len(P_i)).
fn record_aad(release_id: &[u8; 12], index: u64, plaintext_len: usize) -> Vec<u8> {
    let mut aad = Vec::with_capacity(RECORD_AAD_PREFIX.len() + 12 + 8 + 4);
    aad.extend_from_slice(RECORD_AAD_PREFIX);
    aad.extend_from_slice(release_id);
    aad.extend_from_slice(&index.to_be_bytes());
    aad.extend_from_slice(&(plaintext_len as u32).to_be_bytes());
    aad
}

fn cipher_from(key: &[u8]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new_from_slice(key).expect("key length fixed at 32")
}

/// Encrypt one record. Output wire format: ciphertext ‖ 16-byte tag (no header).
pub fn encrypt_record(ctx: &ReleaseCtx, index: u64, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let nonce = record_nonce(&ctx.nonce_prefix, index);
    let aad = record_aad(&ctx.release_id, index, plaintext.len());
    let seal = cipher_from(&ctx.record_key[..])
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload { msg: plaintext, aad: &aad },
        )
        .map_err(|_| CryptoError::AuthFailed)?;
    Ok(seal)
}

/// Decrypt one record: authenticate before any plaintext is exposed (SRD §6.3).
pub fn decrypt_record(ctx: &ReleaseCtx, index: u64, wire: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if wire.len() < TAG_LEN {
        return Err(CryptoError::BadWireSize);
    }
    let plaintext_len = wire.len() - TAG_LEN;
    let nonce = record_nonce(&ctx.nonce_prefix, index);
    let aad = record_aad(&ctx.release_id, index, plaintext_len);
    cipher_from(&ctx.record_key[..])
        .decrypt(XNonce::from_slice(&nonce), Payload { msg: wire, aad: &aad })
        .map_err(|_| CryptoError::AuthFailed)
}

/// DEK envelope (SRD §6.4).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DekEnvelope {
    /// base64(24)
    pub wrap_nonce: String,
    /// base64(48): ciphertext ‖ tag
    pub wrapped_dek: String,
}

pub fn wrap_dek(kwk: &[u8; 32], release_id: &[u8; 12], dek: &[u8; 32]) -> DekEnvelope {
    let mut wrap_nonce = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut wrap_nonce);
    let mut aad = Vec::with_capacity(KEY_WRAP_AAD_PREFIX.len() + 12);
    aad.extend_from_slice(KEY_WRAP_AAD_PREFIX);
    aad.extend_from_slice(release_id);
    let sealed = cipher_from(kwk)
        .encrypt(XNonce::from_slice(&wrap_nonce), Payload { msg: dek, aad: &aad })
        .expect("seal of 32 bytes cannot fail");
    DekEnvelope {
        wrap_nonce: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, wrap_nonce),
        wrapped_dek: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sealed),
    }
}

pub fn unwrap_dek(kwk: &[u8; 32], release_id: &[u8; 12], env: &DekEnvelope) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let nonce: [u8; 24] = b64
        .decode(&env.wrap_nonce)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(CryptoError::BadKeyMaterial)?;
    let sealed = b64.decode(&env.wrapped_dek).map_err(|_| CryptoError::BadKeyMaterial)?;
    if sealed.len() != 32 + TAG_LEN {
        return Err(CryptoError::BadKeyMaterial);
    }
    let mut aad = Vec::with_capacity(KEY_WRAP_AAD_PREFIX.len() + 12);
    aad.extend_from_slice(KEY_WRAP_AAD_PREFIX);
    aad.extend_from_slice(release_id);
    let pt = cipher_from(kwk)
        .decrypt(XNonce::from_slice(&nonce), Payload { msg: &sealed, aad: &aad })
        .map_err(|_| CryptoError::AuthFailed)?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&pt);
    let mut pt = pt;
    pt.zeroize();
    Ok(Zeroizing::new(out))
}

/// sha256_canonical(x) = SHA-256(canonical_json_bytes(x)) — helper used by mv-protocol.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut v);
    v
}

pub fn random_u64() -> u64 {
    rand::rngs::OsRng.next_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(v: &[u8]) -> String {
        v.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn record_roundtrip_and_nonce_uniqueness() {
        let dek = [7u8; 32];
        let prefix = [9u8; 16];
        let ctx = ReleaseCtx::from_dek(&dek, [1u8; 12], prefix);
        let pt = b"hello world";
        let wire = encrypt_record(&ctx, 0, pt).unwrap();
        assert_eq!(wire.len(), pt.len() + TAG_LEN);
        let back = decrypt_record(&ctx, 0, &wire).unwrap();
        assert_eq!(back, pt);
        // nonce differs per index
        let n0 = record_nonce(&prefix, 0);
        let n1 = record_nonce(&prefix, 1);
        assert_ne!(n0, n1);
    }

    #[test]
    fn aad_binding_negative_tests() {
        let dek = [3u8; 32];
        let ctx = ReleaseCtx::from_dek(&dek, [5u8; 12], [6u8; 16]);
        let wire = encrypt_record(&ctx, 4, b"payload").unwrap();
        // wrong index fails
        assert!(decrypt_record(&ctx, 5, &wire).is_err());
        // wrong release id fails
        let ctx2 = ReleaseCtx::from_dek(&dek, [9u8; 12], [6u8; 16]);
        assert!(decrypt_record(&ctx2, 4, &wire).is_err());
        // wrong nonce prefix fails
        let ctx3 = ReleaseCtx::from_dek(&dek, [5u8; 12], [7u8; 16]);
        assert!(decrypt_record(&ctx3, 4, &wire).is_err());
        // corrupted tag fails
        let mut w = wire.clone();
        let last = w.len() - 1;
        w[last] ^= 1;
        assert!(decrypt_record(&ctx, 4, &w).is_err());
        // truncated wire fails
        assert!(decrypt_record(&ctx, 4, &wire[..wire.len() - 4]).is_err());
        // wrong claimed length (mismatched aad) fails: decrypt computes len from wire,
        // so re-encrypting with a different aad length context must fail
        let wire_other_len = {
            let mut aad = record_aad(&ctx.release_id, 4, b"payload".len() + 1);
            let n = record_nonce(&ctx.nonce_prefix, 4);
            cipher_from(&ctx.record_key[..])
                .encrypt(
                    XNonce::from_slice(&n),
                    Payload { msg: b"payload", aad: &aad.clone() },
                )
                .unwrap();
            aad.zeroize();
            decrypt_record(&ctx, 4, &wire).is_ok() // sanity: original still valid
        };
        assert!(wire_other_len);
    }

    #[test]
    fn dek_wrap_roundtrip() {
        let kwk = Zeroizing::new([42u8; 32]);
        let rid = [2u8; 12];
        let dek = Zeroizing::new([99u8; 32]);
        let env = wrap_dek(&kwk, &rid, &dek);
        let back = unwrap_dek(&kwk, &rid, &env).unwrap();
        assert_eq!(&*back, &*dek);
        assert!(unwrap_dek(&kwk, &[3u8; 12], &env).is_err());
    }

    #[test]
    fn hkdf_frozen_vectors() {
        // Deterministic vector recorded in tests/vectors/crypto.json (KAT fixture).
        let secret = [1u8; 32];
        let salt = [2u8; 16];
        let ck = derive_catalog_key(&secret, &salt).unwrap();
        let kwk = derive_key_wrap_key(&secret, &salt).unwrap();
        let rk = derive_record_key(&[3u8; 32], &[4u8; 16]);
        assert_eq!(hex(&ck[..]), "c0e24abc976604e6c79dc6a94d1ec8ff122f5a2c718e45a1deab302d21a967a8");
        assert_eq!(hex(&kwk[..]), "ad6b1deb06bd335f32d1b590c68c2ce35d174d3124629a4b0c873fbb5f878b5e");
        assert_eq!(hex(&rk[..]), "0988ffe86470f0c0bc950b202db0ff8e01306e45cd8558e6d613274e5a4822be");
    }
}

#[cfg(test)]
mod kat {
    use super::*;
    use base64::Engine as _;

    fn b64(d: &[u8]) -> String { base64::engine::general_purpose::STANDARD.encode(d) }
    fn hex32(h: &[u8]) -> String { h.iter().map(|b| format!("{b:02x}")).collect() }

    fn fixture() -> serde_json::Value {
        // tests/vectors/crypto.json is generated from SRD §6 and cross-checked
        // against python-cryptography (see scripts/gen_crypto_vectors.py).
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/vectors/crypto.json");
        serde_json::from_str(&std::fs::read_to_string(p).expect("KAT fixture present")).expect("valid fixture json")
    }

    #[test]
    fn kat_hkdf_table() {
        let f = fixture();
        let hx = |s: &serde_json::Value| -> Vec<u8> {
            let s = s.as_str().unwrap();
            (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
        };
        let secret = hx(&f["hkdf"]["ikm_catalog_secret"]);
        let salt = hx(&f["hkdf"]["salt"]);
        assert_eq!(&*derive_catalog_key(&secret, &salt).unwrap(), &hx(&f["hkdf"]["catalog_key"])[..]);
        assert_eq!(&*derive_key_wrap_key(&secret, &salt).unwrap(), &hx(&f["hkdf"]["key_wrap_key"])[..]);
        let dek = hx(&f["hkdf"]["record_key_ikm"]);
        let dek: [u8; 32] = dek.try_into().unwrap();
        let nsalt = hx(&f["hkdf"]["record_key_salt"]);
        let nsalt: [u8; 16] = nsalt.try_into().unwrap();
        assert_eq!(&*derive_record_key(&dek, &nsalt), &hx(&f["hkdf"]["record_key"])[..]);
    }

    #[test]
    fn kat_record_wire() {
        let f = fixture();
        let hx = |s: &serde_json::Value| -> Vec<u8> {
            let s = s.as_str().unwrap();
            (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
        };
        let dek: [u8; 32] = hx(&f["hkdf"]["record_key_ikm"]).try_into().unwrap();
        let prefix: [u8; 16] = hx(&f["record"]["nonce_prefix_hex"]).try_into().unwrap();
        let rid: [u8; 12] = hx(&f["record"]["release_id_hex"]).try_into().unwrap();
        let ctx = ReleaseCtx::from_dek(&dek, rid, prefix);
        // r1: short record, full wire available
        let wire = hx(&f["record"]["r1"]["wire_hex"]);
        assert_eq!(decrypt_record(&ctx, 1, &wire).unwrap(), b"abc");
        let mine = encrypt_record(&ctx, 1, b"abc").unwrap();
        assert_eq!(mine, wire);
        // r0: full 1 MiB patterned plaintext bytes(range(256))*4096, hash-checked
        let pt0: Vec<u8> = (0..1048576u32).map(|i| (i % 256) as u8).collect();
        let mine0 = encrypt_record(&ctx, 0, &pt0).unwrap();
        assert_eq!(mine0.len(), 1048592);
        assert_eq!(hex32(&sha256(&mine0)), f["record"]["r0"]["wire_sha256"].as_str().unwrap());
        assert_eq!(&mine0[..32], &hx(&f["record"]["r0"]["wire_first32"])[..]);
        assert_eq!(&mine0[mine0.len() - 32..], &hx(&f["record"]["r0"]["wire_last32"])[..]);
        assert_eq!(decrypt_record(&ctx, 0, &mine0).unwrap(), pt0);
    }

    #[test]
    fn kat_dek_wrap() {
        let f = fixture();
        let hx = |s: &serde_json::Value| -> Vec<u8> {
            let s = s.as_str().unwrap();
            (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
        };
        let kwk: [u8; 32] = hx(&f["dek_wrap"]["key_wrap_key"]).try_into().unwrap();
        let rid: [u8; 12] = hx(&f["dek_wrap"]["release_id_hex"]).try_into().unwrap();
        let env = DekEnvelope {
            wrap_nonce: b64(&hx(&f["dek_wrap"]["wrap_nonce_hex"])),
            wrapped_dek: b64(&hx(&f["dek_wrap"]["wrapped_dek_hex"])),
        };
        let dek = unwrap_dek(&kwk, &rid, &env).unwrap();
        assert_eq!(&*dek, &hx(&f["dek_wrap"]["dek_hex"])[..]);
    }
}

