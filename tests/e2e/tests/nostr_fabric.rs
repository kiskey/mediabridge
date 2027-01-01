//! Nostr discovery fabric e2e suite (SRD v3.4 §21.10): event KAT, mock-relay
//! semantics, bootstrap-from-nothing, parallel shard learning, redundancy +
//! root failover, quorum writes, malformed rejection, merge rules, and the
//! local-websocket live-client integration.

use mediavault::config::Config;
use mv_identity::PublisherIdentity;
use mv_nostr::{MockNostrFabric, NostrTransport};
use mv_telegram::{MockTransport, TelegramTransport};
use std::sync::Arc;
use streambridge::config::{Config as SbConfig, Discovery, Nostr as SbNostr};
use tokio_util::sync::CancellationToken;

fn init_log() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .with_test_writer()
            .try_init();
    });
}

fn publisher_cfg(dir: &tempfile::TempDir, pool: &[&str], shard_count: u32) -> Config {
    let mut cfg = Config::default();
    cfg.general.data_dir = dir.path().to_string_lossy().to_string();
    cfg.nostr.enabled = true;
    cfg.nostr.relay_pool = pool.iter().map(|s| s.to_string()).collect();
    cfg.nostr.shard_count = shard_count;
    cfg.nostr.relays_per_shard = 2;
    cfg.nostr.write_quorum_shard = 1;
    cfg.nostr.write_quorum_root = 1;
    cfg.directory.enabled = false; // bootstrap-from-nothing scenarios
    cfg
}

fn consumer_cfg(pool: &[&str], shard_count: u32) -> SbConfig {
    let mut cfg = SbConfig::default();
    cfg.nostr = SbNostr {
        enabled: true,
        root_relays: pool.iter().take(2).map(|s| s.to_string()).collect(),
        trusted_operator: String::new(),
        shard_relays_override: Vec::new(),
        shard_count,
        max_parallel_relays: 8,
        read_timeout_seconds: 5,
        max_shard_index_age_secs: 2_592_000,
        subscribe_updates: true,
        reconnect_overlap_seconds: 60,
    };
    cfg.discovery = Discovery { order: "nostr-only".into(), ..Default::default() };
    cfg
}

/// The shard index the OPERATOR publishes on the root relays (§8.7.4): shard
/// n → relay pool entries (n, n+shard_count, …) — the frozen mapping rule.
async fn publish_shard_index(fab: &MockNostrFabric, roots: &[String], shard_count: u32, pool: &[String]) {
    let op_seed = [9u8; 32]; // fabric operator key (test constant)
    let mut shards = Vec::new();
    for n in 0..shard_count {
        let set = mv_nostr::shard_relays(pool, n, shard_count, 2);
        shards.push(mv_nostr::ShardRelays { shard: n, relays: set });
    }
    let idx = mv_nostr::ShardIndex {
        schema: "mv.shardindex".into(),
        major: 1,
        minor: 0,
        shard_count,
        shards,
        issued_at: mv_store::now_rfc3339(),
    };
    let ev = mv_nostr::build_shard_index_event(&op_seed, &idx, 1_800_000_000).unwrap();
    for r in roots {
        fab.publish(r, &ev, std::time::Duration::from_secs(5), CancellationToken::new())
            .await
            .expect("shard index publish");
    }
}

async fn publish_release(dir: &tempfile::TempDir, pool: &[&str], shard_count: u32, name: &str, tt: &Arc<dyn TelegramTransport>, identity: PublisherIdentity) -> PublisherIdentity {
    let cfg = publisher_cfg(dir, pool, shard_count);
    let pdb = dir.path().join("mediavault.db");
    let conn = mv_store::open(&pdb).unwrap();
    mv_store::migrate(&conn, "mediavault").unwrap();
    conn.execute("INSERT INTO channel(label, kind, invite_hash, verified) VALUES ('store','storage','t.me/+mock_store',1)", []).unwrap();
    conn.execute("INSERT INTO channel(label, kind, invite_hash, verified) VALUES ('meta','metadata','t.me/+mock_meta',1)", []).unwrap();
    // Follow-up2 audit P0.3: publishing requires CURRENT can_post evidence.
    conn.execute(
        "CREATE TABLE IF NOT EXISTS channel_access(ch_key TEXT PRIMARY KEY, state TEXT NOT NULL, checked_at TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO channel_access(ch_key, state, checked_at, detail) VALUES ('L:store', 'can_post', strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'test-seeded')",
        [],
    )
    .unwrap();
    let tport = tt.clone();
    let rs = 1_048_576u64;
    let data: Vec<u8> = (0..(rs + 100_000)).map(|i| (i % 253) as u8).collect();
    let src = dir.path().join(name);
    std::fs::write(&src, &data).unwrap();
    mediavault::pipeline::publish_path(
        &cfg, &pdb, &identity, tport.clone(), &conn, &src, None, true, CancellationToken::new(),
    )
    .await
    .expect("publish (incl. fabric write)");
    // the CLI posts the catalog snapshot right after the manifest (§12.6)
    mediavault::pipeline::publish_snapshot(&identity, &pdb, tport, &conn, CancellationToken::new())
        .await
        .expect("catalog snapshot");
    identity
}

/// §21.10 KAT: the event id must equal sha256 of the NIP-01 preimage computed
/// by a SECOND, hand-rolled serializer (independent of serde_json), and the
/// signature must verify; a flipped content byte must be rejected by relays.
#[tokio::test]
async fn nostr_event_kat_and_relay_semantics() {
    // NOTE: all tests share the process-global fabric; isolation comes from
    // per-test relay NAME prefixes (mock://kat-… etc.), never reset_all.
    let fab = MockNostrFabric::global();
    let seed = [1u8; 32];
    let (pk_hex, _) = mv_nostr::nostr_keypair_from_seed(&seed).unwrap();
    let ev = mv_nostr::build_publisher_event(
        &seed, "pub_deadbeef", &pk_hex, b"{\"schema\":\"mv.bootstrap\"}", "mv-root", 1_795_660_800,
    )
    .unwrap();

    // independent id computation (manual JSON string building, no serde)
    let tags_json = format!(
        "[[\"d\",\"mv-dir/pub_deadbeef@mv-root\"],[\"t\",\"mv-root\"],[\"p\",\"{pk}\"],[\"mv\",\"1\"]]",
        pk = pk_hex
    );
    // content travels as a JSON STRING inside the preimage array, so its
    // inner quotes are escaped (NIP-01 escape set)
    let pre = "[0,\"".to_string()
        + &pk_hex
        + "\",1795660800,30078,"
        + &tags_json
        + ",\"{\\\"schema\\\":\\\"mv.bootstrap\\\"}\"]";
    use sha2::{Digest, Sha256};
    let expect = hex::encode(Sha256::digest(pre.as_bytes()));
    assert_eq!(ev.id, expect, "NIP-01 id must match the independent serializer");

    // relay semantics: accept → duplicate OK → tamper rejected
    let ack = fab.publish("mock://kat-r", &ev, std::time::Duration::from_secs(1), CancellationToken::new()).await.unwrap();
    assert!(!ack.duplicate);
    let ack2 = fab.publish("mock://kat-r", &ev, std::time::Duration::from_secs(1), CancellationToken::new()).await.unwrap();
    assert!(ack2.duplicate, "duplicate must count as success (§8.7.5)");
    let mut tampered = ev.clone();
    tampered.content = tampered.content.replace("mv", "mw");
    let rej = fab.publish("mock://kat-r", &tampered, std::time::Duration::from_secs(1), CancellationToken::new()).await;
    assert!(rej.is_err(), "id mismatch must be rejected by the relay");

    // replaceable semantics: same (kind, pubkey, d), newer event replaces
    let ev2 = mv_nostr::build_publisher_event(
        &seed, "pub_deadbeef", &pk_hex, b"{\"schema\":\"mv.bootstrap\",\"seq\":2}", "mv-root", 1_795_660_801,
    )
    .unwrap();
    fab.publish("mock://kat-r", &ev2, std::time::Duration::from_secs(1), CancellationToken::new()).await.unwrap();
    let filter = mv_nostr::NostrFilter { kinds: vec![30078], limit: Some(10), ..Default::default() };
    let evs = fab.query("mock://kat-r", &filter, std::time::Duration::from_secs(1), CancellationToken::new()).await.unwrap();
    assert_eq!(evs.len(), 1, "parameterized-replaceable keeps only the latest");
    assert_eq!(evs[0].id, ev2.id);
}

/// §21.10 bootstrap-from-nothing: NO directory channel — 3 publishers across
/// ≥3 shards are discovered through the fabric alone and sync lands catalogs.
#[tokio::test]
async fn nostr_bootstrap_from_nothing() {
    init_log();
    let fab = MockNostrFabric::global();
    let pool: Vec<String> = ["mock://bn0", "mock://bn1", "mock://bn2", "mock://bn3", "mock://bn4", "mock://bn5"]
        .iter().map(|s| s.to_string()).collect();
    let roots = pool[..2].to_vec();
    let shard_count = 4u32;
    publish_shard_index(fab, &roots, shard_count, &pool).await;

    let tt: Arc<dyn TelegramTransport> = Arc::new(MockTransport::new());
    // v3.6: PRE-SELECT identities so the shard spread assertion is
    // DETERMINISTIC — the original test drew 6 random publisher ids and
    // asserted ≥3 distinct shards, which flakes ~6% of runs (random hash
    // spread can land on 2 shards).
    let mut chosen: Vec<PublisherIdentity> = Vec::new();
    let mut want_shards: Vec<u32> = Vec::new();
    for _ in 0..512 {
        if chosen.len() == 6 && want_shards.iter().collect::<std::collections::HashSet<_>>().len() >= 3 {
            break;
        }
        let id = PublisherIdentity::generate();
        let shard = mv_nostr::shard_of(&id.publisher_id(), shard_count);
        // first three force distinct shards, the rest fill any
        if chosen.len() < 3 && want_shards.contains(&shard) {
            continue;
        }
        chosen.push(id);
        want_shards.push(shard);
    }
    assert_eq!(chosen.len(), 6, "identity pre-selection must terminate");
    assert!(
        want_shards.iter().collect::<std::collections::HashSet<_>>().len() >= 3,
        "pre-selected shard spread: {want_shards:?}"
    );
    let mut pids = Vec::new();
    for (i, identity) in chosen.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("Nostr.Pub{i}.2024.1080p.GROUP.mkv");
        let shard = mv_nostr::shard_of(&identity.publisher_id(), shard_count);
        let identity = publish_release(&dir, &pool.iter().map(|s| s.as_str()).collect::<Vec<_>>(), shard_count, &name, &tt, identity).await;
        pids.push((identity.publisher_id(), shard));
        let _ = dir.keep();
    }
    // distinct shards exercised (the mapping must spread publishers)
    let mut shards: Vec<u32> = pids.iter().map(|(_, s)| *s).collect();
    shards.sort();
    shards.dedup();
    assert!(shards.len() >= 3, "publishers spread over multiple shards, got {shards:?}");

    // consumer: fabric-only discovery + catalog sync
    let cdir = tempfile::tempdir().unwrap();
    let cconn = mv_store::open(&cdir.path().join("sb.db")).unwrap();
    mv_store::migrate(&cconn, "streambridge").unwrap();
    let cfg = consumer_cfg(&pool.iter().map(|s| s.as_str()).collect::<Vec<_>>(), shard_count);
    let fabt: Arc<dyn NostrTransport> = Arc::new(fab.clone());
    let rep = streambridge::nostr::discover_fabric(&cfg, &fabt, &cconn, CancellationToken::new()).await.unwrap();
    assert_eq!(rep.accepted.len(), 6, "all publishers learned from shards alone: accepted={:?} rejected={:?} relay_errors={:?} topology={}",
        rep.accepted, rep.rejected, rep.relay_errors, rep.shard_topology_ok);
    assert!(rep.shard_topology_ok);
    assert!(!rep.root_fallback_used);

    // catalogs actually sync (metadata channels over the mock telegram transport)
    // load the full publisher set (discover already upserted) and sync
    let mut publishers = Vec::new();
    {
        let mut st = cconn.prepare("SELECT envelope FROM bootstrap_cache").unwrap();
        let envs: Vec<Vec<u8>> = st.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap().filter_map(|r| r.ok()).collect();
        for env in envs {
            publishers.push(mv_protocol::Bootstrap::verify_from_bytes(&env).unwrap());
        }
    }
    assert_eq!(publishers.len(), 6);
    let (applied, failed) = streambridge::sync::sync_publishers_parallel(
        &publishers, tt, &cconn, 4, CancellationToken::new(),
    )
    .await
    .expect("parallel sync");
    assert_eq!(failed, 0);
    assert!(applied >= 12, "manifest + snapshot per publisher must apply, got {applied}");
    let active: i64 = cconn.query_row("SELECT COUNT(*) FROM catalog_entry WHERE status='active'", [], |r| r.get(0)).unwrap();
    assert_eq!(active, 6, "one active release per publisher");
}

/// §21.10 redundancy + failover: killing shard relays degrades to the root
/// failover copies with the SAME publisher set.
#[tokio::test]
async fn nostr_redundancy_and_root_failover() {
    init_log();
    let fab = MockNostrFabric::global();
    let pool: Vec<String> = ["mock://fo0", "mock://fo1", "mock://fo2", "mock://fo3", "mock://fo4", "mock://fo5"]
        .iter().map(|s| s.to_string()).collect();
    let roots = pool[..2].to_vec();
    let shard_count = 4u32;
    publish_shard_index(fab, &roots, shard_count, &pool).await;

    let tt: Arc<dyn TelegramTransport> = Arc::new(MockTransport::new());
    let dir = tempfile::tempdir().unwrap();
    let identity = publish_release(&dir, &pool.iter().map(|s| s.as_str()).collect::<Vec<_>>(), shard_count, "Failover.Test.2024.1080p.GROUP.mkv", &tt, PublisherIdentity::generate()).await;
    let pid = identity.publisher_id();
    let shard = mv_nostr::shard_of(&pid, shard_count);
    let shard_set = mv_nostr::shard_relays(&pool, shard, shard_count, 2);
    assert_eq!(shard_set.len(), 2, "relays_per_shard=2");

    // kill the ENTIRE shard set → discovery must still find the record via mv-root
    for r in &shard_set {
        fab.set_down(r, true);
    }
    let cdir = tempfile::tempdir().unwrap();
    let cconn = mv_store::open(&cdir.path().join("sb.db")).unwrap();
    mv_store::migrate(&cconn, "streambridge").unwrap();
    let cfg = consumer_cfg(&pool.iter().map(|s| s.as_str()).collect::<Vec<_>>(), shard_count);
    let fabt: Arc<dyn NostrTransport> = Arc::new(fab.clone());
    let rep = streambridge::nostr::discover_fabric(&cfg, &fabt, &cconn, CancellationToken::new()).await.unwrap();
    assert!(rep.root_fallback_used, "root failover must fire");
    assert_eq!(rep.accepted, vec![pid.clone()], "publisher recovered via mv-root copies");
    for r in &shard_set {
        fab.set_down(r, false);
    }

    // partial shard outage: one of two relays down still delivers (quorum read)
    fab.set_down(&shard_set[0], true);
    let cconn2 = mv_store::open(&cdir.path().join("sb2.db")).unwrap();
    mv_store::migrate(&cconn2, "streambridge").unwrap();
    let rep2 = streambridge::nostr::discover_fabric(&cfg, &fabt, &cconn2, CancellationToken::new()).await.unwrap();
    assert_eq!(rep2.accepted, vec![pid], "redundant shard write covers a single relay outage");
    fab.set_down(&shard_set[0], false);
}

/// §21.10 quorum write + malformed rejection + merge rules.
#[tokio::test]
async fn nostr_malformed_and_merge_rules() {
    init_log();
    let fab = MockNostrFabric::global();
    // 8-relay pool / 4 shards ⇒ every shard set = [n, n+4] — DISTINCT relays,
    // so injected malformed events never replace the genuine record.
    let pool: Vec<String> = ["mock://mf0", "mock://mf1", "mock://mf2", "mock://mf3",
                             "mock://mf4", "mock://mf5", "mock://mf6", "mock://mf7"]
        .iter().map(|s| s.to_string()).collect();
    let roots = pool[..2].to_vec();
    let shard_count = 4u32;
    publish_shard_index(fab, &roots, shard_count, &pool).await;

    let tt: Arc<dyn TelegramTransport> = Arc::new(MockTransport::new());
    let dir = tempfile::tempdir().unwrap();
    let identity = publish_release(&dir, &pool.iter().map(|s| s.as_str()).collect::<Vec<_>>(), shard_count, "Malformed.Test.2024.1080p.GROUP.mkv", &tt, PublisherIdentity::generate()).await;
    let pid = identity.publisher_id();
    let shard = mv_nostr::shard_of(&pid, shard_count);
    let tier = format!("mv-shard-{shard}");
    let (pk_hex, _) = mv_nostr::nostr_keypair_from_seed(&identity.nostr_seed()).unwrap();

    // inject malformed events into OTHER shards' relay sets (scanned, but
    // never colliding with the genuine record's own key):
    let s2 = (shard + 1) % shard_count;
    let s3 = (shard + 2) % shard_count;
    let set2 = mv_nostr::shard_relays(&pool, s2, shard_count, 2);
    let set3 = mv_nostr::shard_relays(&pool, s3, shard_count, 2);

    // (a) event-id mismatch: valid otherwise, id does not hash the content
    let mut id_flip = mv_nostr::build_publisher_event(&identity.nostr_seed(), &pid, &pk_hex, b"x", &format!("mv-shard-{s2}"), 1_000).unwrap();
    id_flip.id = hex::encode([0u8; 32]);
    fab.inject_raw(&set2[0], id_flip);
    // (b) garbage signature
    let mut sig_garbage = mv_nostr::build_publisher_event(&identity.nostr_seed(), &pid, &pk_hex, b"y", &format!("mv-shard-{s2}"), 1_001).unwrap();
    sig_garbage.sig = "ee".repeat(64);
    fab.inject_raw(&set2[1], sig_garbage);
    // (c) key-binding mismatch (§8.7.3 step 5): a ROGUE nostr key re-publishing
    // the GENUINE envelope — event sig + content sig both valid, binding fails
    let rogue_seed = [77u8; 32];
    let (rogue_pk, _) = mv_nostr::nostr_keypair_from_seed(&rogue_seed).unwrap();
    let genuine = mv_nostr::build_publisher_event(&identity.nostr_seed(), &pid, &pk_hex, b"x", &tier, 1_000).unwrap();
    let binding = mv_nostr::build_publisher_event(&rogue_seed, &pid, &rogue_pk, genuine.content.as_bytes(), &format!("mv-shard-{s3}"), 1_002).unwrap();
    assert_ne!(binding.pubkey, pk_hex);
    fab.inject_raw(&set3[0], binding);

    let cdir = tempfile::tempdir().unwrap();
    let cconn = mv_store::open(&cdir.path().join("sb.db")).unwrap();
    mv_store::migrate(&cconn, "streambridge").unwrap();
    let cfg = consumer_cfg(&pool.iter().map(|s| s.as_str()).collect::<Vec<_>>(), shard_count);
    let fabt: Arc<dyn NostrTransport> = Arc::new(fab.clone());
    let rep = streambridge::nostr::discover_fabric(&cfg, &fabt, &cconn, CancellationToken::new()).await.unwrap();
    assert_eq!(rep.accepted, vec![pid.clone()], "exactly the genuine record accepted");
    assert!(rep.rejected.len() >= 3, "malformed events rejected + counted: {:?}", rep.rejected);
    // sync the genuine publisher: exactly its catalog lands, rejects untouched
    let boot = mv_protocol::Bootstrap::verify_from_bytes(
        &cconn.query_row("SELECT envelope FROM bootstrap_cache WHERE publisher_id=?1", [pid.as_str()], |r| r.get::<_, Vec<u8>>(0)).unwrap(),
    ).unwrap();
    let (_applied, failed) = streambridge::sync::sync_publishers_parallel(&[boot], tt, &cconn, 1, CancellationToken::new()).await.unwrap();
    assert_eq!(failed, 0);
    let active: i64 = cconn.query_row("SELECT COUNT(*) FROM catalog_entry WHERE status='active'", [], |r| r.get(0)).unwrap();
    assert_eq!(active, 1, "catalog untouched by rejected records");

    // merge rule: a FRESHER directory-learned publisher cannot be regressed by
    // a stale fabric copy (accept_bootstrap seq rules); a malformed stale copy
    // is rejected outright by the §8.7.3 chain.
    let stale = mv_nostr::build_publisher_event(&identity.nostr_seed(), &pid, &pk_hex, b"stale", &tier, 500).unwrap();
    assert!(mv_nostr::verify_publisher_record(&stale, "mock://mf0").is_err());
}

/// §21.10 local websocket integration: minimal in-test NIP-01 relay server
/// over tokio-tungstenite against the LIVE client code path.
#[cfg(feature = "live-nostr")]
#[tokio::test]
async fn nostr_local_websocket_integration() {
    use futures_util::{SinkExt, StreamExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // v3.6: accept ANY number of connections; clients (live publish/query)
        // legitimately drop sockets without a close handshake — that is an
        // expected connection end, never a panic. This test was previously
        // dead code (its package had no `live-nostr` feature gate).
        loop {
            let (sock, _) = match listener.accept().await {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut ws = match tokio_tungstenite::accept_async(sock).await {
                Ok(w) => w,
                Err(_) => continue,
            };
            let seed = [3u8; 32];
            let (pk, _) = mv_nostr::nostr_keypair_from_seed(&seed).unwrap();
            let ev = mv_nostr::build_publisher_event(&seed, "pub_ws_test", &pk, b"{}", "mv-root", 42).unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                let text = match msg {
                    tokio_tungstenite::tungstenite::Message::Text(t) => t.to_string(),
                    _ => continue,
                };
                let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                match v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) {
                    Some("EVENT") => {
                        let reply = serde_json::to_string(&serde_json::json!(["OK", v[1]["id"], true, ""])).unwrap();
                        if ws.send(tokio_tungstenite::tungstenite::Message::Text(reply.into())).await.is_err() {
                            break;
                        }
                    }
                    Some("REQ") => {
                        let reply = serde_json::to_string(&serde_json::json!(["EVENT", v[1], ev])).unwrap();
                        if ws.send(tokio_tungstenite::tungstenite::Message::Text(reply.into())).await.is_err() {
                            break;
                        }
                        let eose = serde_json::to_string(&serde_json::json!(["EOSE", v[1]])).unwrap();
                        if ws.send(tokio_tungstenite::tungstenite::Message::Text(eose.into())).await.is_err() {
                            break;
                        }
                    }
                    Some("CLOSE") => break,
                    _ => {}
                }
            }
        }
    });

    let live = mv_nostr::LiveNostrTransport::new();
    let seed = [3u8; 32];
    let (pk, _) = mv_nostr::nostr_keypair_from_seed(&seed).unwrap();
    let ev = mv_nostr::build_publisher_event(&seed, "pub_ws_test", &pk, b"{}", "mv-root", 42).unwrap();
    let url = format!("ws://{addr}");
    let ack = live.publish(&url, &ev, std::time::Duration::from_secs(5), CancellationToken::new()).await.unwrap();
    assert!(!ack.duplicate);
    let filter = mv_nostr::NostrFilter { kinds: vec![30078], ..Default::default() };
    let evs = live.query(&url, &filter, std::time::Duration::from_secs(5), CancellationToken::new()).await.unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].id, ev.id);
    // the accept loop serves until the test ends
    server.abort();
}

/// v3.6 SB-105 (review §5): a persistent SUB listener must not lose the
/// event published DURING a socket outage — reconnects use an OVERLAPPING
/// `since` cursor (`now - overlap`) and event-id dedup, not `since = now`.
#[cfg(feature = "live-nostr")]
#[tokio::test]
async fn nostr_reconnect_overlap_covers_outage_window() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{Arc, Mutex};

    let seed = [7u8; 32];
    let (pk, _) = mv_nostr::nostr_keypair_from_seed(&seed).unwrap();
    let ev_a =
        mv_nostr::build_publisher_event(&seed, "pub_sb105", &pk, b"{}", "mv-root", 100).unwrap();
    let ev_b =
        mv_nostr::build_publisher_event(&seed, "pub_sb105", &pk, b"{}", "mv-root", 101).unwrap();

    // the relay's event store; B "arrives" while the client is disconnected
    let store: Arc<Mutex<Vec<mv_nostr::NostrEvent>>> = Arc::new(Mutex::new(vec![ev_a.clone()]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let store_s = store.clone();
    let server = tokio::spawn(async move {
        let mut served_first = false;
        loop {
            let (sock, _) = match listener.accept().await {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let store_c = store_s.clone();
            let first_conn = !served_first;
            served_first = true;
            let served = tokio::spawn(async move {
                while let Some(Ok(msg)) = ws.next().await {
                    let text = match msg {
                        tokio_tungstenite::tungstenite::Message::Text(t) => t.to_string(),
                        _ => continue,
                    };
                    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                    match v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) {
                        Some("REQ") => {
                            // replay EVERYTHING matching the filter — the
                            // reconnect's since covers both A and B (overlap)
                            // (snapshot first: the guard must not live across awaits)
                            let events = store_c.lock().unwrap().clone();
                            for ev in events.iter() {
                                let reply = serde_json::to_string(
                                    &serde_json::json!(["EVENT", v[1], ev]),
                                )
                                .unwrap();
                                if ws
                                    .send(tokio_tungstenite::tungstenite::Message::Text(reply.into()))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            let eose =
                                serde_json::to_string(&serde_json::json!(["EOSE", v[1]])).unwrap();
                            if ws
                                .send(tokio_tungstenite::tungstenite::Message::Text(eose.into()))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            if first_conn {
                                // simulate the outage: drop the socket right
                                // after the first replay
                                return;
                            }
                        }
                        Some("CLOSE") => return,
                        _ => {}
                    }
                }
            });
            let _ = served.await;
            if !first_conn {
                return; // second connection ended — test over
            }
        }
    });

    let cancel = CancellationToken::new();
    let filter = mv_nostr::NostrFilter { kinds: vec![30078], ..Default::default() };
    let mut rx = mv_nostr::subscribe_updates(
        format!("ws://{addr}"),
        filter,
        250,     // fast reconnect
        3600,    // generous overlap for the test
        cancel.clone(),
    );

    // 1) A arrives on the first connection
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;
    assert_eq!(first.unwrap().unwrap().id, ev_a.id, "event A delivered on first connect");

    // 2) the outage is ongoing; event B is published while disconnected
    store.lock().unwrap().push(ev_b.clone());

    // 3) the listener reconnects with an overlapping since; B must arrive
    //    (with since = now it would be silently lost)
    let second = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await;
    match second {
        Ok(ev) => {
            assert_eq!(ev.unwrap().id, ev_b.id, "event B recovered across the outage");
        }
        Err(_) => panic!("SB-105 regression: event published during outage was lost"),
    }
    // 4) A must NOT be re-delivered after the reconnect (event-id dedup)
    let again = tokio::time::timeout(std::time::Duration::from_millis(1500), rx.recv()).await;
    assert!(again.is_err(), "dedup suppressed the re-delivered A");
    cancel.cancel();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
}
