//! mv-engine: record/object mapping, range assembly, caches, replica health,
//! distribution policies (SRD §10, §14.4–§14.7, §20 RangeSource contract).

pub mod layout;
pub mod packer;
pub mod range;
pub mod session;
pub mod disk_cache;

pub use layout::{assign_replicas, 
    cut_objects, first_covering_record, object_for_record, record_wire_size, record_count,
    ObjectPlan,
};
pub use packer::{encrypt_and_pack, encrypt_and_pack_streaming, ObjectInfo, PackerResult};
pub use range::{RangeSource, ReplicaHealth, EngineConfig, EngineError, DEFAULT_RECORD_CACHE_MIB, RangeStats, RangeStatsSnapshot};
pub use session::{PlaybackSession, SessionCache};
pub use disk_cache::DiskCache;
