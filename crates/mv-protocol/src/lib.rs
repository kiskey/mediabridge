//! mv-protocol: canonical JSON, schema versioning, manifest/catalog/bootstrap
//! types + validation (SRD §6.6, §8, §11, §12).

use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ENVELOPE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 16;
pub const MAX_OBJECTS_PER_RELEASE: usize = 4096;
/// v3.7 (BUG-1): Telegram's hard multipart limit — an upload session carries
/// at most this many `FILE_PART`s. Object cutting MUST produce plans whose
/// part count (`ceil(encrypted_size / upload_part_bytes)`) stays within this
/// bound, and the publish path MUST fail-closed otherwise (SRD v3.7 §9.4.1a).
pub const TELEGRAM_UPLOAD_MAX_FILEPARTS: u64 = 4000;
pub const MAX_LOCATIONS_PER_OBJECT: usize = 16;

/// Metadata-channel document type bytes (SRD §6.6, §12.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DocType {
    Registry = 1,
    Snapshot = 2,
    Event = 3,
    Manifest = 4,
    KeyRotate = 5,
}

impl DocType {
    pub fn from_u8(v: u8) -> Option<DocType> {
        match v {
            1 => Some(DocType::Registry),
            2 => Some(DocType::Snapshot),
            3 => Some(DocType::Event),
            4 => Some(DocType::Manifest),
            5 => Some(DocType::KeyRotate),
            _ => None,
        }
    }
}

#[derive(Debug, Error, Clone)]
pub enum ProtocolError {
    #[error("canonical serialization failed")]
    Canonical,
    #[error("signature invalid")]
    BadSignature,
    #[error("schema major version unsupported (got {0})")]
    UnsupportedMajor(u16),
    #[error("schema mismatch: expected {expected}, got {got}")]
    SchemaMismatch { expected: String, got: String },
    #[error("envelope crypto failed")]
    EnvelopeCrypto,
    #[error("payload exceeds bound {bound}: {got}")]
    TooLarge { bound: usize, got: usize },
    #[error("validation failed: {0}")]
    Validation(String),
    #[error("json parse/serialize: {0}")]
    Json(String),
}

/// Canonical serialization: serde_json::to_vec of the declared struct
/// (compact, field order fixed by struct definition) — SRD §6.6.
pub fn canonical_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtocolError> {
    serde_json::to_vec(value).map_err(|e| ProtocolError::Json(e.to_string()))
}

pub fn sha256_canonical<T: Serialize>(value: &T) -> Result<[u8; 32], ProtocolError> {
    let b = canonical_bytes(value)?;
    Ok(Sha256::digest(&b).into())
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn hex(v: &[u8]) -> String {
    v.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hex32(h: &[u8; 32]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// Sign canonical bytes of a document struct minus its `signature` field
/// (declared `#[serde(skip_serializing_if = "Option::is_none")]`), producing
/// the envelope with `"signature": base64(sig)`.
pub fn sign_document<T: Serialize>(doc: &T, signing: &ed25519_dalek::SigningKey) -> Result<Vec<u8>, ProtocolError> {
    let bytes = canonical_bytes(doc)?;
    let sig = signing.sign(&bytes);
    // Build envelope JSON object manually: {"...doc fields...,"signature":b64}
    let mut map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&bytes).map_err(|e| ProtocolError::Json(e.to_string()))?;
    map.insert(
        "signature".into(),
        serde_json::Value::String(b64(&sig.to_bytes())),
    );
    // serde_json Map preserves insertion order; the existing keys keep their
    // canonical order and `signature` is appended last.
    serde_json::to_vec(&serde_json::Value::Object(map)).map_err(|e| ProtocolError::Json(e.to_string()))
}

/// Verify a signed envelope: parse into T (signature field must be skipped/ignored
/// by the struct), recompute canonical bytes, verify Ed25519.
pub fn verify_document<T: DeserializeOwned + Serialize>(
    envelope_bytes: &[u8],
    pubkey: &VerifyingKey,
) -> Result<T, ProtocolError> {
    if envelope_bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(ProtocolError::TooLarge { bound: MAX_ENVELOPE_BYTES, got: envelope_bytes.len() });
    }
    // Extract signature and remove it, then canonicalize remaining fields.
    let mut map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(envelope_bytes).map_err(|e| ProtocolError::Json(e.to_string()))?;
    let sig_field = map
        .remove("signature")
        .and_then(|v| v.as_str().map(String::from))
        .ok_or(ProtocolError::BadSignature)?;
    let canonical = serde_json::to_vec(&serde_json::Value::Object(map))
        .map_err(|e| ProtocolError::Json(e.to_string()))?;
    let sig_bytes = unb64(&sig_field).ok_or(ProtocolError::BadSignature)?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| ProtocolError::BadSignature)?;
    pubkey
        .verify_strict(&canonical, &sig)
        .map_err(|_| ProtocolError::BadSignature)?;
    serde_json::from_slice(&canonical).map_err(|e| ProtocolError::Json(e.to_string()))
}

/// Verify and return the canonical bytes too (for hash chaining on envelope bytes).
pub fn verify_document_with_bytes<T: DeserializeOwned + Serialize>(
    envelope_bytes: &[u8],
    pubkey: &VerifyingKey,
) -> Result<(T, Vec<u8>), ProtocolError> {
    let doc = verify_document(envelope_bytes, pubkey)?;
    let mut map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(envelope_bytes).map_err(|e| ProtocolError::Json(e.to_string()))?;
    map.remove("signature");
    let canonical = serde_json::to_vec(&serde_json::Value::Object(map))
        .map_err(|e| ProtocolError::Json(e.to_string()))?;
    Ok((doc, canonical))
}

pub fn b64(data: &[u8]) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, data)
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

/// Encrypted metadata-channel envelope (SRD §6.6):
/// doc_type(u8) ‖ schema_version(u16 BE) ‖ payload_nonce(24) ‖ AEAD seal.
/// AAD = b"MVCAT1" ‖ doc_type ‖ u16_be(schema_version) ‖ u64_be(seq).
pub fn seal_envelope(
    catalog_key: &[u8; 32],
    doc_type: DocType,
    schema_version: u16,
    seq: u64,
    inner_canonical: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    let mut nonce = [0u8; 24];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let mut aad = Vec::with_capacity(6 + 1 + 2 + 8);
    aad.extend_from_slice(mv_crypto::CATALOG_ENVELOPE_AAD_PREFIX);
    aad.push(doc_type as u8);
    aad.extend_from_slice(&schema_version.to_be_bytes());
    aad.extend_from_slice(&seq.to_be_bytes());
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::XChaCha20Poly1305;
    let sealed = XChaCha20Poly1305::new_from_slice(catalog_key)
        .unwrap()
        .encrypt(
            chacha20poly1305::XNonce::from_slice(&nonce),
            Payload { msg: inner_canonical, aad: &aad },
        )
        .map_err(|_| ProtocolError::EnvelopeCrypto)?;
    let mut out = Vec::with_capacity(1 + 2 + 24 + sealed.len());
    out.push(doc_type as u8);
    out.extend_from_slice(&schema_version.to_be_bytes());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub fn open_envelope(
    catalog_key: &[u8; 32],
    envelope_bytes: &[u8],
    seq: u64,
) -> Result<(DocType, u16, Vec<u8>), ProtocolError> {
    if envelope_bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(ProtocolError::TooLarge { bound: MAX_ENVELOPE_BYTES, got: envelope_bytes.len() });
    }
    if envelope_bytes.len() < 27 + 16 {
        return Err(ProtocolError::EnvelopeCrypto);
    }
    let dt = DocType::from_u8(envelope_bytes[0]).ok_or(ProtocolError::EnvelopeCrypto)?;
    let schema_version = u16::from_be_bytes([envelope_bytes[1], envelope_bytes[2]]);
    let nonce = &envelope_bytes[3..27];
    let sealed = &envelope_bytes[27..];
    let mut aad = Vec::with_capacity(6 + 1 + 2 + 8);
    aad.extend_from_slice(mv_crypto::CATALOG_ENVELOPE_AAD_PREFIX);
    aad.push(dt as u8);
    aad.extend_from_slice(&schema_version.to_be_bytes());
    aad.extend_from_slice(&seq.to_be_bytes());
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::XChaCha20Poly1305;
    let pt = XChaCha20Poly1305::new_from_slice(catalog_key)
        .unwrap()
        .decrypt(
            chacha20poly1305::XNonce::from_slice(nonce),
            Payload { msg: sealed, aad: &aad },
        )
        .map_err(|_| ProtocolError::EnvelopeCrypto)?;
    Ok((dt, schema_version, pt))
}

// ---------------------------------------------------------------------------
// Versioning helpers (D23)
// ---------------------------------------------------------------------------

/// Every protocol object carries schema name + major.minor; unknown major ⇒ reject.
pub fn check_version(schema: &str, major: u16, expected_schema: &str, expected_major: u16) -> Result<(), ProtocolError> {
    if schema != expected_schema {
        return Err(ProtocolError::SchemaMismatch { expected: expected_schema.to_string(), got: schema.to_string() });
    }
    if major != expected_major {
        return Err(ProtocolError::UnsupportedMajor(major));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Bootstrap record (SRD §8.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BootstrapIdentity {
    pub signing_algorithm: String,
    pub signing_public_key: String, // base64(32)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BootstrapCatalog {
    pub mode: String, // "open" | "restricted"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_secret: Option<String>, // base64(32), present iff open
    pub catalog_salt: String,           // base64(16)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MetadataChannelRef {
    pub provider: String,
    pub invite_hash: String,
    pub channel_id_hint: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub publisher_id: String,
    pub identity: BootstrapIdentity,
    pub catalog: BootstrapCatalog,
    pub metadata_channels: Vec<MetadataChannelRef>,
    pub display_name: String,
    pub registry_sequence: u64,
    pub issued_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_record_hash: Option<String>,
    /// v3.2 (minor >= 1): where UPDATED bootstrap records are published (§8.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_channel: Option<MetadataChannelRef>,
    /// v3.4 (minor >= 2): the publisher's BIP-340 Nostr public key (x-only,
    /// 64 lowercase hex) derived from the identity seed (SRD §7.1/§8.7.3).
    /// REQUIRED on kind-30078 fabric records; tolerated absent on Telegram
    /// paths (pre-v3.4 records).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nostr_pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Bootstrap {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, self.major, "mv.bootstrap", 1)?;
        if self.publisher_id.len() != 4 + 32 || !self.publisher_id.starts_with("pub_") {
            return Err(ProtocolError::Validation("publisher_id malformed".into()));
        }
        if self.identity.signing_algorithm != "Ed25519" {
            return Err(ProtocolError::Validation("signing_algorithm must be Ed25519".into()));
        }
        let pk = unb64(&self.identity.signing_public_key).ok_or_else(|| ProtocolError::Validation("bad signing_public_key b64".into()))?;
        if pk.len() != 32 {
            return Err(ProtocolError::Validation("signing_public_key must be 32 bytes".into()));
        }
        // Derive publisher id from embedded key and compare (SRD §8.5).
        let vk = VerifyingKey::from_bytes(pk[..32].try_into().unwrap()).map_err(|_| ProtocolError::Validation("bad ed25519 key".into()))?;
        let fp = Sha256::digest(vk.to_bytes());
        let derived = format!("pub_{}", hex(&fp[..16]));
        if derived != self.publisher_id {
            return Err(ProtocolError::Validation(format!(
                "publisher_id mismatch: embedded key derives {derived}"
            )));
        }
        if self.catalog.mode != "open" && self.catalog.mode != "restricted" {
            return Err(ProtocolError::Validation("catalog.mode must be open|restricted".into()));
        }
        if self.catalog.mode == "open" && self.catalog.catalog_secret.is_none() {
            return Err(ProtocolError::Validation("open mode requires catalog_secret".into()));
        }
        if self.catalog.mode == "restricted" && self.catalog.catalog_secret.is_some() {
            return Err(ProtocolError::Validation("restricted mode must omit catalog_secret".into()));
        }
        let salt = unb64(&self.catalog.catalog_salt).ok_or_else(|| ProtocolError::Validation("bad catalog_salt b64".into()))?;
        if salt.len() != 16 {
            return Err(ProtocolError::Validation("catalog_salt must be 16 bytes".into()));
        }
        if self.metadata_channels.is_empty() {
            return Err(ProtocolError::Validation("metadata_channels must not be empty".into()));
        }
        Ok(())
    }

    /// Full untrusted-envelope verification: extract embedded key, then verify.
    pub fn verify_from_bytes(envelope_bytes: &[u8]) -> Result<Bootstrap, ProtocolError> {
        if envelope_bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(ProtocolError::TooLarge { bound: MAX_ENVELOPE_BYTES, got: envelope_bytes.len() });
        }
        let probe: Bootstrap = serde_json::from_slice(envelope_bytes).map_err(|e| ProtocolError::Json(e.to_string()))?;
        probe.schema_name_major()?;
        let pk = unb64(&probe.identity.signing_public_key).ok_or_else(|| ProtocolError::BadSignature)?;
        let vk = VerifyingKey::from_bytes(pk[..].try_into().map_err(|_| ProtocolError::BadSignature)?)
            .map_err(|_| ProtocolError::BadSignature)?;
        let doc: Bootstrap = verify_document(envelope_bytes, &vk)?;
        doc.validate()?;
        Ok(doc)
    }

    fn schema_name_major(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, self.major, "mv.bootstrap", 1)
    }
}

// ---------------------------------------------------------------------------
// Storage-channel registry (SRD §10.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RegistryChannel {
    pub label: String,
    pub invite_hash: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub publisher_id: String,
    pub registry_revision: u64,
    pub channels: Vec<RegistryChannel>,
    pub issued_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Registry {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, self.major, "mv.registry", 1)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Title metadata shared between snapshot/event/manifest (SRD §11.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExternalId {
    pub provider: String, // imdb | tmdb | tvdb
    pub entity: String,   // movie | series
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TitleMeta {
    pub kind: String, // movie | series | episode
    pub primary_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_year: Option<i64>,
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub synopsis: Option<String>,
    pub external_ids: Vec<ExternalId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SeriesCoords {
    pub season: i64,
    pub episode: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AudioTrack {
    pub index: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang_bcp47: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubtitleTrack {
    pub index: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang_bcp47: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    pub forced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VideoInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseInfo {
    pub label: String,
    pub original_filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    pub file_size: u64,
    pub file_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    pub video: VideoInfo,
    pub audio_tracks: Vec<AudioTrack>,
    pub subtitle_tracks: Vec<SubtitleTrack>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(flatten)]
    pub extra: ProvenanceExtra,
}

/// Flat provenance keys like "video.codec" — kept as a typed set of the
/// documented keys to avoid unbounded maps in signed documents.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceExtra {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "video.codec")]
    pub video_codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "video.hdr")]
    pub video_hdr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_tracks: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_tracks: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub synopsis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ids: Option<String>,
}

// ---------------------------------------------------------------------------
// Manifest (SRD §11.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ObjectLocation {
    pub channel_id: i64,
    pub invite_label: String,
    pub message_id: i64,
    pub document_id: String,
    pub access_hash: String,
    pub file_reference: String, // base64, perishable
    pub is_primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ObjectEntry {
    pub object_id: String,
    pub object_index: u64,
    pub encrypted_size: u64,
    pub object_sha256: String,
    pub record_first: u64,
    pub record_count: u64,
    pub record_wire_size: u64,
    pub locations: Vec<ObjectLocation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TelegramLimitsAtPublish {
    pub upload_max_fileparts: u64,
    pub effective_max_object_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClientInfo {
    pub app: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PublishConfigSnapshot {
    pub distribution_policy: String,
    pub replica_count: u64,
    pub object_target_bytes: u64,
    pub telegram_limits_at_publish: TelegramLimitsAtPublish,
    pub upload_part_bytes: u64,
    pub client: ClientInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DekEnvelopeField {
    pub wrap_nonce: String,
    pub wrapped_dek: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EncryptionInfo {
    pub aead: String,
    pub format_version: u16,
    pub record_size: u64,
    pub record_count: u64,
    pub nonce_prefix: String, // base64(16)
    pub dek_envelope: DekEnvelopeField,
    pub encrypted_size: u64,
    pub content_hash_algo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubtitleAsset {
    pub lang_bcp47: String,
    pub format: String,
    pub object_id: String,
    pub locations: Vec<ObjectLocation>,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub manifest_hash: String, // hex(sha256 of full published envelope bytes)
    pub release_id: String,
    pub revision: u64,
    pub title_id: String,
    pub publisher_id: String,
    pub created_at: String,
    pub published_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_manifest_hash: Option<String>,
    pub title: TitleMeta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<SeriesCoords>,
    pub release: ReleaseInfo,
    pub provenance: Provenance,
    pub encryption: EncryptionInfo,
    pub objects: Vec<ObjectEntry>,
    pub publish_config: PublishConfigSnapshot,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_assets: Vec<SubtitleAsset>,
    /// v3.2 additive (§11.4): AI enrichment snapshot (mv.ai-meta), null when AI disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_enrichment: Option<serde_json::Value>,
    /// v3.6 additive (MV-110): hex(SHA-256) Merkle root over the per-record
    /// CIPHERTEXT digests in manifest order (mv_protocol::merkle::root).
    /// Diagnostic key-independent corruption triage; None on older manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_merkle_root: Option<String>,
    pub status: String, // active | withdrawn
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Manifest {
    /// Structural validation (SRD §11.2 rule 3). Checked arithmetic only.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, self.major, "mv.manifest", 1)?;
        let v = |c: bool, m: &str| -> Result<(), ProtocolError> {
            if c { Ok(()) } else { Err(ProtocolError::Validation(m.into())) }
        };
        v(self.objects.len() <= MAX_OBJECTS_PER_RELEASE, "too many objects")?;
        v(!self.objects.is_empty(), "manifest must have ≥1 object")?;
        v(
            self.encryption.record_size == 1_048_576
                || self.encryption.record_size == 2_097_152
                || self.encryption.record_size == 4_194_304,
            "record_size must be 1|2|4 MiB",
        )?;
        v(self.encryption.content_hash_algo == "sha256", "content_hash_algo must be sha256")?;
        v(self.encryption.aead == "XChaCha20-Poly1305", "aead must be XChaCha20-Poly1305")?;
        // record_count == ceil(file_size / record_size)
        let expected_count = if self.release.file_size == 0 {
            1 // empty release = one tag-only record (validated below)
        } else {
            self.release.file_size.div_ceil(self.encryption.record_size)
        };
        v(self.encryption.record_count == expected_count, "record_count != ceil(file_size/record_size)")?;
        // Σ object.encrypted_size == encryption.encrypted_size
        let mut sum: u64 = 0;
        let mut next_record: u64 = 0;
        for o in &self.objects {
            v(o.locations.len() >= 1, "object needs ≥1 location")?;
            v(o.locations.len() <= MAX_LOCATIONS_PER_OBJECT, "too many locations")?;
            v(o.locations.iter().filter(|l| l.is_primary).count() == 1, "exactly one primary location")?;
            v(o.record_first == next_record, "object record ranges not contiguous")?;
            v(o.record_count >= 1, "object must pack ≥1 record")?;
            // uniform wire size inside object; tail record derived
            v(o.record_wire_size == self.encryption.record_size + 16, "record_wire_size != record_size+16")?;
            let uniform = o
                .record_count
                .checked_sub(1)
                .and_then(|c| c.checked_mul(o.record_wire_size))
                .ok_or_else(|| ProtocolError::Validation("overflow in object sizes".into()))?;
            let tail = o
                .encrypted_size
                .checked_sub(uniform)
                .ok_or_else(|| ProtocolError::Validation("object smaller than uniform records".into()))?;
            v(tail >= if self.release.file_size == 0 { 16 } else { 17 }, "tail record wire size too small")?;
            v(tail <= o.record_wire_size, "tail record wire size > record_wire_size")?;
            // last object's tail must match final record's short plaintext (if any)
            next_record = next_record.checked_add(o.record_count).ok_or_else(|| ProtocolError::Validation("overflow record index".into()))?;
            sum = sum.checked_add(o.encrypted_size).ok_or_else(|| ProtocolError::Validation("overflow Σ encrypted_size".into()))?;
            v(o.object_sha256.len() == 64, "object_sha256 must be 64 hex")?;
        }
        v(next_record == self.encryption.record_count, "Σ object.record_count != record_count")?;
        v(sum == self.encryption.encrypted_size, "Σ object.encrypted_size != encryption.encrypted_size")?;
        // expected total encrypted size
        let expected_enc = self
            .encryption
            .record_count
            .checked_sub(1)
            .and_then(|c| c.checked_mul(self.encryption.record_size + 16))
            .and_then(|u| {
                let last_plain = self.release.file_size % self.encryption.record_size;
                let last = if last_plain == 0 && self.release.file_size > 0 {
                    self.encryption.record_size
                } else if self.release.file_size == 0 {
                    0
                } else {
                    last_plain
                };
                u.checked_add(last + 16)
            })
            .ok_or_else(|| ProtocolError::Validation("overflow expected encrypted_size".into()))?;
        if self.release.file_size == 0 {
            v(self.encryption.encrypted_size == 16, "empty release must be exactly one tag")?;
        } else {
            v(self.encryption.encrypted_size == expected_enc, "encrypted_size mismatch")?;
        }
        v(self.status == "active" || self.status == "withdrawn", "status must be active|withdrawn")?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Snapshot (SRD §12.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SnapshotQuality {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr: Option<String>,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_langs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_langs: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SnapshotSeriesCoords {
    pub season: i64,
    pub episode: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SnapshotEntry {
    pub title_id: String,
    pub release_id: String,
    pub manifest_hash: String,
    pub kind: String,
    pub primary_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    pub external_ids: Vec<ExternalId>,
    pub search_blob: String,
    pub quality: SnapshotQuality,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<SnapshotSeriesCoords>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub publisher_id: String,
    pub seq: u64,
    pub entries: Vec<SnapshotEntry>,
    pub issued_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Snapshot {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, self.major, "mv.snapshot", 1)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Event (SRD §12.4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub schema: String,
    pub major: u16,
    pub minor: u16,
    pub publisher_id: String,
    pub seq: u64,
    pub prev_event_hash: Option<String>,
    pub event: String, // release_added | release_updated | release_withdrawn | title_updated
    pub payload: SnapshotEntry,
    pub issued_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Event {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, self.major, "mv.event", 1)?;
        matches!(
            self.event.as_str(),
            "release_added" | "release_updated" | "release_withdrawn" | "title_updated"
        )
        .then_some(())
        .ok_or_else(|| ProtocolError::Validation(format!("unknown event kind {}", self.event)))
    }
}

// ---------------------------------------------------------------------------
// Key rotation (SRD §7.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KeyRotate {
    pub schema: String,
    pub from: String,
    pub to: String,
    pub new_key: String, // base64(32)
    pub issued_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl KeyRotate {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        check_version(&self.schema, 1, "mv.keyrotate", 1)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ID helpers (SRD §7.1, §13.1 step 5)
// ---------------------------------------------------------------------------

pub fn publisher_id_from_public_key(pk: &[u8; 32]) -> String {
    let fp = Sha256::digest(pk);
    format!("pub_{}", hex(&fp[..16]))
}

pub fn title_id_from_key(normalized_title_key: &str) -> String {
    let h = Sha256::digest(normalized_title_key.as_bytes());
    format!("ti_{}", hex(&h[..16]))
}

pub fn normalized_title_key(kind: &str, imdb_id: Option<&str>, primary_title: &str, year: Option<i64>) -> String {
    match imdb_id {
        Some(id) => format!("{kind}|{id}"),
        None => format!("{}|{}|{}", kind, primary_title.to_lowercase(), year.map(|y| y.to_string()).unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use rand::RngCore;

    fn test_key() -> SigningKey {
        let mut seed = [0u8; 32];
        seed[0] = 1;
        SigningKey::from_bytes(&seed)
    }

    fn sample_bootstrap() -> Bootstrap {
        let sk = SigningKey::from_bytes(&[42u8; 32]);
        let vk = sk.verifying_key();
        Bootstrap {
            schema: "mv.bootstrap".into(),
            major: 1,
            minor: 0,
            publisher_id: publisher_id_from_public_key(&vk.to_bytes()),
            identity: BootstrapIdentity {
                signing_algorithm: "Ed25519".into(),
                signing_public_key: b64(&vk.to_bytes()),
            },
            catalog: BootstrapCatalog {
                mode: "open".into(),
                catalog_secret: Some(b64(&[7u8; 32])),
                catalog_salt: b64(&[8u8; 16]),
            },
            metadata_channels: vec![MetadataChannelRef {
                provider: "telegram".into(),
                invite_hash: "t.me/+abc".into(),
                channel_id_hint: None,
            }],
            display_name: "Test Shelf".into(),
            registry_sequence: 3,
            issued_at: "2026-12-25T00:00:00Z".into(),
            previous_record_hash: None,
            directory_channel: None,
        nostr_pubkey: None,
            signature: None,
        }
    }

    #[test]
    fn canonical_roundtrip_and_signature_envelope() {
        let doc = sample_bootstrap();
        let sk = test_key();
        let envelope = sign_document(&doc, &sk).unwrap();
        // signature field appended last
        let s = String::from_utf8(envelope.clone()).unwrap();
        assert!(s.ends_with("\"}"));
        assert!(s.contains("\"signature\":"));
        let vk = sk.verifying_key();
        let back: Bootstrap = verify_document(&envelope, &vk).unwrap();
        assert_eq!(back, doc);
        // tampering fails
        let mut tampered = envelope.clone();
        let idx = tampered.len() - 60;
        tampered[idx] ^= 1;
        assert!(verify_document::<Bootstrap>(&tampered, &vk).is_err());
    }

    #[test]
    fn bootstrap_self_verify_rejects_key_id_mismatch() {
        let mut doc = sample_bootstrap();
        doc.publisher_id = "pub_ffffffffffffffffffffffffffffffff".into();
        let sk = test_key();
        let env = sign_document(&doc, &sk).unwrap();
        assert!(Bootstrap::verify_from_bytes(&env).is_err());
        // seq regression rules are consumer-side; here schema check only
        let good = sample_bootstrap();
        let sk2 = SigningKey::from_bytes(&[42u8; 32]); // matches sample_bootstrap's key
        let env2 = sign_document(&good, &sk2).unwrap();
        assert!(Bootstrap::verify_from_bytes(&env2).is_ok());
    }

    #[test]
    fn envelope_seal_open_roundtrip() {
        let key = [9u8; 32];
        let inner = serde_json::json!({"hello": "world"});
        let seal = seal_envelope(&key, DocType::Snapshot, 1, 42, &serde_json::to_vec(&inner).unwrap()).unwrap();
        let (dt, ver, pt) = open_envelope(&key, &seal, 42).unwrap();
        assert_eq!(dt, DocType::Snapshot);
        assert_eq!(ver, 1);
        assert_eq!(pt, serde_json::to_vec(&inner).unwrap());
        // wrong seq fails
        assert!(open_envelope(&key, &seal, 43).is_err());
        // corrupted fails
        let mut s2 = seal.clone();
        let n = s2.len() - 1;
        s2[n] ^= 1;
        assert!(open_envelope(&key, &s2, 42).is_err());
    }

    #[test]
    fn unknown_major_rejected() {
        let mut doc = sample_bootstrap();
        doc.major = 2;
        assert!(doc.validate().is_err());
    }
}

/// v3.6 (MV-110, review §10 "manifest integrity"): diagnostic Merkle index over
/// the per-record CIPHERTEXT digests. Auth/integrity is already per-record
/// AEAD under the manifest-bound DEK; the root adds key-independent corruption
/// triage: a consumer (or the publisher) can recompute the tree from fetched
/// ciphertext and pinpoint WHICH record is damaged without holding the DEK.
///
/// Tree rule (documented, frozen): leaves are the 32-byte SHA-256 of each
/// record's ciphertext IN MANIFEST ORDER; internal nodes are
/// SHA-256(left || right); an odd node at any level is paired WITH ITSELF
/// (Bitcoin-style duplication); a single leaf is the root itself; zero
/// records hash the empty string.
pub mod merkle {
    use sha2::{Digest, Sha256};

    fn hash_pair(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(a);
        h.update(b);
        h.finalize().into()
    }

    pub fn root(leaves: &[[u8; 32]]) -> [u8; 32] {
        if leaves.is_empty() {
            let mut h = Sha256::new();
            return h.finalize().into();
        }
        let mut level: Vec<[u8; 32]> = leaves.to_vec();
        while level.len() > 1 {
            let mut next = Vec::with_capacity(level.len().div_ceil(2));
            let mut it = level.chunks(2);
            for pair in &mut it {
                let (a, b) = match pair {
                    [a, b] => (a, b),
                    [a] => (a, a), // odd node duplicated
                    _ => unreachable!("chunks(2) yields 1 or 2"),
                };
                next.push(hash_pair(a, b));
            }
            level = next;
        }
        level[0]
    }
}

#[cfg(test)]
mod merkle_tests {
    use super::{merkle, sha256_bytes};

    #[test]
    fn v36_merkle_properties() {
        // determinism + order sensitivity
        let a = [[1u8; 32], [2u8; 32], [3u8; 32]];
        let b = [[1u8; 32], [2u8; 32], [3u8; 32]];
        let c = [[3u8; 32], [2u8; 32], [1u8; 32]];
        assert_eq!(merkle::root(&a), merkle::root(&b), "deterministic");
        assert_ne!(merkle::root(&a), merkle::root(&c), "order-sensitive");
        // odd-node duplication rule is stable (5 leaves)
        let five: Vec<[u8; 32]> = (0..5u32).map(|i| {
            let mut l = [0u8; 32];
            l[0] = i as u8;
            l
        }).collect();
        let r1 = merkle::root(&five);
        let r2 = merkle::root(&five);
        assert_eq!(r1, r2);
        // single leaf is the root itself
        let one = [[9u8; 32]];
        assert_eq!(merkle::root(&one), [9u8; 32]);
        // empty hashes the empty string
        assert_eq!(merkle::root(&[]), sha256_bytes(&[]));
        // any single-leaf change changes the root (triage value)
        let mut four = five.clone();
        four.truncate(4);
        let mut tampered = four.clone();
        tampered[2] = [7u8; 32];
        assert_ne!(merkle::root(&four), merkle::root(&tampered));
    }
}

