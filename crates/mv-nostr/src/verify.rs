//! The frozen 5-step verification chain of §8.7.3. Every kind-30078 record —
//! from the shard scan, the root failover, or a raw injection — passes ALL
//! five checks before it reaches the §8.5 pipeline. Rejections are typed and
//! never retried.

use crate::error::{FabricReject, RejectReason};
use crate::event::{NostrEvent, MV_EVENT_KIND};
use crate::keys::schnorr_verify;
use mv_protocol::Bootstrap;

/// A fully verified publisher record: the parsed bootstrap + the envelope
/// bytes verbatim (byte-identical to what the directory channel carries).
#[derive(Debug, Clone)]
pub struct AcceptedRecord {
    pub bootstrap: Bootstrap,
    pub envelope: Vec<u8>,
    pub relay: String,
}

impl AcceptedRecord {
    pub fn publisher_id(&self) -> &str {
        &self.bootstrap.publisher_id
    }
    pub fn registry_sequence(&self) -> u64 {
        self.bootstrap.registry_sequence
    }
}

/// Steps 1–3: syntax, event id, event signature (operator-agnostic).
pub fn verify_event(ev: &NostrEvent) -> Result<(), RejectReason> {
    // 1. Syntax + size bound.
    let wire = ev.wire_size();
    if wire > crate::event::MAX_EVENT_BYTES {
        return Err(RejectReason::Oversized { bound: crate::event::MAX_EVENT_BYTES, got: wire });
    }
    if ev.kind != MV_EVENT_KIND {
        return Err(RejectReason::Syntax(format!("kind {} is not {}", ev.kind, MV_EVENT_KIND)));
    }
    if hex::decode(&ev.id).map(|b| b.len() != 32).unwrap_or(true) {
        return Err(RejectReason::Syntax("id is not 32-byte hex".into()));
    }
    if hex::decode(&ev.pubkey).map(|b| b.len() != 32).unwrap_or(true) {
        return Err(RejectReason::Syntax("pubkey is not 32-byte hex".into()));
    }
    if hex::decode(&ev.sig).map(|b| b.len() != 64).unwrap_or(true) {
        return Err(RejectReason::Syntax("sig is not 64-byte hex".into()));
    }
    match ev.d_tag() {
        Some(d) if d.starts_with("mv-dir/pub_@") || (d.starts_with("mv-dir/pub_") && d.contains('@')) || d == "mv-shard-index" => {}
        other => return Err(RejectReason::Syntax(format!("d tag {other:?} is not a fabric key"))),
    }
    // 2. Event id (content must hash to id).
    if ev.compute_id() != ev.id {
        return Err(RejectReason::IdMismatch);
    }
    // 3. BIP-340 Schnorr over the id.
    let id32: [u8; 32] = hex::decode(&ev.id).expect("checked above").as_slice().try_into().expect("32 bytes");
    let sig64: [u8; 64] = hex::decode(&ev.sig).expect("checked above").as_slice().try_into().expect("64 bytes");
    schnorr_verify(&ev.pubkey, &id32, &sig64).map_err(|_| RejectReason::BadSignature)?;
    Ok(())
}

/// Full chain (steps 1–5) for a PUBLISHER record:
/// content parse + Ed25519 bootstrap verification + nostr_pubkey binding.
pub fn verify_publisher_record(ev: &NostrEvent, relay: &str) -> Result<AcceptedRecord, FabricReject> {
    let rej = |r| FabricReject { relay: relay.to_string(), reason: r };
    verify_event(ev).map_err(rej)?;

    // 4. Content is a valid SIGNED bootstrap envelope.
    let bootstrap = Bootstrap::verify_from_bytes(ev.content.as_bytes())
        .map_err(|e| rej(RejectReason::Content(e.to_string())))?;
    let d_pid = ev
        .d_tag()
        .unwrap_or("")
        .strip_prefix("mv-dir/")
        .and_then(|rest| rest.split('@').next())
        .unwrap_or("");
    if bootstrap.publisher_id.as_str() != d_pid {
        return Err(rej(RejectReason::Syntax("d tag does not match publisher_id".into())));
    }

    // 5. Key binding: bootstrap's nostr_pubkey must equal the event pubkey.
    match bootstrap.nostr_pubkey.as_deref() {
        Some(pk) if pk == ev.pubkey => {}
        Some(_) => return Err(rej(RejectReason::KeyBinding)), // binding mismatch
        None => return Err(rej(RejectReason::KeyBinding)),    // pre-v3.4 unbound record
    }

    Ok(AcceptedRecord { bootstrap, envelope: ev.content.as_bytes().to_vec(), relay: relay.to_string() })
}

/// Chain steps 1–3 only, keyed against an EXPECTED author (the fabric
/// operator): used for the shard index (§8.7.4 rule 2).
pub fn verify_event_from(ev: &NostrEvent, expected_author: &str) -> Result<(), RejectReason> {
    verify_event(ev)?;
    if ev.pubkey != expected_author {
        return Err(RejectReason::BadSignature); // wrong author ⇒ sig not from the trusted key
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_reason_codes_map_to_taxonomy() {
        assert_eq!(RejectReason::IdMismatch.error_code(), "bootstrap_invalid");
        assert_eq!(RejectReason::BadSignature.error_code(), "crypto_auth");
        assert_eq!(RejectReason::KeyBinding.error_code(), "crypto_auth");
    }
}

