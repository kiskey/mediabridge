//! v3.6 benchmark harness (SRD v3.6 §0.2 ← review §11).
//!
//! Deterministic, dependency-free scenarios over the in-memory mock transport
//! with injected per-call latency — they measure ENGINE behavior (parallel
//! upload scaling, parallel chunk download, batched sync apply), not network
//! conditions. A live-credential variant would need an operator session; the
//! SRD keeps live MB/s targets as acceptance criteria for a live run.
//!
//! Usage: `cargo run -p mv-bench --release [-- <scenario-filter>]`

use mv_engine::layout;
use mv_protocol::{
    DekEnvelopeField, EncryptionInfo, Manifest, ObjectEntry, ObjectLocation, Provenance,
    ProvenanceExtra, PublishConfigSnapshot, ClientInfo, ReleaseInfo, TitleMeta, VideoInfo,
};
use mv_telegram::engine::{upload_engine, DownloadEngineConfig, UploadEngineConfig};
use mv_telegram::{MockTransport, TelegramGovernor, TelegramTransport, UploadJournalSink};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

struct NullJournal;
impl UploadJournalSink for NullJournal {
    fn ack_part(&self, _: i64, _: u32) {}
    fn note_state(&self, _: &str) {}
    fn note_uploaded(&self, _: &mv_telegram::UploadedDocument) {}
    fn resume_file_id(&self) -> Option<i64> {
        None
    }
    fn resume_next_part(&self) -> u32 {
        0
    }
}

fn mbps(bytes: u64, elapsed: Duration) -> f64 {
    bytes as f64 / 1_048_576.0 / elapsed.as_secs_f64().max(1e-9)
}

fn row(name: &str, detail: &str, elapsed: Duration, bytes: u64, extra: &str) {
    println!(
        "{name:<34} {detail:<26} {elapsed_ms:>9.0} ms {mbps:>8.1} MiB/s  {extra}",
        elapsed_ms = elapsed.as_secs_f64() * 1000.0,
        mbps = mbps(bytes, elapsed),
    );
}

/// Scenario 1 (review §11 upload throughput): the SAME upload at inflight=1
/// (the v3.5 sequential behavior) vs the v3.6 adaptive pipeline at inflight=8,
/// with 20 ms injected per-part latency. Shows the parallelism win exactly.
async fn bench_upload_scaling() -> anyhow::Result<()> {
    const SIZE: usize = 8 * 1024 * 1024;
    let data: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
    let mut results = Vec::new();
    for inflight in [1usize, 8] {
        let mt = Arc::new(MockTransport::new());
        mt.set_faults(mv_telegram::mock::Faults { part_delay_ms: 20, ..Default::default() });
        let ch = mt.add_channel("bench");
        let t0 = Instant::now();
        let cfg = UploadEngineConfig { part_size: 524288, inflight_parts: inflight, ..Default::default() };
        upload_engine(
            Arc::clone(&mt) as Arc<dyn TelegramTransport>,
            Arc::new(TelegramGovernor::new()),
            ch.clone(),
            Box::new(std::io::Cursor::new(data.clone())),
            SIZE as u64,
            &cfg,
            Arc::new(NullJournal),
            CancellationToken::new(),
        )
        .await?;
        let elapsed = t0.elapsed();
        results.push((inflight, elapsed));
        row(
            "upload-throughput",
            &format!("inflight={inflight} (20ms/part)"),
            elapsed,
            SIZE as u64,
            "",
        );
    }
    let (s1, s8) = (results[0].1.as_secs_f64(), results[1].1.as_secs_f64());
    println!("{:>70}", format!("parallel speedup: {:.1}x", s1 / s8));
    Ok(())
}

fn bench_manifest(file_size: u64, record_size: u64, channel_id: i64, message_id: i64, document_id: &str) -> Manifest {
    let count = layout::record_count(file_size, record_size);
    let wire = record_size + 16;
    let tail = if file_size > 0 { file_size - (count - 1) * record_size + 16 } else { 16 };
    let objects = vec![ObjectEntry {
        object_id: "ob_bench".into(),
        object_index: 0,
        encrypted_size: (count - 1) * wire + tail,
        object_sha256: "0".repeat(64),
        record_first: 0,
        record_count: count,
        record_wire_size: wire,
        locations: vec![ObjectLocation {
            channel_id,
            invite_label: "bench".into(),
            message_id,
            document_id: document_id.to_string(),
            access_hash: "0".into(),
            file_reference: "".into(),
            is_primary: true,
        }],
    }];
    let enc = objects.iter().map(|o| o.encrypted_size).sum();
    Manifest {
        ai_enrichment: None,
        records_merkle_root: None,
        schema: "mv.manifest".into(),
        major: 1,
        minor: 0,
        manifest_hash: "0".repeat(64),
        release_id: format!("rl_{}", "11".repeat(12)),
        revision: 1,
        title_id: format!("ti_{}", "cd".repeat(16)),
        publisher_id: format!("pub_{}", "ef".repeat(16)),
        created_at: "2026-01-01T00:00:00Z".into(),
        published_at: "2026-01-01T00:00:00Z".into(),
        previous_manifest_hash: None,
        title: TitleMeta {
            kind: "movie".into(),
            primary_title: "bench".into(),
            original_title: None,
            aliases: vec![],
            year: Some(2024),
            end_year: None,
            genres: vec![],
            synopsis: None,
            external_ids: vec![],
            poster_url: None,
            background_url: None,
        },
        series: None,
        release: ReleaseInfo {
            label: "bench".into(),
            original_filename: "bench.mkv".into(),
            container: Some("mkv".into()),
            file_size,
            file_sha256: "0".repeat(64),
            duration_seconds: None,
            video: VideoInfo { resolution: None, width: None, height: None, codec: None, hdr: None, frame_rate: None },
            audio_tracks: vec![],
            subtitle_tracks: vec![],
            edition: None,
            source: None,
            release_group: None,
        },
        provenance: Provenance { primary_title: None, year: None, extra: ProvenanceExtra::default() },
        encryption: EncryptionInfo {
            aead: "XChaCha20-Poly1305".into(),
            format_version: 1,
            record_size,
            record_count: count,
            nonce_prefix: mv_protocol::b64(&[7u8; 16]),
            dek_envelope: DekEnvelopeField { wrap_nonce: String::new(), wrapped_dek: String::new() },
            encrypted_size: enc,
            content_hash_algo: "sha256".into(),
        },
        objects,
        publish_config: PublishConfigSnapshot {
            distribution_policy: "spread".into(),
            replica_count: 1,
            object_target_bytes: 1_800_000_000,
            telegram_limits_at_publish: mv_protocol::TelegramLimitsAtPublish {
                upload_max_fileparts: 4000,
                effective_max_object_bytes: 2_097_152_000,
            },
            upload_part_bytes: 524288,
            client: ClientInfo { app: "mv-bench".into(), version: "3.6".into() },
        },
        subtitle_assets: vec![],
        status: "active".into(),
        signature: None,
    }
}

/// Scenario 2 (review §11 download TTFFB / throughput): read 3 MiB through the
/// RangeSource at download.workers=1 (sequential chunks) vs workers=4 (v3.6
/// SB-101 parallel chunks), 15 ms injected per-chunk latency.
async fn bench_download_scaling() -> anyhow::Result<()> {
    const SIZE: u64 = 3 * 1024 * 1024;
    let rs = 1_048_576u64;
    // build the encrypted wire exactly like the engine expects
    let ctx = mv_crypto::ReleaseCtx::from_dek(&[5u8; 32], [0x11u8; 12], [7u8; 16]);
    let count = layout::record_count(SIZE, rs);
    let mut wire = Vec::new();
    for i in 0..count {
        let len = if i + 1 == count { (SIZE - i * rs).min(rs) as usize } else { rs as usize };
        wire.extend_from_slice(&mv_crypto::encrypt_record(&ctx, i, &vec![0xAAu8; len]).unwrap());
    }
    for workers in [1usize, 4] {
        let mt = Arc::new(MockTransport::new());
        mt.set_faults(mv_telegram::mock::Faults { download_delay_ms: 15, ..Default::default() });
        let ch = mt.add_channel("bench");
        let doc = {
            let j = NullJournal;
            upload_engine(
                Arc::clone(&mt) as Arc<dyn TelegramTransport>,
                Arc::new(TelegramGovernor::new()),
                ch,
                Box::new(std::io::Cursor::new(wire.clone())),
                wire.len() as u64,
                &UploadEngineConfig { part_size: 524288, inflight_parts: 4, ..Default::default() },
                Arc::new(j),
                CancellationToken::new(),
            )
            .await?
            .uploaded
        };
        let manifest = bench_manifest(SIZE, rs, doc.channel_id, doc.message_id, &doc.document_id);
        let src = mv_engine::RangeSource::new(
            manifest,
            Zeroizing::new([5u8; 32]),
            Arc::clone(&mt) as Arc<dyn TelegramTransport>,
            mv_engine::EngineConfig {
                download: DownloadEngineConfig { workers, ..Default::default() },
                ..Default::default()
            },
            Default::default(),
        )?;
        let t0 = Instant::now();
        let out = src.read_plaintext_range(0, SIZE, CancellationToken::new()).await?;
        let elapsed = t0.elapsed();
        assert_eq!(out.len() as u64, SIZE, "byte-exact serving at workers={workers}");
        row(
            "download-throughput",
            &format!("workers={workers} (15ms/chunk)"),
            elapsed,
            SIZE,
            &format!("ttffb≈{:.0} ms", elapsed.as_secs_f64() * 1000.0 / 3.0),
        );
    }
    Ok(())
}

/// Scenario 3 (review §10 SB-108): 500 catalog-row writes per-row-commit (the
/// pre-v3.6 shape) vs one batched commit (v3.6 apply path). SQLite fsync
/// batching is exactly what the batched writer buys.
fn bench_sync_apply_batch() -> anyhow::Result<()> {
    const N: i64 = 500;
    let dir = tempfile::tempdir()?;
    // per-row commit
    let db1 = dir.path().join("per_row.db");
    let c1 = mv_store::open(&db1)?;
    mv_store::migrate(&c1, "streambridge")?;
    let t0 = Instant::now();
    for i in 0..N {
        c1.execute("BEGIN", [])?;
        c1.execute(
            "INSERT OR REPLACE INTO setting(key,value) VALUES(?1,'x')",
            [format!("k{i}")],
        )?;
        c1.execute("COMMIT", [])?;
    }
    let per_row = t0.elapsed();
    // one batched commit
    let db2 = dir.path().join("batched.db");
    let c2 = mv_store::open(&db2)?;
    mv_store::migrate(&c2, "streambridge")?;
    let t0 = Instant::now();
    c2.execute("BEGIN", [])?;
    for i in 0..N {
        c2.execute(
            "INSERT OR REPLACE INTO setting(key,value) VALUES(?1,'x')",
            [format!("k{i}")],
        )?;
    }
    c2.execute("COMMIT", [])?;
    let batched = t0.elapsed();
    println!(
        "sync-apply (500 writes)          per-row commit                {:>9.0} ms {:>8} ops/s  v3.5 shape",
        per_row.as_secs_f64() * 1000.0,
        ((N as f64) / per_row.as_secs_f64()) as u64
    );
    println!(
        "sync-apply (500 writes)          batched commit (SB-108)       {:>9.0} ms {:>8} ops/s  speedup {:.0}x",
        batched.as_secs_f64() * 1000.0,
        ((N as f64) / batched.as_secs_f64()) as u64,
        per_row.as_secs_f64() / batched.as_secs_f64().max(1e-9)
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = std::env::args().nth(1).unwrap_or_default();
    println!("mv-bench (v3.6 §11 harness, mock transport with injected latency)\n");
    if filter.is_empty() || filter.contains("upload") {
        bench_upload_scaling().await?;
        println!();
    }
    if filter.is_empty() || filter.contains("download") {
        bench_download_scaling().await?;
        println!();
    }
    if filter.is_empty() || filter.contains("sync") {
        bench_sync_apply_batch()?;
        println!();
    }
    Ok(())
}

