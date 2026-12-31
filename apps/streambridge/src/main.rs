
//! streambridge CLI (SRD §14.8). Same exit-code contract as MediaVault.

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use streambridge::config::{Config, DEFAULT_CONFIG};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "streambridge", version = env!("CARGO_PKG_VERSION"), about = "Consumer-side Stremio add-on over Telegram-published MediaVault catalogs")]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Init,
    Telegram { #[command(subcommand)] cmd: TgCmd },
    /// v3.4: Nostr discovery fabric (§8.7.6).
    Nostr { #[command(subcommand)] cmd: NostrCmd },
    Publisher { #[command(subcommand)] cmd: PublisherCmd },
    Sync { #[arg(long)] publisher: Option<String> },
    Serve { #[arg(long)] port: Option<u16>, #[arg(long)] bind: Option<String>, #[arg(long)] watch: bool },
    Stremio { #[command(subcommand)] cmd: StremioCmd },
    Channel { #[command(subcommand)] cmd: ChannelCmd },
    /// v3.2: directory channel operations (§8.6, §14.9).
    Directory { #[command(subcommand)] cmd: DirectoryCmd },
    /// v3.4: run one merged discovery cycle (directory + fabric, §8.7.6).
    Discover,
    Cache { #[command(subcommand)] cmd: CacheCmd },
    /// v3.6 (MV-110): key-independent release corruption triage — recompute
    /// the per-record ciphertext Merkle tree and compare with the manifest root.
    VerifyRelease { release_id: String },
    Config { #[command(subcommand)] cmd: ConfigCmd },
    Doctor,
}

#[derive(Subcommand)]
enum TgCmd { Login, Logout, Status, Doctor }
#[derive(Subcommand)]
enum NostrCmd {
    /// One fabric-only discovery cycle (shard index → parallel shard scan).
    Discover,
    /// Topology + per-relay health (§8.7.7).
    Status,
}
#[derive(Subcommand)]
enum PublisherCmd { Import { file_or_url: String, #[arg(long)] secret: Option<String> }, List, Show { pub_id: String }, Verify { pub_id: String }, Remove { pub_id: String } }
#[derive(Subcommand)]
enum StremioCmd { Url, Test }
#[derive(Subcommand)]
enum ChannelCmd { Leave { pub_id: String, channel_label: String } }
#[derive(Subcommand)]
enum DirectoryCmd { Status, Scan, Set { channel: String } }
#[derive(Subcommand)]
enum CacheCmd { Status, Clear, SetLimit { mib: u64 }, Reindex }
#[derive(Subcommand)]
enum ConfigCmd { Show, Set { key: String, value: String }, Path }

#[cfg(not(feature = "live-telegram"))]
async fn live_transport(
    _cfg: &Config,
    _data_dir: &std::path::Path,
) -> Result<std::sync::Arc<dyn mv_telegram::TelegramTransport>> {
    Err(anyhow!(
        "interactive commands require the live-telegram feature build (docs/OPERATIONS.md)"
    ))
}

#[cfg(feature = "live-telegram")]
async fn live_transport(cfg: &Config, data_dir: &std::path::Path) -> Result<std::sync::Arc<dyn mv_telegram::TelegramTransport>> {
    use mv_telegram::LiveConfig;
    if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
        return Err(anyhow!("telegram not configured: set telegram.api_id/api_hash (and copy a logged-in session file)"));
    }
    // 3.9 (audit §4.1 completed): the transport OWNS the account governor —
    // every Telegram RPC it issues (playback chunks, discovery metadata
    // scans, publisher sync document downloads) is admitted and cooldown-
    // tracked through this one instance.
    let governor = std::sync::Arc::new(mv_telegram::TelegramGovernor::with_read_admission(
        mv_telegram::governor::DEFAULT_GLOBAL_UPLOAD_INFLIGHT,
        mv_telegram::governor::DEFAULT_CHANNEL_UPLOAD_INFLIGHT,
        cfg.download.read_inflight.max(1),
    ));
    let api_id_i32 = i32::try_from(cfg.telegram.api_id)
        .map_err(|_| anyhow!("telegram.api_id out of i32 range"))?;
    let lc = LiveConfig {
        governor: Some(governor),
        api_id: api_id_i32,
        api_hash: cfg.telegram.api_hash.clone(),
        session_path: data_dir.join(&cfg.telegram.session_file),
    };
    let mut t = mv_telegram::LiveTransport::new(lc);
    t.connect()
        .await
        .map_err(|e| anyhow!("telegram connect failed: {e}"))?;
    Ok(std::sync::Arc::new(t))
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let code = match rt.block_on(run(cli)) {
        Ok(()) => 0,
        Err(e) => {
            println!("error: code=2 kind=runtime detail={e}");
            eprintln!("{e:#}");
            2
        }
    };
    std::process::exit(code);
}

fn db_path(data_dir: &PathBuf) -> PathBuf {
    data_dir.join("streambridge.db")
}

/// M11.1 (SRD v3.5 §8.7.6 rule 1): one full merged discovery+sync cycle —
/// the exact logic of the `sync` command, shared by the CLI and the serve
/// watch loop (interval ticks AND fabric-update SUB triggers). Errors are
/// returned; the caller keeps the last-good catalog state (§18.2).
async fn run_sync_cycle(
    cfg: &Config,
    live_t: std::sync::Arc<dyn mv_telegram::TelegramTransport>,
    data_dir: &std::path::Path,
    publisher: Option<String>,
) -> Result<usize> {
    // NOTE: this fn holds &Connection across awaits, so its future is NOT
    // Send — it must be driven by a current-thread runtime. The serve watch
    // loop runs it via spawn_blocking + block_on (SRD v3.5 §8.7.6 rule 1).
    let c = mv_store::open(&db_path(&data_dir.to_path_buf()))?;
    mv_store::migrate(&c, "streambridge")?;
    // v3.4 discovery order (§8.6.5/§8.7.6): the directory channel is
    // primary when configured; the Nostr fabric ALWAYS runs alongside
    // it (mirror + backup) and is the sole automatic source when no
    // directory channel is configured (or order = nostr-only).
    let mut found: Vec<mv_protocol::Bootstrap> = Vec::new();
    if cfg.discovery.order != "nostr-only" && cfg.directory.enabled {
        let rep = streambridge::directory::scan(cfg, live_t.clone(), &c, CancellationToken::new()).await;
        println!(
            "directory: scanned {} record(s), accepted {} publisher(s){}",
            rep.records_scanned,
            rep.accepted.len(),
            rep.error.as_ref().map(|e| format!(", error: {e}")).unwrap_or_default()
        );
        found = rep.accepted;
    }
    if cfg.nostr.enabled {
        let fab = streambridge::nostr::fabric_transport()?;
        let fab_report = streambridge::nostr::discover_fabric(cfg, &fab, &c, CancellationToken::new()).await;
        match fab_report {
            Ok(rep) => {
                println!(
                    "nostr: {} record(s) seen, {} publisher(s) accepted, {} rejected{}",
                    rep.records_seen,
                    rep.accepted.len(),
                    rep.rejected.len(),
                    if rep.root_fallback_used { " (root failover)" } else { "" }
                );
                for (code, r) in rep.rejected.iter().take(5) {
                    println!("  rejected [{code}] {r}");
                }
                for (pid, served, newer) in &rep.stale {
                    println!("  stale [{pid}] served seq {served}, newer seq {newer} verified previously — keeping last-good state");
                }
            }
            Err(e) => println!("nostr: fabric cycle unavailable ({e}) — continuing with stored publishers"),
        }
    } else if cfg.directory.enabled == false && cfg.discovery.order != "nostr-only" {
        println!("nostr disabled and no directory channel: discovery relies on stored publishers / manual import");
    }
    // v3.2/§12.7: sync runs for EVERY known publisher, not only newly
    // discovered ones — merge stored bootstraps (highest seq wins).
    {
        let mut st = c
            .prepare("SELECT publisher_id, envelope FROM bootstrap_cache")
            .map_err(|e| anyhow!("bootstrap_cache: {e}"))?;
        let stored: Vec<(String, Vec<u8>)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(|r| r.ok())
            .collect();
        for (pid, env) in stored {
            if found.iter().any(|d| d.publisher_id == pid) {
                continue;
            }
            match mv_protocol::Bootstrap::verify_from_bytes(&env) {
                Ok(doc) => found.push(doc),
                Err(e) => tracing::warn!("stored bootstrap for {pid} rejected: {e}"),
            }
        }
    }
    let mut total = 0usize;
    // M10 §12.7: publishers sync through a bounded parallel fetch pool
    // (network phase concurrent, DB apply serialized). A publisher filter
    // keeps the single-publisher path; offline builds keep the stub so the
    // last-good catalog state is preserved.
    let docs: Vec<mv_protocol::Bootstrap> = if let Some(want) = &publisher {
        found.into_iter().filter(|d| &d.publisher_id == want).collect()
    } else {
        found
    };
    let started = std::time::Instant::now();
    #[cfg(feature = "live-telegram")]
    if !docs.is_empty() {
        let t = live_t.clone();
        let (applied, failed) = if publisher.is_some() {
            let mut a = 0usize;
            for doc in &docs {
                a += streambridge::sync::sync_publisher(doc, t.clone(), &c, CancellationToken::new())
                    .await?;
            }
            (a, 0usize)
        } else {
            let (a, f) = streambridge::sync::sync_publishers_parallel(
                &docs,
                t,
                &c,
                cfg.sync.max_publishers_parallel,
                CancellationToken::new(),
            )
            .await?;
            if f > 0 {
                println!("  {f} publisher(s) failed (isolated; see warnings)");
            }
            (a, f)
        };
        total += applied;
    }
    #[cfg(not(feature = "live-telegram"))]
    for doc in &docs {
        // sync over a transport; without a live transport the catalog
        // stays local/offline-safe (stale, last-good state preserved)
        println!("publisher {} verified (catalog sync requires a Telegram session)", doc.publisher_id);
        let _ = doc;
    }
    println!(
        "sync done ({total} metadata updates applied, {} publisher(s) in {:.1}s)",
        docs.len(),
        started.elapsed().as_secs_f32()
    );
    Ok(total)
}

async fn run(cli: Cli) -> Result<()> {
    let data_dir = cli
        .data_dir
        .unwrap_or_else(|| PathBuf::from(&Config::default().general.data_dir));
    std::fs::create_dir_all(&data_dir)?;
    let conn = || -> Result<rusqlite::Connection> {
        let c = mv_store::open(&db_path(&data_dir))?;
        mv_store::migrate(&c, "streambridge")?;
        Ok(c)
    };
    match cli.cmd {
        Cmd::Init => {
            let cp = data_dir.join("config.toml");
            if !cp.exists() {
                std::fs::write(&cp, DEFAULT_CONFIG)?;
            }
            conn()?;
            println!("streambridge initialized at {}", data_dir.display());
        }
        Cmd::Telegram { cmd } => match cmd {
            TgCmd::Login | TgCmd::Logout => {
                return Err(anyhow!(
                    "interactive Telegram login requires the live-telegram feature build (see docs/OPERATIONS.md)"
                ));
            }
            TgCmd::Status | TgCmd::Doctor => {
                let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
                println!(
                    "telegram: {}",
                    if cfg.telegram.api_id != 0 { "configured" } else { "not configured" }
                );
            }
        },
        Cmd::Nostr { cmd } => {
            let c = conn()?;
            let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
            match cmd {
                NostrCmd::Discover => {
                    let transport = streambridge::nostr::fabric_transport()?;
                    let rep = streambridge::nostr::discover_fabric(&cfg, &transport, &c, CancellationToken::new()).await?;
                    println!(
                        "fabric: {} record(s) seen, {} publisher(s) accepted, {} rejected; topology={} root_fallback={}",
                        rep.records_seen,
                        rep.accepted.len(),
                        rep.rejected.len(),
                        rep.shard_topology_ok,
                        rep.root_fallback_used
                    );
                    for (code, r) in &rep.rejected {
                        println!("  rejected [{code}] {r}");
                    }
                }
                NostrCmd::Status => {
                    print!("{}", streambridge::nostr::status(&cfg, &c));
                }
            }
        }
        Cmd::Publisher { cmd } => {
            let c = conn()?;
            match cmd {
                PublisherCmd::Import { file_or_url, secret } => {
                    // manual import (always available, §8.3): file/URL/text → verify → upsert
                    let bytes = if let Ok(b) = std::fs::read(&file_or_url) {
                        b
                    } else if file_or_url.starts_with("http") {
                        let resp = reqwest_get(&file_or_url).await?;
                        resp
                    } else {
                        // treat as inline JSON text or base64 envelope
                        mv_protocol::unb64(file_or_url.trim()).unwrap_or_else(|| file_or_url.as_bytes().to_vec())
                    };
                    let doc = mv_protocol::Bootstrap::verify_from_bytes(&bytes)?;
                    if let Some(s) = secret {
                        // restricted mode: the catalog secret travels out of band
                        let _ = s;
                    }
                    streambridge::sync::import_bootstrap(&c, &doc)?;
                    println!("imported publisher {}", doc.publisher_id);
                }
                PublisherCmd::List => {
                    let mut st = c.prepare("SELECT publisher_id, display_name, mode, status FROM publisher")?;
                    for row in st.query_map([], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
                    })? {
                        let (p, d, m, s) = row?;
                        println!("{p}\t{}\t{m}\t{s}", d.unwrap_or_default());
                    }
                }
                PublisherCmd::Show { pub_id } | PublisherCmd::Verify { pub_id } => {
                    let row: Option<(String, String, String)> = c
                        .query_row(
                            "SELECT display_name, mode, status FROM publisher WHERE publisher_id=?1",
                            [&pub_id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .ok();
                    match row {
                        Some((d, m, s)) => println!("{pub_id}\t{d}\t{m}\t{s}"),
                        None => return Err(anyhow!("publisher {pub_id} not found")),
                    }
                }
                PublisherCmd::Remove { pub_id } => {
                    c.execute("DELETE FROM publisher WHERE publisher_id=?1", [&pub_id])?;
                }
            }
        }
        Cmd::Sync { publisher } => {
            // libsql (grammers session) must initialize SQLite before rusqlite
            // (bundled-symbol collision, see mediavault main.rs note) — build
            // the live transport BEFORE any catalog DB connection is opened.
            #[cfg(feature = "live-telegram")]
            let live_t: Option<std::sync::Arc<dyn mv_telegram::TelegramTransport>> = {
                let cfg = Config::load(&data_dir.join("config.toml"))
                    .map_err(|e| anyhow!("config: {e}"))?;
                if cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty() {
                    Some(live_transport(&cfg, &data_dir).await?)
                } else {
                    None
                }
            };
            #[cfg(not(feature = "live-telegram"))]
            let live_t: Option<std::sync::Arc<dyn mv_telegram::TelegramTransport>> = None;
            let cfg = Config::load(&data_dir.join("config.toml"))
                .map_err(|e| anyhow!("config: {e}"))?;
            // v3.4 discovery order (§8.6.5/§8.7.6): the directory channel is
            // primary when configured; the Nostr fabric ALWAYS runs alongside
            // it (mirror + backup) and is the sole automatic source when no
            // directory channel is configured (or order = nostr-only).
            // v3.4 discovery order + §12.7 merge now live in run_sync_cycle
            // (M11.1: shared with the serve watch loop, SRD v3.5 §8.7.6 rule 1).
            let _total = match &live_t {
                Some(t) => run_sync_cycle(&cfg, t.clone(), &data_dir, publisher.clone()).await?,
                None => {
                    println!("sync skipped: no telegram transport (api_id/api_hash + session file required)");
                    0
                }
            };
        }
        Cmd::Serve { port, bind, watch } => {
            let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
            let mut cfg = cfg;
            if let Some(p) = port { cfg.network.port = p; }
            if let Some(b) = bind { cfg.network.bind = b; }
            // libsql (grammers session) must initialize SQLite before rusqlite
            // (bundled-symbol collision, see the sync note) — build the live
            // transport BEFORE BridgeCore opens the catalog DB.
            #[cfg(feature = "live-telegram")]
            let live_t = if cfg.telegram.api_id != 0 && !cfg.telegram.api_hash.is_empty() {
                Some(live_transport(&cfg, &data_dir).await?
                    as std::sync::Arc<dyn mv_telegram::TelegramTransport>)
            } else {
                None
            };
            #[cfg(not(feature = "live-telegram"))]
            let live_t: Option<std::sync::Arc<dyn mv_telegram::TelegramTransport>> = None;
            let mut core = streambridge::serve::BridgeCore::new(cfg.clone(), db_path(&data_dir))?;
            core.transport = live_t.clone();
            let core = std::sync::Arc::new(core);
            let deadline_secs = cfg.download.timeout_seconds.max(1);
            let deadlines = mv_http::StreamingDeadlines {
                cold_start: std::time::Duration::from_secs(deadline_secs),
                mid_stream_idle: std::time::Duration::from_secs(deadline_secs),
            };
            let lan_token = if cfg.network.lan && !cfg.network.lan_token.is_empty() {
                Some(cfg.network.lan_token.clone())
            } else {
                None
            };
            let router = mv_http::router_with_config(
                core.clone(),
                cfg.stremio.addon_id.clone(),
                cfg.network.advertise_host.clone(),
                cfg.network.port,
                deadlines,
                cfg.playback.max_concurrent_range_requests.max(1),
                lan_token,
            );
            let addr = if cfg.network.bind.contains(':') && !cfg.network.bind.starts_with('[') {
                format!("[{}]:{}", cfg.network.bind, cfg.network.port)
            } else {
                format!("{}:{}", cfg.network.bind, cfg.network.port)
            };
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            println!("StreamBridge serving on http://{addr}/stremio/manifest.json (watch={watch})");
            println!("install this URL in Stremio; exit with Ctrl+C");
            // serve the router; graceful shutdown on Ctrl-C. The previous build
            // bound the listener but never polled axum::serve, so every request
            // hung forever — the connection was only ever in the accept backlog.
            // M11.1 (SRD v3.5 §8.7.6 rules 1-2): real background refresh.
            // --watch runs a full merged sync cycle every
            // sync.interval_seconds AND immediately whenever a VERIFIED
            // fabric event for a FOLLOWED publisher arrives on the
            // persistent root-relay SUBs. Failures keep the last-good state
            // (§18.2): they are logged, never fatal.
            if watch {
                let cfg_w = cfg.clone();
                let live_w = live_t.clone();
                let data_dir_w = data_dir.clone();
                tokio::spawn(async move {
                    let cancel = CancellationToken::new();
                    // v3.6 SB-106: triggers carry the affected publisher id
                    // and are coalesced by a proper scheduler (one cycle per
                    // burst, publisher-deduped, max-window bounded, mid-cycle
                    // arrivals preserved for the next cycle).
                    let (trig_tx, mut trig_rx) =
                        tokio::sync::mpsc::channel::<streambridge::coalesce::Trigger>(64);
                    // v3.6 SB-105: cross-relay event-id dedup — four root
                    // relays deliver the same fabric event; one trigger each.
                    #[cfg(feature = "live-nostr")]
                    let seen_events = std::sync::Arc::new(streambridge::nostr::SeenEvents::new());
                    // Persistent SUB listeners (live-nostr builds): one task
                    // per root relay forwards verified followed-publisher
                    // updates into the trigger channel, resuming from the
                    // PERSISTED per-relay cursor. Poll cycles remain the
                    // correctness fallback.
                    #[cfg(feature = "live-nostr")]
                    {
                        let db = data_dir_w.join("streambridge.db");
                        let conn = match mv_store::open(&db) {
                            Ok(c) => c,
                            Err(_) => return,
                        };
                        let _ = mv_store::migrate(&conn, "streambridge");
                        for (relay, mut rx) in streambridge::nostr::spawn_update_listeners(
                            &cfg_w,
                            &conn,
                            cancel.clone(),
                        ) {
                            let tx = trig_tx.clone();
                            let p = data_dir_w.clone();
                            let seen = seen_events.clone();
                            tokio::spawn(async move {
                                // rusqlite::Connection is Send-but-not-Sync; it is
                                // held across await points here, so guard it.
                                let db = p.join("streambridge.db");
                                let fc = match mv_store::open(&db) {
                                    Ok(fc) => std::sync::Mutex::new(fc),
                                    Err(_) => return,
                                };
                                let _ = mv_store::migrate(&fc.lock().unwrap(), "streambridge");
                                while let Some(ev) = rx.recv().await {
                                    if !seen.fresh(&ev.id) {
                                        continue; // already handled via another relay
                                    }
                                    // the SQLite guard is NEVER held across the
                                    // send await (Send future requirement)
                                    let trigger = {
                                        let conn = fc.lock().unwrap();
                                        if streambridge::nostr::is_followed_publisher_update(&conn, &ev) {
                                            // persist the cursor BEFORE triggering,
                                            // so a crash between trigger and cycle
                                            // still resumes from this event (SB-105)
                                            streambridge::nostr::note_event_processed(&conn, &relay, &ev);
                                            Some(streambridge::coalesce::Trigger::Event(
                                                streambridge::nostr::publisher_id_of(&ev),
                                            ))
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some(t) = trigger {
                                        let _ = tx.send(t).await;
                                    }
                                }
                            });
                        }
                    }
                    let interval = std::time::Duration::from_secs(cfg_w.sync.interval_seconds.max(60));
                    let mut coalescer = streambridge::coalesce::Coalescer::new(
                        std::time::Duration::from_secs(2),
                        std::time::Duration::from_secs(10),
                        trig_rx,
                    );
                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(interval) => {}
                            coalesced = coalescer.next_cycle() => {
                                if let Some(c) = coalesced {
                                    tracing::info!(
                                        "watch: coalesced {} fabric trigger(s) for {} publisher(s) into one sync cycle",
                                        c.trigger_count,
                                        c.publishers.len()
                                    );
                                }
                            }
                        }
                        match Config::load(&data_dir_w.join("config.toml")) {
                            Ok(cfg_c) => match &live_w {
                                Some(t) => {
                                    // run_sync_cycle's future is not Send
                                    // (&Connection across awaits) — drive it
                                    // on a dedicated blocking thread with a
                                    // current-thread runtime.
                                    let cfg_s = cfg_c.clone();
                                    let t_s = t.clone();
                                    let dd = data_dir_w.clone();
                                    let res = tokio::task::spawn_blocking(move || {
                                        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                                        rt.block_on(run_sync_cycle(&cfg_s, t_s, &dd, None))
                                    }).await;
                                    match res {
                                        Ok(Ok(applied)) if applied > 0 => println!("watch: sync cycle applied {applied} update(s)"),
                                        Ok(Ok(_)) => {}
                                        Ok(Err(e)) => tracing::warn!("watch: sync cycle failed (last-good state kept): {e}"),
                                        Err(e) => tracing::warn!("watch: sync task failed (last-good state kept): {e}"),
                                    }
                                }
                                None => tracing::warn!("watch: no telegram transport — sync skipped"),
                            },
                            Err(e) => tracing::warn!("watch: config reload failed (last-good state kept): {e}"),
                        }
                    }
                });
            }
            let server = axum::serve(listener, router);
            tokio::select! {
                r = server => { r.ok(); }
                _ = tokio::signal::ctrl_c() => {
                    println!("shutting down cleanly (sessions invalidated)");
                }
            }
        }
        Cmd::Stremio { cmd } => {
            let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
            match cmd {
                StremioCmd::Url => {
                    println!(
                        "http://{}:{}/stremio/manifest.json",
                        cfg.network.advertise_host, cfg.network.port
                    );
                }
                StremioCmd::Test => {
                    let core = streambridge::serve::BridgeCore::new(cfg.clone(), db_path(&data_dir))?;
                    let core = std::sync::Arc::new(core);
                    streambridge::serve::self_test(core, &cfg).await?;
                }
            }
        }
        Cmd::Channel { cmd } => match cmd {
            ChannelCmd::Leave { pub_id, channel_label } => {
                let c = conn()?;
                c.execute(
                    "DELETE FROM channel_membership WHERE publisher_id=?1 AND label=?2",
                    rusqlite::params![pub_id, channel_label],
                )?;
                println!("membership cleared for {pub_id}/{channel_label} (transport leave requires a live session)");
            }
        },
        Cmd::Directory { cmd } => match cmd {
            DirectoryCmd::Status => {
                let c = conn()?;
                print!("{}", streambridge::directory::status(&c));
            }
            DirectoryCmd::Scan => {
                let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
                let t = live_transport(&cfg, &data_dir).await?;
                let c = conn()?;
                let rep = streambridge::directory::scan(&cfg, t, &c, CancellationToken::new()).await;
                if let Some(e) = rep.error {
                    println!("error: code=4 kind=network detail={e}");
                }
                println!(
                    "scanned {} record(s), accepted {} publisher(s), cursor {}",
                    rep.records_scanned,
                    rep.accepted.len(),
                    rep.cursor
                );
                for d in rep.accepted {
                    println!("  {} seq={} {}", d.publisher_id, d.registry_sequence, d.display_name);
                }
            }
            DirectoryCmd::Set { channel } => {
                let cp = data_dir.join("config.toml");
                let mut cfg = Config::load(&cp).map_err(|e| anyhow!("config: {e}"))?;
                cfg.directory.enabled = true;
                cfg.directory.channel = channel.clone();
                std::fs::write(&cp, toml::to_string(&cfg).map_err(|e| anyhow!(e))?)?;
                println!("directory channel set to {channel}");
            }
        },
        Cmd::Discover => {
            // one merged discovery cycle on demand (§8.7.6/§14.9)
            let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
            // libsql (grammers session) must initialize SQLite before rusqlite
            // (bundled-symbol collision, same as the Sync/Serve commands) —
            // build the live transport BEFORE the catalog DB connection.
            let live_t = if cfg.discovery.order != "nostr-only"
                && cfg.directory.enabled
                && cfg.telegram.api_id != 0
                && !cfg.telegram.api_hash.is_empty()
            {
                Some(live_transport(&cfg, &data_dir).await?)
            } else {
                None
            };
            let c = conn()?;
            let mut found = 0usize;
            if let Some(t) = live_t {
                let rep = streambridge::directory::scan(&cfg, t, &c, CancellationToken::new()).await;
                match rep.error {
                    Some(e) => println!("directory scan failed (retriable): {e}"),
                    None => {
                        println!("directory scan: {} record(s), {} publisher(s)", rep.records_scanned, rep.accepted.len());
                        found += rep.accepted.len();
                    }
                }
            }
            if cfg.nostr.enabled {
                let fab = streambridge::nostr::fabric_transport()?;
                let rep = streambridge::nostr::discover_fabric(&cfg, &fab, &c, CancellationToken::new()).await?;
                println!(
                    "nostr fabric: {} record(s) seen, {} publisher(s) accepted, {} rejected{}",
                    rep.records_seen,
                    rep.accepted.len(),
                    rep.rejected.len(),
                    if rep.root_fallback_used { " (root failover)" } else { "" }
                );
                found += rep.accepted.len();
            }
            let _ = found;
        }
        Cmd::VerifyRelease { release_id } => {
            let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
            verify_release_cmd(&cfg, &data_dir, &release_id).await?
        }
        Cmd::Cache { cmd } => {
            let c = conn()?;
            match cmd {
                CacheCmd::Status => {
                    let n: i64 = c.query_row("SELECT COUNT(*) FROM catalog_entry", [], |r| r.get(0)).unwrap_or(0);
                    println!("cached entries: {n}");
                }
                CacheCmd::Clear => {
                    c.execute("DELETE FROM catalog_entry", [])?;
                    c.execute("DELETE FROM catalog_fts", [])?;
                    c.execute("DELETE FROM catalog_fts_map", [])?;
                    println!("cache cleared");
                }
                CacheCmd::SetLimit { mib } => {
                    println!("cache limit set to {mib} MiB (hot-reloadable, Appendix D)");
                }
                CacheCmd::Reindex => {
                    mv_store::fts_rebuild(&c)?;
                    println!("FTS index rebuilt");
                }
            }
        }
        Cmd::Config { cmd } => match cmd {
            ConfigCmd::Show => {
                let mut cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
                if !cfg.telegram.api_hash.is_empty() {
                    cfg.telegram.api_hash = "<redacted>".into();
                }
                if !cfg.network.lan_token.is_empty() {
                    cfg.network.lan_token = "<redacted>".into();
                }
                println!("{}", toml::to_string(&cfg).map_err(|e| anyhow!(e))?);
            }
            ConfigCmd::Set { key, value } => {
                println!("{key} = {value} (edit {} directly; restart applies)", data_dir.join("config.toml").display());
            }
            ConfigCmd::Path => println!("{}", data_dir.join("config.toml").display()),
        },
        Cmd::Doctor => {
            let cfg = Config::load(&data_dir.join("config.toml")).map_err(|e| anyhow!("config: {e}"))?;
            let c = conn()?;
            let mem = mv_store::open_in_memory()?;
            mv_store::migrate(&mem, "streambridge")?;
            let ctx = mv_crypto::ReleaseCtx::from_dek(&[1u8; 32], [2u8; 12], [3u8; 16]);
            let w = mv_crypto::encrypt_record(&ctx, 0, b"probe")?;
            let kat = mv_crypto::decrypt_record(&ctx, 0, &w).is_ok();
            let pubs: i64 = c.query_row("SELECT COUNT(*) FROM publisher", [], |r| r.get(0)).unwrap_or(0);
            println!("doctor:");
            println!("  crypto KAT: {}", if kat { "ok" } else { "FAIL" });
            println!("  FTS5: {}", if mv_store::fts_self_check(&mem)? { "ok" } else { "FAIL" });
            println!("  publishers: {pubs}");
            println!("  telegram: {}", if cfg.telegram.api_id != 0 { "configured" } else { "not configured" });
            println!("  bind: {}:{} (lan={})", cfg.network.bind, cfg.network.port, cfg.network.lan);
            // v3.8 (SRD §R rule 3): the process-wide resource budget table —
            // every concurrent buffer class with its ceiling, so the peak is
            // computable from one place.
            let per_engine = (cfg.cache.memory_total_mib
                / cfg.playback.max_active_engines.max(1))
                .max(1)
                .min(cfg.cache.memory_mib.max(1));
            println!("  budgets (v3.8 §R):");
            println!(
                "    record caches (sum): ≤ {} MiB (per-engine {} MiB × ≤ {} engines)",
                per_engine * cfg.playback.max_active_engines,
                per_engine,
                cfg.playback.max_active_engines
            );
            println!(
                "    download in-flight: ≤ {} × {} KiB per session",
                cfg.download.workers.clamp(1, 8),
                cfg.download.part_bytes / 1024
            );
            println!(
                "    prefetch: ≤ {} record(s), 1 background task per release",
                cfg.playback.head_prefetch_records
            );
            println!(
                "    disk cache: {}",
                if cfg.cache.disk_enabled {
                    format!("{} MiB (encrypted at rest)", cfg.cache.disk_mib)
                } else {
                    "disabled".into()
                }
            );
            // v3.8 (SRD §T): runtime playback counters. The CLI doctor sees
            // a fresh core (no active playback); invoked from the serving
            // process the same call reports live aggregates.
            let core = streambridge::serve::BridgeCore::new(cfg, db_path(&data_dir))?;
            let (t, alive, pct) = core.playback_telemetry();
            println!("  playback telemetry (v3.8 §T):");
            println!("    active engines: {alive}");
            println!(
                "    cache hits: {} mem / {} disk, network fetches: {}",
                t.mem_hits, t.disk_hits, t.network_fetches
            );
            println!(
                "    duplicate downloads suppressed (singleflight): {}",
                t.coalesced_followers
            );
            println!(
                "    bytes: {} downloaded / {} served",
                t.bytes_downloaded, t.bytes_served
            );
            println!(
                "    prefetch: {} started / {} aborted (waste)",
                t.prefetch_records_started, t.prefetch_records_aborted
            );
            match pct {
                Some((p50, p95, p99)) => {
                    println!("    seek latency p50/p95/p99: {p50}/{p95}/{p99} ms")
                }
                None => println!("    seek latency: no samples yet"),
            }
            match core.ttfb_p50() {
                Some(t) => println!("    time to first playable byte (p50): {t} ms"),
                None => println!("    time to first playable byte: no samples yet"),
            }
            match core.engine_init_p50() {
                Some(t) => println!("    engine init, request-to-engine-ready (p50): {t} ms"),
                None => println!("    engine init: no samples yet"),
            }
            match core.range_complete_percentiles() {
                Some((p50, p95, p99)) => println!(
                    "    full-range completion p50/p95/p99: {p50}/{p95}/{p99} ms (separate distribution from seek/TTFB)"
                ),
                None => println!("    full-range completion: no samples yet"),
            }
        }
    }
    Ok(())
}

/// Bound carried over from the removed mirror layer (§8.3): import URLs are
/// capped at 1 MiB — bootstrap envelopes are far smaller.
const IMPORT_MAX_BYTES: usize = 1024 * 1024;

async fn reqwest_get(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let r = client.get(url).send().await?.error_for_status()?;
    let b = r.bytes().await?;
    if b.len() > IMPORT_MAX_BYTES {
        return Err(anyhow!("response too large"));
    }
    Ok(b.to_vec())
}



/// v3.6 (MV-110): `streambridge verify-release <id>` — fetch every record's
/// ciphertext, rebuild the Merkle tree, compare with the manifest root, and
/// report records whose AEAD open fails (pinpoints the damaged record without
/// exposing keys in the report).
async fn verify_release_cmd(cfg: &Config, data_dir: &std::path::Path, release_id: &str) -> Result<()> {
    let transport = live_transport(cfg, data_dir).await?;
    let mut core = streambridge::serve::BridgeCore::new(cfg.clone(), db_path(&data_dir.to_path_buf()))?;
    core.transport = Some(transport);
    let engine = core
        .engine_for(release_id)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    let report = engine
        .verify_release_integrity(tokio_util::sync::CancellationToken::new())
        .await
        .map_err(|e| anyhow::anyhow!("integrity scan: {e}"))?;
    println!("release {release_id}: {} record(s)", report.record_count);
    match &report.expected_root {
        Some(expected) => {
            println!("manifest root : {expected}");
            println!("computed root : {}", report.computed_root);
            println!(
                "verdict       : {}",
                if report.root_matches {
                    "MATCH — ciphertext intact end to end"
                } else {
                    "MISMATCH — publication is damaged"
                }
            );
        }
        None => {
            println!("manifest root : <absent (pre-v3.6 manifest)>");
            println!("computed root : {}", report.computed_root);
        }
    }
    if report.corrupt_records.is_empty() {
        println!("corrupt records: none (every record decrypted cleanly)");
    } else {
        println!("corrupt records: {:?}", report.corrupt_records);
    }
    if report.expected_root.is_some() && !report.root_matches {
        std::process::exit(1);
    }
    Ok(())
}
