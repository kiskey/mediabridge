//! BIP-340 key derivation, signing and verification (SRD §7.1, §8.7.3).
//!
//! The Nostr keypair is DERIVED from the publisher identity seed — never
//! generated separately: `nostr_secret = SHA-256("mv.nostr.v1" ‖ ed25519_seed)`.
//! Signatures are deterministic (zeroed aux randomness) so the same content
//! always produces the same event id. secp256k1 (libsecp256k1) IS the
//! reference BIP-340 implementation.

use secp256k1::schnorr::{self, Signature};
use secp256k1::{Keypair, SecretKey, XOnlyPublicKey};
use sha2::{Digest, Sha256};

pub const NOSTR_KDF_INFO: &[u8] = b"mv.nostr.v1";

/// Domain-separated derivation: identity seed → Nostr secret key (§7.1).
pub fn nostr_secret_from_seed(seed: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(NOSTR_KDF_INFO);
    h.update(seed);
    h.finalize().into()
}

/// The full BIP-340 keypair for a derived Nostr secret.
pub fn keypair_from_secret(secret: &[u8; 32]) -> Result<Keypair, secp256k1::Error> {
    let sk = SecretKey::from_byte_array(*secret)?;
    Ok(Keypair::from_secret_key(&sk))
}

/// `nostr_keypair_from_seed`: seed → (x-only pubkey hex, Keypair).
pub fn nostr_keypair_from_seed(seed: &[u8; 32]) -> Result<(String, Keypair), secp256k1::Error> {
    let kp = keypair_from_secret(&nostr_secret_from_seed(seed))?;
    let (xonly, _parity) = XOnlyPublicKey::from_keypair(&kp);
    Ok((hex::encode(xonly.serialize()), kp))
}

/// Convenience: just the derived public key hex (identity show / bootstrap field).
pub fn nostr_pubkey_hex_from_seed(seed: &[u8; 32]) -> Result<String, secp256k1::Error> {
    nostr_keypair_from_seed(seed).map(|(pk, _)| pk)
}

/// Deterministic Schnorr signature over a 32-byte message (the event id).
pub fn schnorr_sign(kp: &Keypair, msg32: &[u8; 32]) -> Signature {
    schnorr::sign_with_aux_rand(msg32, kp, &[0u8; 32])
}

/// Verify a BIP-340 signature over a 32-byte message with an x-only key.
pub fn schnorr_verify(xonly_hex: &str, msg32: &[u8; 32], sig64: &[u8; 64]) -> Result<(), secp256k1::Error> {
    let bytes = hex::decode(xonly_hex).map_err(|_| secp256k1::Error::InvalidPublicKey)?;
    if bytes.len() != 32 {
        return Err(secp256k1::Error::InvalidPublicKey);
    }
    let pk = XOnlyPublicKey::from_slice(&bytes)?;
    let sig = Signature::from_slice(sig64)?;
    schnorr::verify(&sig, msg32, &pk)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BIP-340 libsecp256k1 round-trip + determinism + tamper rejection.
    #[test]
    fn schnorr_roundtrip_deterministic() {
        let seed = [7u8; 32];
        let (pk_hex, kp) = nostr_keypair_from_seed(&seed).unwrap();
        assert_eq!(pk_hex.len(), 64);
        let msg: [u8; 32] = Sha256::digest(b"mvd event").into();
        let s1 = schnorr_sign(&kp, &msg);
        let s2 = schnorr_sign(&kp, &msg);
        assert_eq!(s1.serialize(), s2.serialize(), "zeroed aux ⇒ deterministic");
        schnorr_verify(&pk_hex, &msg, &s1.serialize()).expect("verify ok");
        let mut bad = s1.serialize();
        bad[0] ^= 0x01;
        assert!(schnorr_verify(&pk_hex, &msg, &bad).is_err());
        let mut m2 = msg;
        m2[0] ^= 0x01;
        assert!(schnorr_verify(&pk_hex, &m2, &s1.serialize()).is_err());
    }

    /// Same seed ⇒ same pubkey everywhere (backup/restore invariance, §7.1).
    #[test]
    fn derivation_is_stable() {
        let seed = [42u8; 32];
        let a = nostr_pubkey_hex_from_seed(&seed).unwrap();
        let b = nostr_pubkey_hex_from_seed(&seed).unwrap();
        assert_eq!(a, b);
        let other = nostr_pubkey_hex_from_seed(&[43u8; 32]).unwrap();
        assert_ne!(a, other);
    }
}

