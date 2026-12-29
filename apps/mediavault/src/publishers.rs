//! Bootstrap record creation (SRD §8.2). Fabric publishing lives in
//! pipeline.rs (§8.7.5); paste mirrors were removed in v3.4 (§8.8).

use mv_identity::PublisherIdentity;
use mv_protocol::{
    b64, Bootstrap, BootstrapCatalog, BootstrapIdentity, MetadataChannelRef,
};

/// Build the current bootstrap record from identity + metadata channel config.
pub fn build_bootstrap(
    identity: &PublisherIdentity,
    metadata_invite: &str,
    display_name: &str,
    registry_sequence: u64,
    previous_record_hash: Option<String>,
    directory_ref: Option<MetadataChannelRef>,
) -> Bootstrap {
    let vk = identity.signing.verifying_key();
    Bootstrap {
        schema: "mv.bootstrap".into(),
        major: 1,
        minor: 1,
        publisher_id: identity.publisher_id(),
        identity: BootstrapIdentity {
            signing_algorithm: "Ed25519".into(),
            signing_public_key: b64(&vk.to_bytes()),
        },
        catalog: BootstrapCatalog {
            // open mode (default): catalog_secret travels inside the bootstrap
            // record — anti-storage-provider secrecy, not DRM (SRD §8.4)
            mode: "open".into(),
            catalog_secret: Some(b64(&identity.catalog_secret)),
            catalog_salt: b64(&identity.catalog_salt),
        },
        metadata_channels: vec![MetadataChannelRef {
            provider: "telegram".into(),
            invite_hash: metadata_invite.to_string(),
            channel_id_hint: None,
        }],
        directory_channel: directory_ref,
        nostr_pubkey: Some(mv_nostr::keys::nostr_pubkey_hex_from_seed(&identity.nostr_seed())
            .expect("valid secp256k1 secret from seed")),
        display_name: display_name.to_string(),
        registry_sequence,
        issued_at: mv_store::now_rfc3339(),
        previous_record_hash,
        signature: None,
    }
}

