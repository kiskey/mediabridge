//! mv-nostr: the Nostr discovery fabric (SRD v3.4 §8.7). NIP-01 events,
//! BIP-340 keys/signatures, the NostrTransport abstraction with a full
//! in-memory mock relay (default build) and a real WebSocket client behind
//! `live-nostr`, shard fabric math, redundant quorum publishing, parallel
//! shard discovery, and the frozen 5-step verification chain (§8.7.3).

pub mod error;
pub mod event;
pub mod fabric;
pub mod keys;
pub mod mock;
pub mod transport;
pub mod verify;

pub use error::{FabricReject, NostrError, RejectReason};
pub use event::{NostrEvent, MV_EVENT_KIND, MV_SCHEMA_MARKER};
pub use fabric::{
    build_publisher_event, build_shard_index_event, discover, fetch_shard_index, parse_shard_index,
    publish_fabric, publish_tier, root_relays, shard_of, shard_relays, DiscoveryReport, PublishReport,
    RelayWrite, ShardIndex, ShardRelays,
};
pub use transport::NostrFilter;
pub use keys::{nostr_keypair_from_seed, nostr_pubkey_hex_from_seed};
pub use mock::{transport_for, MockNostrFabric};
pub use transport::{NostrTransport, RelayAck};
pub use verify::{verify_event, verify_publisher_record, AcceptedRecord};

#[cfg(feature = "live-nostr")]
pub mod live;
#[cfg(feature = "live-nostr")]
pub use live::{subscribe_updates, LiveNostrTransport, UpdateRx};

