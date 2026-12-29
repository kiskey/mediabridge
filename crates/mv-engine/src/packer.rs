//! Encrypt + pack streaming (SRD §13.1 step 6): stream-read the file, encrypt
//! records, write object files under a staging directory, computing per-object
//! SHA-256 while writing. Objects are cut at record boundaries.

use crate::layout;
use mv_crypto::{ReleaseCtx, DEK_LEN, NONCE_PREFIX_LEN};
use mv_protocol::ProtocolError;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PackerError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Protocol(#[from] ProtocolError),
}

pub struct PackerResult {
    pub objects: Vec<ObjectInfo>,
    pub encrypted_size: u64,
    pub record_count: u64,
    /// SHA-256 of the ORIGINAL plaintext file, computed while streaming.
    pub file_sha256: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct ObjectInfo {
    pub object_index: u64,
    pub staging_path: PathBuf,
    pub object_sha256: [u8; 32],
    pub encrypted_size: u64,
    pub record_first: u64,
    pub record_count: u64,
    /// v3.8 (SRD §13.1.3): the seal generation tuple "size:mtime_ns:inode"
    /// recorded when this artifact was sealed (fsync + chmod 0400). `None`
    /// only for artifacts staged by pre-v3.8 binaries (legacy).
    pub sealed_stat: Option<String>,
}

/// v3.8 (SRD §13.1.3): the immutability tuple of a path —
/// "size:mtime_ns:inode". Any later modification, truncation or replacement
/// of the file changes at least one component.
pub fn stat_tuple(path: &Path) -> std::io::Result<String> {
    let md = std::fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}:{}", md.len(), md.mtime_nsec(), md.ino()))
    }
    #[cfg(not(unix))]
    {
        use std::time::UNIX_EPOCH;
        let mtime_ns = md
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Ok(format!("{}:{}:0", md.len(), mtime_ns))
    }
}

/// v3.8 (SRD §13.1.3): SEAL a finished staged object — flush, fsync, chmod
/// 0400, record the generation tuple. Returns the tuple, or `None` when the
/// platform could NOT enforce read-onlyness (§13.1.3 rule 6: a failed seal
/// means the fingerprint may never be trusted — the publish gate must
/// re-hash in full on every attempt; never trade integrity for speed).
fn seal_object_file(path: &Path, file: &mut std::fs::File) -> Result<Option<String>, PackerError> {
    use std::io::Write;
    file.flush()?;
    file.sync_all()?;
    let tuple = stat_tuple(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // 0400 = owner read-only: the artifact is immutable from here on.
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400)) {
            Ok(()) => Ok(Some(tuple)),
            // seal not enforced → no trusted generation tuple (rule 6)
            Err(_) => Ok(None),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tuple;
        Ok(None) // non-unix platforms cannot enforce the seal
    }
}

/// Stream-encrypt a file into staged object files.
///
/// `release_id` = 12 raw bytes, `nonce_prefix` = 16 raw bytes.
/// `on_sealed` (v3.8 SRD §13.1.5) fires after each object is sealed — the
/// publish path overlaps upload with staging at object granularity. It runs
/// on the packer's thread; callers bridge to async via `blocking_send`.
pub fn encrypt_and_pack_streaming(
    source_path: &Path,
    staging_dir: &Path,
    file_size: u64,
    record_size: u64,
    object_target_bytes: u64,
    dek: &[u8; DEK_LEN],
    nonce_prefix: &[u8; NONCE_PREFIX_LEN],
    release_id: &[u8; 12],
    on_sealed: &mut dyn FnMut(&ObjectInfo) -> Result<(), PackerError>,
) -> Result<PackerResult, PackerError> {
    let ctx = ReleaseCtx::from_dek(dek, *release_id, *nonce_prefix);
    let count = layout::record_count(file_size, record_size);
    // total encrypted size
    let total: u64 = (0..count)
        .map(|i| layout::record_wire_size(i, file_size, record_size))
        .try_fold(0u64, |a, b| a.checked_add(b))
        .ok_or(ProtocolError::Validation("overflow".into()))?;
    let plans = layout::cut_objects(total, record_size, file_size, object_target_bytes)?;

    std::fs::create_dir_all(staging_dir)?;
    let mut file = std::fs::File::open(source_path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; record_size as usize];
    let mut objects = Vec::new();
    let mut record_index: u64 = 0;
    let mut encrypted_size_total: u64 = 0;

    for (oi, plan) in plans.iter().enumerate() {
        let path = staging_dir.join(format!("obj-{oi}.mvo"));
        // a leftover sealed (0400) artifact from an interrupted attempt must
        // not break re-staging (File::create needs write permission)
        let _ = std::fs::remove_file(&path);
        // keep the File handle so the seal can fsync it (BufWriter owns it)
        let mut file_handle = std::fs::File::create(&path)?;
        let mut obj_hash = Sha256::new();
        let mut obj_size: u64 = 0;
        {
            let mut out = std::io::BufWriter::new(&mut file_handle);
            for i in 0..plan.record_count {
                let idx = record_index + i;
                let plain_len = if idx + 1 == count && file_size > 0 {
                    (file_size - idx * record_size) as usize
                } else if file_size == 0 {
                    0
                } else {
                    record_size as usize
                };
                let mut read_total = 0usize;
                while read_total < plain_len {
                    let n = file.read(&mut buf[read_total..plain_len])?;
                    if n == 0 {
                        return Err(PackerError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "source shorter than declared size",
                        )));
                    }
                    read_total += n;
                    hasher.update(&buf[read_total - n..read_total]);
                }
                let wire = mv_crypto::encrypt_record(&ctx, idx, &buf[..plain_len])
                    .map_err(|_e| ProtocolError::EnvelopeCrypto)?;
                use std::io::Write;
                out.write_all(&wire)?;
                obj_hash.update(&wire);
                obj_size += wire.len() as u64;
            }
            use std::io::Write;
            out.flush()?;
        } // BufWriter dropped here — releases the File borrow for sealing
        // v3.8 (SRD §13.1.3): seal — fsync + stat tuple + chmod 0400
        let sealed_stat = seal_object_file(&path, &mut file_handle)?;
        record_index += plan.record_count;
        encrypted_size_total += obj_size;
        let info = ObjectInfo {
            object_index: oi as u64,
            staging_path: path,
            object_sha256: obj_hash.finalize().into(),
            encrypted_size: obj_size,
            record_first: plan.record_first,
            record_count: plan.record_count,
            sealed_stat,
        };
        on_sealed(&info)?;
        objects.push(info);
    }
    let file_sha256: [u8; 32] = hasher.finalize().into();
    debug_assert_eq!(encrypted_size_total, total);
    Ok(PackerResult { objects, encrypted_size: total, record_count: count, file_sha256 })
}

/// Stream-encrypt a file into staged object files (no streaming callback).
pub fn encrypt_and_pack(
    source_path: &Path,
    staging_dir: &Path,
    file_size: u64,
    record_size: u64,
    object_target_bytes: u64,
    dek: &[u8; DEK_LEN],
    nonce_prefix: &[u8; NONCE_PREFIX_LEN],
    release_id: &[u8; 12],
) -> Result<PackerResult, PackerError> {
    encrypt_and_pack_streaming(
        source_path,
        staging_dir,
        file_size,
        record_size,
        object_target_bytes,
        dek,
        nonce_prefix,
        release_id,
        &mut |_| Ok(()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mv_crypto::decrypt_record;

    fn rs() -> u64 {
        1_048_576
    }

    #[test]
    fn pack_decrypt_roundtrip_multi_object() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.bin");
        let staging = dir.path().join("staging");
        // 2.5 records worth of data + a remainder
        let data: Vec<u8> = (0..2 * rs() as usize + 500_000usize)
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&src, &data).unwrap();
        let dek = [9u8; 32];
        let np = [8u8; 16];
        let rid = [7u8; 12];
        let target = rs() + 16 + 16; // first object holds 1 record (rs+16), second the rest
        let result = encrypt_and_pack(
            &src,
            &staging,
            data.len() as u64,
            rs(),
            // force 2 objects: target fits record 0 + record 1? record wire = rs+16
            rs() + 16 + 16, // first object holds 1 record (rs+16), second the rest
            &dek,
            &np,
            &rid,
        )
        .unwrap();
        assert!(result.objects.len() >= 2);
        let expected = mv_crypto::sha256(&data);
        assert_eq!(result.file_sha256, expected, "streaming hash matches SHA-256 of original");

        // decrypt every record from the staged objects and reassemble
        let ctx = ReleaseCtx::from_dek(&dek, rid, np);
        let mut reassembled = Vec::with_capacity(data.len());
        for (oi, o) in result.objects.iter().enumerate() {
            let bytes = std::fs::read(&o.staging_path).unwrap();
            assert_eq!(bytes.len() as u64, o.encrypted_size);
            assert_eq!(mv_crypto::sha256(&bytes), o.object_sha256);
            let mut offset = 0usize;
            for i in 0..o.record_count {
                let idx = o.record_first + i;
                let plain_len = if idx + 1 == result.record_count {
                    (data.len() as u64 - idx * rs()).min(rs()) as usize
                } else {
                    rs() as usize
                };
                let wire = &bytes[offset..offset + plain_len + 16];
                let pt = decrypt_record(&ctx, idx, wire).unwrap();
                reassembled.extend_from_slice(&pt);
                offset += plain_len + 16;
            }
            let _ = oi;
        }
        assert_eq!(reassembled, data, "full-decrypt equals original bytes");
    }

    #[test]
    fn pack_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("empty.bin");
        std::fs::write(&src, b"").unwrap();
        let staging = dir.path().join("staging");
        let dek = [1u8; 32];
        let r = encrypt_and_pack(&src, &staging, 0, rs(), 1_800_000_000, &dek, &[2u8; 16], &[3u8; 12]).unwrap();
        assert_eq!(r.record_count, 1);
        assert_eq!(r.objects.len(), 1);
        assert_eq!(r.objects[0].encrypted_size, 16); // tag-only record
    }
}

