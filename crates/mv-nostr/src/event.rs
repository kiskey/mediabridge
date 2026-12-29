//! NIP-01 event model with byte-exact id computation (SRD §8.7.2).
//!
//! `id` = lowercase-hex sha256 of the UTF-8 JSON array
//! `[0, <pubkey hex>, <created_at>, <kind>, <tags>, <content>]`
//! serialized with compact separators and no whitespace (NIP-01). The
//! serialization uses `serde_json` on a `Value::Array` — the same escaping
//! rules reference Nostr implementations use — and the KAT in tests pins the
//! bytes against an independently computed vector.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Parameterized-replaceable app-data kind (NIP-78 range; SRD §8.7.2).
pub const MV_EVENT_KIND: u32 = 30078;
/// `["mv", "1"]` fabric schema marker tag.
pub const MV_SCHEMA_MARKER: &str = "1";
/// Fabric event size bound (§8.3): anything larger is rejected outright.
pub const MAX_EVENT_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NostrEvent {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u32,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

impl NostrEvent {
    /// Tag lookup by first value (relays index only the first value; §8.7.2).
    pub fn tag(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.first().map(|n| n.as_str()) == Some(name))
            .and_then(|t| t.get(1))
            .map(|s| s.as_str())
    }

    /// The `d` tag value (parameterized-replaceable key).
    pub fn d_tag(&self) -> Option<&str> {
        self.tag("d")
    }

    /// The routing tier (`t` tag): `mv-shard-<n>` or `mv-root`.
    pub fn tier(&self) -> Option<&str> {
        self.tag("t")
    }

    /// NIP-01 serialization of the id preimage, as raw bytes.
    pub fn id_preimage(&self) -> Vec<u8> {
        let arr = json!([
            0,
            self.pubkey,
            self.created_at,
            self.kind,
            self.tags
                .iter()
                .map(|t| Value::Array(t.iter().map(|s| Value::String(s.clone())).collect()))
                .collect::<Vec<_>>(),
            self.content,
        ]);
        serde_json::to_vec(&arr).expect("json array serialization is infallible")
    }

    /// Byte-exact event id per NIP-01 (§8.7.2).
    pub fn compute_id(&self) -> String {
        let digest = Sha256::digest(&self.id_preimage());
        hex::encode(digest)
    }

    /// Serialized wire form (the JSON object sent to relays).
    pub fn to_wire(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("event serialization is infallible")
    }

    pub fn from_wire(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Serialized size check of §8.3 (128 KiB fabric bound).
    pub fn wire_size(&self) -> usize {
        self.to_wire().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NIP-01 id-preimage shape: compact JSON array, no whitespace, fixed
    /// field order. Byte-exactness is pinned by the §21.10 KAT in tests/.
    #[test]
    fn id_preimage_is_compact_array() {
        let ev = NostrEvent {
            id: String::new(),
            pubkey: "aa".repeat(32),
            created_at: 1_795_660_800,
            kind: MV_EVENT_KIND,
            tags: vec![
                vec!["d".into(), "mv-dir/pub_x".into()],
                vec!["t".into(), "mv-root".into()],
            ],
            content: "{\"schema\":\"mv.bootstrap\"}".into(),
            sig: String::new(),
        };
        let pre = String::from_utf8(ev.id_preimage()).unwrap();
        // content is a JSON STRING inside the preimage array → escaped quotes
        let expected = format!(
            "[0,\"{}\",1795660800,30078,[[\"d\",\"mv-dir/pub_x\"],[\"t\",\"mv-root\"]],\"{{\\\"schema\\\":\\\"mv.bootstrap\\\"}}\"]",
            "aa".repeat(32)
        );
        assert_eq!(pre, expected);
        assert!(!pre.contains(' '));
        let id = ev.compute_id();
        assert_eq!(id.len(), 64);
        assert_eq!(id, id.to_lowercase());
        assert_eq!(ev.tag("d"), Some("mv-dir/pub_x"));
        assert_eq!(ev.tier(), Some("mv-root"));
    }
}

