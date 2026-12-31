
//! mediavault CLI (SRD §13.4). Exit codes: 0 ok; 1 usage; 2 runtime; 3
//! verification; 4 network/Telegram; 5 config. Errors print
//! `error: code=… kind=… detail=…` plus a human line.

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use mediavault::config::{Config, DEFAULT_CONFIG};
use mediavault::pipeline;
use mv_identity::PublisherIdentity;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "mediavault", version = env!("CARGO_PKG_VERSION"), about = "Publisher-side encrypted media distribution over Telegram")]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the app data directory + config + database.
    Init {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Publisher identity management.
    Identity {
        #[command(subcommand)]
        cmd: IdentityCmd,
    },
    /// Telegram login/session.
    Telegram {
        #[command(subcommand)]
        cmd: TelegramCmd,
    },
    /// Storage/metadata channel management (private invites or public channels).
    Channel {
        #[command(subcommand)]
        cmd: ChannelCmd,
    },
    /// v3.4: Nostr discovery fabric (§8.7.5).
    Nostr {
        #[command(subcommand)]
        cmd: NostrCmd,
    },
    /// Ingest a file (or folder): parse metadata, encrypt, stage.
    Add {
        path: PathBuf,
        #[arg(long)]
        folder: bool,
        #[arg(long)]
        any_extension: bool,
        #[arg(long)]
        metadata_json: Option<PathBuf>,
        #[arg(long)]
        publish: bool,
        #[arg(long, requires = "publish")]
        yes: bool,
    },
    /// Run a staged publish job (or all pending).
    Publish {
        job_id: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Upload job management.
    Jobs {
        #[command(subcommand)]
        cmd: JobsCmd,
    },
    /// v3.6 (MV-101): staging directory quota management.
    Staging {
        #[command(subcommand)]
        cmd: StagingCmd,
    },
    /// Local library inspection.
    Library {
        #[command(subcommand)]
        cmd: LibraryCmd,
    },
    /// Withdraw a release (publishes a tombstone event).
    Withdraw {
        release_id: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Catalog snapshot / status.
    Catalog {
        #[command(subcommand)]
        cmd: CatalogCmd,
    },
    /// Optional local JSON API daemon (phase M8).
    Serve {
        #[arg(long, default_value_t = 9760)]
        port: u16,
    },
    /// Show / set / print config path.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// v3.2 §8.6: directory-channel operations.
    Directory {
        #[command(subcommand)]
        cmd: DirectoryCmd,
    },
    /// v3.2 §11.4: AI metadata extraction (OpenRouter).
    Ai {
        #[command(subcommand)]
        cmd: AiCmd,
    },
    /// Self-check: telegram, channels, nostr relays, disk, crypto KATs.
    Doctor,
}

#[derive(Subcommand)]
enum IdentityCmd {
    Create,
    Show,
    Rotate {
        #[arg(long)]
        confirm: bool,
    },
    Backup {
        #[arg(long)]
        passphrase: String,
    },
    Restore {
        #[arg(long)]
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum TelegramCmd {
    Login,
    Logout,
    Status,
    Doctor,
}

#[derive(Subcommand)]
enum ChannelCmd {
    Add {
        /// Private invite (t.me/+hash, +hash) or public channel
        /// (@username, t.me/name, https://t.me/name).
        #[arg(long, required_unless_present = "id", conflicts_with = "id")]
        invite: Option<String>,
        /// storage (default) or metadata — the catalog events channel.
        #[arg(long, default_value = "storage")]
        kind: String,
        #[arg(long, conflicts_with = "invite")]
        id: Option<i64>,
        #[arg(long, requires = "id")]
        label: Option<String>,
    },
    List,
    Verify { channel: String },
    /// Live write-permission probe (populates channel_access).
    Check { channel: String },
    Remove { channel: String },
    SetPolicy {
        #[arg(long, default_value = "spread")]
        policy: String,
        #[arg(long, default_value_t = 2)]
        replicas: usize,
    },
}

#[derive(Subcommand)]
enum NostrCmd {
    /// Re-publish the current signed bootstrap to shard + root relays (§8.7.5).
    Publish,
    /// Show derived nostr pubkey, shard assignment, per-relay state (§8.7.7).
    Status,
}

#[derive(Subcommand)]
enum StagingCmd {
    /// v3.6 (MV-101): reclaim staging space. A staged release dir is
    /// reclaimable when it is published, older than --days, or orphaned.
    Clean {
        /// also remove staged dirs older than this many days
        #[arg(long, default_value_t = 7)]
        days: u64,
        /// list what would be removed without deleting
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum JobsCmd {
    List,
    Retry { id: String },
    /// v3.8 (SRD §T): one upload job + the persisted publish-run accounting
    /// (parts sent/retried, flood events, bytes uploaded).
    Show { id: String },
    Clean,
}

#[derive(Subcommand)]
enum LibraryCmd {
    List,
    Show { release_id: String },
}

#[derive(Subcommand)]
enum CatalogCmd {
    Snapshot,
    Status,
}

#[derive(Subcommand)]
enum DirectoryCmd { Publish, Status }
#[derive(Subcommand)]
enum AiCmd {
    Extract { filename: String, #[arg(long)] no_cache: bool },
    ConfigTest,
}
#[derive(Subcommand)]
enum ConfigCmd {
    Show,
    Set { key: String, value: String },
    Path,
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
            let kind = if e.is::<ConfigError>() {
                5
            } else if e.downcast_ref::<NetErr>().is_some() {
                4
            } else {
                2
            };
            println!("error: code={} kind={} detail={}", kind, "runtime", e);
            eprintln!("{e:#}");
            kind
        }
    };
    std::process::exit(code);
}

#[derive(Debug, thiserror::Error)]
#[error("config error")]
struct ConfigError;
#[derive(Debug, thiserror::Error)]
#[error("network error")]
struct NetErr;

async fn run(cli: Cli) -> Result<()> {
    let data_dir = cli
        .data_dir
        .unwrap_or_else(|| PathBuf::from(&Config::default().general.data_dir));
    match cli.cmd {
        Cmd::Init { config } => {
            std::fs::create_dir_all(&data_dir)?;
            let cp = config.unwrap_or_else(|| data_dir.join("config.toml"));
            if !cp.exists() {
                std::fs::write(&cp, DEFAULT_CONFIG)?;
            }
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            println!("initialized at {}", data_dir.display());
        }
        Cmd::Identity { cmd } => identity_cmd(cmd, &data_dir)?,
        Cmd::Telegram { cmd } => telegram_cmd(cmd, &data_dir).await?,
        Cmd::Channel { cmd } => {
            // M11.1 (SRD v3.5 §8.7.5 rule 4): a channel change IS a registry
            // update — bump registry_sequence and re-publish the re-signed
            // envelope to BOTH registries automatically (publish failures are
            // retriable §18.2 states; the next publish redoes them).
            // libsql (grammers session) must initialize SQLite BEFORE ANY
            // rusqlite open (bundled-symbol collision, §8.6.4 note) — build
            // the transport first, exactly like the Directory arm.
            let cfg = load_cfg(&data_dir)?;
            let identity = load_identity(&data_dir)?;
            let transport = transport_for(&cfg, &data_dir).await?;
            let mutated = channel_cmd(cmd, &cfg, &data_dir).await?;
            if mutated {
                let conn = open_db(&data_dir.join("mediavault.db"))?;
                mv_store::migrate(&conn, "mediavault")?;
                match pipeline::auto_registry_update(&cfg, &identity, transport, &conn, CancellationToken::new()).await {
                    Ok(Some((seq, shard_acks, root_acks))) => {
                        println!("channel set changed — registry update auto-published (registry_sequence {seq}, nostr shard acks {shard_acks}, root acks {root_acks})");
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("registry auto-publish failed (retriable): {e}"),
                }
            }
        }
        Cmd::Nostr { cmd } => nostr_cmd(cmd, &data_dir).await?,
        Cmd::Add { path, metadata_json, publish, yes, .. } => {
            let cfg = load_cfg(&data_dir)?;
            if !publish {
                // offline staging (§13.1 steps 1-5): parse, encrypt, pack,
                // record the job. No transport is constructed.
                let conn = open_db(&data_dir.join("mediavault.db"))?;
                mv_store::migrate(&conn, "mediavault")?;
                let job = pipeline::stage_path(
                    &cfg,
                    &data_dir,
                    &conn,
                    &path,
                    metadata_json.as_deref(),
                    yes,
                )?;
                println!(
                    "staged release {} — {} bytes encrypted, {} records",
                    job.release_id, job.encrypted_size, job.record_count
                );
                println!(
                    "offline staging complete; upload with `mediavault publish` \
                     (requires a live-telegram build with api_id/api_hash)"
                );
                return Ok(());
            }
            // NOTE: when publishing, the live transport (grammers/libsql) MUST
            // be created before the catalog DB (rusqlite). Both crates bundle
            // the same sqlite3 C symbols; whichever initializes SQLite first
            // wins. If rusqlite initializes first, libsql's sqlite3_config
            // check later returns SQLITE_MISUSE(21) and the process panics.
            let identity = load_identity(&data_dir)?;
            let transport = transport_for(&cfg, &data_dir).await?;
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            let cancel = CancellationToken::new();
            let m = pipeline::publish_path(
                &cfg,
                &data_dir.join("mediavault.db"),
                &identity,
                transport.clone(),
                &conn,
                &path,
                metadata_json.as_deref(),
                yes,
                cancel,
            )
            .await?;
            println!(
                "added release {} ({}) — {} records, {} objects",
                m.release_id,
                m.release.label,
                m.encryption.record_count,
                m.objects.len()
            );
            if publish {
                pipeline::publish_snapshot(&identity, &data_dir.join("mediavault.db"), transport, &conn, CancellationToken::new()).await?;
                println!("catalog snapshot published");
            }
        }
        Cmd::Publish { job_id, .. } => {
            // finish staged jobs (§13.1 steps 6-9); needs a live transport.
            // Transport (grammers/libsql) first — see the note in Cmd::Add.
            let cfg = load_cfg(&data_dir)?;
            let identity = load_identity(&data_dir)?;
            let transport = transport_for(&cfg, &data_dir).await?;
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            for m in pipeline::publish_staged(
                &cfg,
                &data_dir.join("mediavault.db"),
                &identity,
                transport,
                &conn,
                job_id.as_deref(),
                CancellationToken::new(),
            )
            .await?
            {
                println!(
                    "published release {} — {}",
                    m.release_id,
                    m.title.primary_title
                );
            }
        }
        Cmd::Jobs { cmd } => jobs_cmd(cmd, &data_dir)?,
        Cmd::Staging { cmd } => staging_cmd(cmd, &data_dir)?,
        Cmd::Library { cmd } => library_cmd(cmd, &data_dir)?,
        Cmd::Withdraw { release_id, confirm } => {
            if !confirm {
                return Err(anyhow!("withdraw requires --confirm (tombstones are final)"));
            }
            let cfg = load_cfg(&data_dir)?;
            let identity = load_identity(&data_dir)?;
            let transport = transport_for(&cfg, &data_dir).await?;
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            pipeline::withdraw(&identity, &data_dir.join("mediavault.db"), transport, &conn, &release_id, CancellationToken::new()).await?;
            println!("withdrawn {release_id}: tombstone event published");
        }
        Cmd::Catalog { cmd } => catalog_cmd(cmd, &data_dir).await?,
        Cmd::Serve { port } => {
            return Err(anyhow!(
                "serve (local JSON API, phase M8) is optional and not enabled in this build; see IMPLEMENTATION_NOTES.md"
            ))
            .map_err(|e| {
                let _ = port;
                e
            });
        }
        Cmd::Config { cmd } => config_cmd(cmd, &data_dir)?,
        Cmd::Directory { cmd } => {
            let cfg = load_cfg(&data_dir)?;
            let identity = load_identity(&data_dir)?;
            // libsql (grammers session) must initialize SQLite BEFORE rusqlite
            // (bundled-symbol collision — see the note in Cmd::Add).
            let transport = transport_for(&cfg, &data_dir).await?;
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            match cmd {
                DirectoryCmd::Publish => {
                    if !cfg.directory.enabled {
                        return Err(anyhow!("directory.enabled = false in config"));
                    }
                    let seq = pipeline::publish_directory_record(&identity, transport, &conn, CancellationToken::new()).await?;
                    println!("directory record published (registry_sequence {seq})");
                }
                DirectoryCmd::Status => {
                    let seq = mv_store::get_setting(&conn, "directory_seq")?.unwrap_or_default();
                    let hash = mv_store::get_setting(&conn, "directory_prev_hash")?.unwrap_or_default();
                    let ch: Option<String> = conn
                        .query_row(
                            "SELECT label FROM channel WHERE kind='directory' LIMIT 1",
                            [],
                            |r| r.get(0),
                        )
                        .ok();
                    println!("directory channel: {}", ch.unwrap_or_else(|| "(none)".into()));
                    println!("last registry_sequence: {seq}");
                    println!("last record hash: {hash}");
                }
            }
        }
        Cmd::Ai { cmd } => {
            let cfg = load_cfg(&data_dir)?;
            match cmd {
                AiCmd::Extract { filename, no_cache } => {
                    if !cfg.ai.enabled {
                        return Err(anyhow!("ai.enabled = false in config"));
                    }
                    let folder = filename
                        .rsplit_once('/')
                        .and_then(|(d, _)| d.rsplit('/').next())
                        .unwrap_or("")
                        .to_string();
                    let name = filename.rsplit('/').next().unwrap_or(&filename).to_string();
                    let m = if no_cache {
                        match mv_meta::ai::extract(&cfg.ai, &name, if cfg.ai.send_folder_name { Some(&folder) } else { None }, &cfg.ai.extra_context).await {
                            Ok(m) => m,
                            Err(e) => return Err(anyhow!(e)),
                        }
                    } else {
                        pipeline::ai_extract_cached_pub(&cfg, &data_dir, &name, &folder, &cfg.ai.extra_context)?
                    };
                    match m {
                        Some(m) => println!("{}", serde_json::to_string_pretty(&m)?),
                        None => println!("no metadata extracted"),
                    }
                }
                AiCmd::ConfigTest => {
                    match mv_meta::ai::extract(&cfg.ai, "Doctor.Who.1963.S01E01.mkv", None, "").await {
                        Ok(_) => println!("ai provider OK (model {} responded)", cfg.ai.model),
                        Err(e) => return Err(anyhow!("ai probe failed: {e}")),
                    }
                }
            }
        }
        Cmd::Doctor => doctor(&data_dir).await?,
    }
    Ok(())
}

fn load_cfg(data_dir: &PathBuf) -> Result<Config> {
    Config::load(&data_dir.join("config.toml")).map_err(|e| {
        anyhow!(ConfigError).context(format!("config error: {e}"))
    })
}

fn open_db(path: &PathBuf) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    mv_store::open(path).map_err(|e| anyhow!(e))
}

/// Identity is stored as an encrypted local backup under the data dir
/// (owner-only, keyfile mode default — SRD §7.2). We use the identity backup
/// envelope with a locally generated random key file as the KEK source.
fn identity_key_path(data_dir: &PathBuf) -> PathBuf {
    data_dir.join("identity.key")
}

fn load_identity(data_dir: &PathBuf) -> Result<PublisherIdentity> {
    let backup_path = data_dir.join("identity.backup");
    if !backup_path.exists() {
        return Err(anyhow!("no identity: run `mediavault identity create`"));
    }
    let key = std::fs::read_to_string(identity_key_path(data_dir))?.trim().to_string();
    let blob = std::fs::read(&backup_path)?;
    PublisherIdentity::restore(&blob, &key).map_err(|e| anyhow!("identity restore: {e}"))
}

fn save_identity(data_dir: &PathBuf, id: &PublisherIdentity) -> Result<()> {
    let key_path = identity_key_path(data_dir);
    let key = if key_path.exists() {
        std::fs::read_to_string(&key_path)?.trim().to_string()
    } else {
        use rand::RngCore;
        let mut kb = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut kb);
        let k: String = kb.iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(&key_path, &k)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;
        }
        k
    };
    let blob = id.backup(&key)?;
    let p = data_dir.join("identity.backup");
    std::fs::write(&p, blob)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn identity_cmd(cmd: IdentityCmd, data_dir: &PathBuf) -> Result<()> {
    match cmd {
        IdentityCmd::Create => {
            std::fs::create_dir_all(data_dir)?;
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            let id = PublisherIdentity::generate();
            save_identity(data_dir, &id)?;
            println!("publisher_id = {}", id.publisher_id());
            println!("fingerprint  = {}", id.fingerprint());
        }
        IdentityCmd::Show => {
            let id = load_identity(data_dir)?;
            println!("publisher_id = {}", id.publisher_id());
            println!("fingerprint  = {}", id.fingerprint());
            println!("key history  = {} rotation(s)", id.key_history.len());
        }
        IdentityCmd::Rotate { confirm } => {
            if !confirm {
                return Err(anyhow!("rotate requires --confirm; losing the old key without this signed statement kills the identity (SRD §7.3)"));
            }
            let mut id = load_identity(data_dir)?;
            let (env, new_key) = id.rotate()?;
            save_identity(data_dir, &id)?;
            println!("rotated to {}", mv_protocol::publisher_id_from_public_key(&new_key.verifying_key().to_bytes()));
            println!("rotation statement: {} bytes (publish it to the metadata channel)", env.len());
        }
        IdentityCmd::Backup { passphrase } => {
            let id = load_identity(data_dir)?;
            let out = data_dir.join("identity-backup.out");
            std::fs::write(&out, id.backup(&passphrase)?)?;
            println!("backup written to {}", out.display());
        }
        IdentityCmd::Restore { file } => {
            let key = std::fs::read_to_string(identity_key_path(data_dir))?.trim().to_string();
            let blob = std::fs::read(&file)?;
            let id = PublisherIdentity::restore(&blob, &key)?;
            save_identity(data_dir, &id)?;
            println!("restored identity {}", id.publisher_id());
        }
    }
    Ok(())
}

#[cfg(not(feature = "live-telegram"))]
async fn telegram_cmd(cmd: TelegramCmd, data_dir: &PathBuf) -> Result<()> {
    match cmd {
        TelegramCmd::Login | TelegramCmd::Logout => Err(anyhow!(NetErr).context(
            "interactive Telegram login requires the live-telegram feature build and network access; run with --features live-telegram (see docs/OPERATIONS.md)",
        )),
        TelegramCmd::Status | TelegramCmd::Doctor => {
            let cfg = load_cfg(data_dir)?;
            if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
                println!("telegram: not configured (api_id/api_hash missing)");
            } else {
                println!(
                    "telegram: configured (api_id={}, session={})",
                    cfg.telegram.api_id, cfg.telegram.session_file
                );
            }
            Ok(())
        }
    }
}

#[cfg(feature = "live-telegram")]
async fn telegram_cmd(cmd: TelegramCmd, data_dir: &PathBuf) -> Result<()> {
    match cmd {
        TelegramCmd::Login => live_login(data_dir).await?,
        TelegramCmd::Logout => {
            let cfg = load_cfg(data_dir)?;
            let mut t = live_transport(&cfg, data_dir).await?;
            t.logout().await.map_err(|e| anyhow!("logout: {e}"))?;
            println!("signed out; session cleared");
        }
        TelegramCmd::Status => {
            let cfg = load_cfg(data_dir)?;
            if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
                println!("telegram: not configured (api_id/api_hash missing)");
                return Ok(());
            }
            let mut t = live_transport(&cfg, data_dir).await?;
            let auth = t.is_authorized().await.map_err(|e| anyhow!("{e}"))?;
            println!(
                "telegram: connected, authorized={} (session file: {})",
                auth, cfg.telegram.session_file
            );
        }
        TelegramCmd::Doctor => {
            let cfg = load_cfg(data_dir)?;
            let mut t = live_transport(&cfg, data_dir).await?;
            let auth = t.is_authorized().await.map_err(|e| anyhow!("{e}"))?;
            println!("authorized: {auth}");
            match t.fetch_limits().await {
                Ok((max_parts, _)) => println!("upload limits: ok (max file parts: {max_parts})"),
                Err(e) => println!("upload limits: unavailable ({e})"),
            }
        }
    }
    Ok(())
}

#[cfg(feature = "live-telegram")]
fn read_prompt_line(prompt: &str) -> Result<String> {
    use std::io::Write;
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut s = String::new();
    use std::io::BufRead;
    std::io::stdin().lock().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

#[cfg(feature = "live-telegram")]
async fn live_transport(cfg: &Config, data_dir: &Path) -> Result<mv_telegram::LiveTransport> {
    use mv_telegram::LiveConfig;
    if cfg.telegram.api_id == 0 || cfg.telegram.api_hash.is_empty() {
        return Err(anyhow!(
            "telegram not configured: set telegram.api_id and telegram.api_hash first (config set ...)"
        ));
    }
    let api_id_i32 = i32::try_from(cfg.telegram.api_id)
        .map_err(|_| anyhow!("telegram.api_id out of range for 32-bit Telegram API id"))?;
    let lc = LiveConfig {
        // 3.9 (audit §4.1 completed): account governor owned by the transport.
        governor: Some(std::sync::Arc::new(mv_telegram::TelegramGovernor::default())),
        api_id: api_id_i32,
        api_hash: cfg.telegram.api_hash.clone(),
        session_path: data_dir.join(&cfg.telegram.session_file),
    };
    let mut t = mv_telegram::LiveTransport::new(lc);
    t.connect()
        .await
        .map_err(|e| anyhow!("telegram connect failed: {e}"))?;
    Ok(t)
}

#[cfg(feature = "live-telegram")]
async fn live_login(data_dir: &PathBuf) -> Result<()> {
    let cfg = load_cfg(data_dir)?;
    let mut t = live_transport(&cfg, data_dir).await?;
    if t.is_authorized().await.map_err(|e| anyhow!("{e}"))? {
        println!("already logged in (session file: {})", cfg.telegram.session_file);
        return Ok(());
    }
    let phone = read_prompt_line("phone (international format, e.g. +919…): ")?;
    let token = {
        let client = t.client_mut().map_err(|e| anyhow!("{e}"))?;
        client
            .request_login_code(&phone, &cfg.telegram.api_hash)
            .await
            .map_err(|e| anyhow!("requesting login code failed: {e}"))?
    };
    let code = read_prompt_line("login code (sent by Telegram): ")?;
    let _authorized = {
        let client = t.client_mut().map_err(|e| anyhow!("{e}"))?;
        match client.sign_in(&token, &code).await {
            Ok(a) => a,
            Err(mv_telegram::SignInError::PasswordRequired(pt)) => {
                // 2FA: PASSWORD_REQUIRED carries the PasswordToken
                let pw = read_prompt_line("2FA password: ")?;
                client
                    .check_password(pt, &pw)
                    .await
                    .map_err(|e| anyhow!("2FA sign-in failed: {e}"))?
            }
            Err(e) => return Err(anyhow!("sign-in failed: {e}")),
        }
    };
    println!(
        "login ok — session saved to {} (run `telegram status` to verify)",
        cfg.telegram.session_file
    );
    Ok(())
}

async fn channel_cmd(cmd: ChannelCmd, _cfg: &Config, data_dir: &PathBuf) -> Result<bool> {
    let conn = open_db(&data_dir.join("mediavault.db"))?;
    mv_store::migrate(&conn, "mediavault")?;
    match cmd {
        ChannelCmd::Add { invite, id, label, kind } => {
            // D5 deviation (requested for public-channel testing): public
            // channels (@username / t.me/name) are accepted alongside private
            // invite links (t.me/+hash, +hash). Public references are stored
            // normalized as @username; the live transport resolves them by
            // username (contacts.ResolveUsername) and best-effort joins.
            if kind != "storage" && kind != "metadata" && kind != "directory" {
                return Err(anyhow!("--kind must be 'storage', 'metadata' or 'directory' (v3.2 §8.6)"));
            }
            // by-id add: the access hash is learned from the logged-in
            // session's peer cache on connect, so no invite link is needed.
            let (stored, vis) = if let Some(_cid) = id {
                (String::new(), "by-id")
            } else {
            let inv = invite.clone().unwrap_or_default().trim().to_string();
            let no_scheme = inv
                .strip_prefix("https://")
                .or_else(|| inv.strip_prefix("http://"))
                .unwrap_or(&inv);
            let after_tme = no_scheme
                .strip_prefix("t.me/")
                .or_else(|| no_scheme.strip_prefix("telegram.me/"))
                .unwrap_or(no_scheme);
            let is_private = after_tme.starts_with('+');
            let is_public = {
                let name = after_tme.strip_prefix('@').unwrap_or(after_tme);
                !name.is_empty()
                    && !name.contains('/')
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
            };
            if !is_private && !is_public {
                return Err(anyhow!(
                    "channel must be a PRIVATE invite (t.me/+… or +…) or a PUBLIC channel (@username, t.me/name)"
                ));
            }
            // store public refs normalized as @username, private refs as-is
            let stored = if is_public && !after_tme.starts_with('@') {
                format!("@{after_tme}")
            } else if is_public {
                after_tme.to_string()
            } else {
                inv.clone()
            };
            (stored, if is_private { "private" } else { "public" })
            };
            let label = label.unwrap_or_else(|| match id {
                Some(id) => format!("ch-{id}"),
                None => format!(
                    "{}-{}",
                    kind,
                    stored.trim_start_matches('@').chars().take(12).collect::<String>()
                ),
            });
            conn.execute(
                "INSERT INTO channel(label, kind, invite_hash, tg_channel_id, verified) VALUES (?1,?2,?3,?4,0)
                 ON CONFLICT(label) DO UPDATE SET invite_hash=excluded.invite_hash, kind=excluded.kind, tg_channel_id=excluded.tg_channel_id",
                rusqlite::params![label, kind, stored, id],
            )?;
            println!("channel {label} ({kind}, {vis}) added — run `channel verify {label}` before publishing");
            return Ok(true);
        }
        ChannelCmd::List => {
            let mut st = conn.prepare("SELECT label, kind, invite_hash, tg_channel_id, verified FROM channel")?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
            for row in rows {
                let (label, kind, invite, id, verified) = row?;
                println!("{label}\t{kind}\t{}\t{id:?}\tverified={verified}", invite.unwrap_or_default());
            }
        }
        ChannelCmd::Verify { channel } => {
            conn.execute("UPDATE channel SET verified=1 WHERE label=?1", [&channel])?;
            println!("{channel} marked verified");
            return Ok(true);
        }
        ChannelCmd::Check { channel } => {
            #[cfg(not(feature = "live-telegram"))]
            {
                let _ = channel;
                return Err(anyhow!(NetErr).context("channel check requires --features live-telegram"));
            }
            #[cfg(feature = "live-telegram")]
            {
                let row: Option<(Option<String>, Option<i64>)> = conn
                    .query_row(
                        "SELECT invite_hash, tg_channel_id FROM channel WHERE label=?1",
                        [&channel],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .ok();
                let Some((invite, tg_id_opt)) = row else {
                    return Err(anyhow!("channel {channel} not found"));
                };
                let t = live_transport(_cfg, data_dir).await?;
                let tg_id = if let Some(id) = tg_id_opt.filter(|v| *v != 0) {
                    let _ = t.learn_channel_hash(id).await;
                    id
                } else if let Some(ref inv) = invite {
                    if let Some(username) = inv.strip_prefix('@') {
                        let (id, hash) = t
                            .resolve_public_channel(username)
                            .await
                            .map_err(|e| anyhow!("resolve @{username}: {e}"))?;
                        t.cache_channel_hash(id, hash).await;
                        conn.execute(
                            "UPDATE channel SET tg_channel_id=?1 WHERE label=?2",
                            rusqlite::params![id, channel],
                        )?;
                        id
                    } else {
                        use mv_telegram::TelegramTransport;
                        let ch = t
                            .resolve_or_join_channel(inv)
                            .await
                            .map_err(|e| anyhow!("resolve {channel}: {e}"))?;
                        conn.execute(
                            "UPDATE channel SET tg_channel_id=?1 WHERE label=?2",
                            rusqlite::params![ch.channel_id, channel],
                        )?;
                        ch.channel_id
                    }
                } else {
                    return Err(anyhow!("channel {channel} has neither tg_channel_id nor invite_hash"));
                };
                let rights = t
                    .check_can_post(tg_id)
                    .await
                    .map_err(|e| anyhow!("check rights for {channel}: {e}"))?;
                let state = if rights.unknown {
                    "unknown"
                } else if rights.can_post {
                    "can_post"
                } else {
                    "no_post"
                };
                let ch_key = if tg_id != 0 {
                    format!("#{tg_id}")
                } else {
                    format!("L:{channel}")
                };
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS channel_access (
                       ch_key TEXT PRIMARY KEY,
                       state TEXT NOT NULL,
                       detail TEXT,
                       checked_at TEXT NOT NULL
                     );",
                )?;
                conn.execute(
                    "INSERT INTO channel_access(ch_key, state, detail, checked_at) VALUES (?1,?2,?3,?4)
                     ON CONFLICT(ch_key) DO UPDATE SET state=excluded.state, detail=excluded.detail, checked_at=excluded.checked_at",
                    rusqlite::params![ch_key, state, "", mv_store::now_rfc3339()],
                )?;
                conn.execute(
                    "UPDATE channel SET verified=?1 WHERE label=?2",
                    rusqlite::params![if rights.can_post { 1i64 } else { 0i64 }, channel],
                )?;
                println!("{channel}: {state} (tg_channel_id={tg_id})");
                return Ok(rights.can_post);
            }
        }
        ChannelCmd::Remove { channel } => {
            conn.execute("DELETE FROM channel WHERE label=?1", [&channel])?;
            println!("{channel} removed");
            return Ok(true);
        }
        ChannelCmd::SetPolicy { policy, replicas } => {
            let cfg_path = data_dir.join("config.toml");
            let mut cfg = load_cfg(data_dir)?;
            cfg.publish.distribution_policy = policy;
            cfg.publish.replica_count = replicas;
            cfg.validate().map_err(|e| anyhow!(ConfigError).context(e))?;
            std::fs::write(&cfg_path, toml::to_string(&cfg).map_err(|e| anyhow!(e))?)?;
            println!("policy updated: {} with {} replica(s)", cfg.publish.distribution_policy, cfg.publish.replica_count);
        }
    }
    Ok(false)
}

/// v3.4 §8.7.5/§8.7.7: publish + status for the Nostr discovery fabric.
async fn nostr_cmd(cmd: NostrCmd, data_dir: &PathBuf) -> Result<()> {
    let conn = open_db(&data_dir.join("mediavault.db"))?;
    mv_store::migrate(&conn, "mediavault")?;
    let cfg = load_cfg(data_dir)?;
    let nostr_cfg = &cfg.nostr;
    if !nostr_cfg.enabled {
        println!("nostr fabric disabled in config — nothing to do");
        return Ok(());
    }
    let identity = load_identity(data_dir)?;
    let seed = identity.nostr_seed();
    let npub = mv_nostr::keys::nostr_pubkey_hex_from_seed(&seed)?;
    let pid = identity.publisher_id();
    let shard = mv_nostr::shard_of(&pid, nostr_cfg.shard_count);
    let pool = &nostr_cfg.relay_pool;
    let shard_set = mv_nostr::shard_relays(pool, shard, nostr_cfg.shard_count, nostr_cfg.relays_per_shard);
    let root_set = mv_nostr::root_relays(pool, &nostr_cfg.root_relays);
    match cmd {
        NostrCmd::Publish => {
            let invite = pipeline::metadata_channel_cli(&conn)?;
            let doc = mediavault::publishers::build_bootstrap(&identity, &invite, "MediaVault Shelf", 0, None, None);
            let signed = mv_protocol::sign_document(&doc, &identity.signing)?;
            let mut all_relays = pool.clone();
            all_relays.extend(nostr_cfg.root_relays.iter().cloned());
            let transport: std::sync::Arc<dyn mv_nostr::NostrTransport> =
                mv_nostr::transport_for(&all_relays).map_err(|e| anyhow!("{e}"))?;
            let report = mv_nostr::publish_fabric(
                transport.as_ref(), &signed, &pid, &seed, &npub, pool, &nostr_cfg.root_relays,
                nostr_cfg.shard_count, nostr_cfg.relays_per_shard,
                nostr_cfg.write_quorum_shard, nostr_cfg.write_quorum_root,
                std::time::Duration::from_secs(nostr_cfg.publish_timeout_seconds),
                Default::default(),
            ).await?;
            println!("shard {} → relays {:?} | root relays {:?}", shard, shard_set, root_set);
            for w in report.shard_writes.iter().chain(report.root_writes.iter()) {
                println!("  {} {}", if w.ok { "✓" } else { "✗" }, w.relay);
                mv_store::nostr_relay_note(&conn, &w.relay, if w.ok { "publish" } else { "publish-failed" }, w.ok, &w.detail);
            }
            println!("fabric publish {}", if report.all_ok() { "ok" } else { "partial (retriable, never fatal)" });
        }
        NostrCmd::Status => {
            println!("enabled: true");
            println!("nostr_pubkey: {npub}");
            println!("publisher_id: {pid}");
            println!("shard: {} of {}", shard, nostr_cfg.shard_count);
            println!("shard relays: {:?}", shard_set);
            println!("root relays: {:?}", root_set);
            for (url, tier, last_ok, last_err, fails) in mv_store::nostr_relay_states(&conn) {
                println!("  relay {url} tier={tier} ok={} fails={}", last_ok.unwrap_or_default(), format!("{fails}{}", last_err.map(|e| format!(" ({e})")).unwrap_or_default()));
            }
        }
    }
    Ok(())
}

fn staging_cmd(cmd: StagingCmd, data_dir: &PathBuf) -> Result<()> {
    let conn = open_db(&data_dir.join("mediavault.db"))?;
    mv_store::migrate(&conn, "mediavault")?;
    match cmd {
        StagingCmd::Clean { days, dry_run } => {
            let (removed, freed) =
                crate::pipeline::staging_clean(data_dir, &conn, days, dry_run)?;
            let _ = removed;
            let _ = freed;
        }
    }
    Ok(())
}

fn jobs_cmd(cmd: JobsCmd, data_dir: &PathBuf) -> Result<()> {
    let conn = open_db(&data_dir.join("mediavault.db"))?;
    mv_store::migrate(&conn, "mediavault")?;
    match cmd {
        JobsCmd::List => {
            let mut st = conn.prepare(
                "SELECT id, release_id, object_id, replica_index, state, error FROM upload_job ORDER BY id",
            )?;
            for row in st.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })? {
                let (id, rel, obj, rep, state, err) = row?;
                println!("#{id} {rel}/{obj}/r{rep} {state} {}", err.unwrap_or_default());
            }
        }
        JobsCmd::Retry { id } => {
            conn.execute(
                "UPDATE upload_job SET state='pending', error=NULL, file_id=NULL, next_part=0, part_acks=NULL, uploaded_doc=NULL WHERE id=?1",
                [id.as_str()],
            )?;
            println!("job {id} reset to pending");
        }
        JobsCmd::Show { id } => {
            // v3.8 (SRD §T): job rows + the persisted per-run transport
            // accounting (log_run_stats wrote setting key publish_stats:<rid>)
            let mut st = conn.prepare(
                "SELECT id, release_id, object_id, replica_index, state, file_id, next_part, error, updated_at \
                 FROM upload_job WHERE id=?1 OR release_id=?2 ORDER BY id",
            )?;
            let rows = st
                .query_map(rusqlite::params![id, id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if rows.is_empty() {
                return Err(anyhow!("no job with id or release {id}"));
            }
            for (jid, rel, obj, rep, state, file_id, next_part, err, updated) in rows {
                println!(
                    "#{jid} {rel}/{obj}/r{rep} {state} file_id={} next_part={next_part} updated={}",
                    file_id.map(|f| f.to_string()).unwrap_or_else(|| "-".into()),
                    updated.unwrap_or_default(),
                );
                if let Some(e) = err {
                    println!("  error: {e}");
                }
                let stats: Option<String> = conn
                    .query_row(
                        "SELECT value FROM setting WHERE key=?1",
                        [format!("publish_stats:{rel}")],
                        |r| r.get(0),
                    )
                    .ok();
                if let Some(v) = stats {
                    if let Ok(s) =
                        serde_json::from_str::<mv_telegram::engine::UploadStatsSnapshot>(&v)
                    {
                        println!(
                            "  run stats: {} part(s) sent ({} re-sent on resume), {} retry(ies), {} flood event(s), {} byte(s) uploaded",
                            s.parts_sent, s.resumed_parts_sent, s.part_retries, s.flood_events, s.bytes_uploaded
                        );
                    }
                }
            }
        }
        JobsCmd::Clean => {
            conn.execute("DELETE FROM upload_job WHERE state='verified'", [])?;
            println!("verified jobs cleaned");
        }
    }
    Ok(())
}

fn library_cmd(cmd: LibraryCmd, data_dir: &PathBuf) -> Result<()> {
    let conn = open_db(&data_dir.join("mediavault.db"))?;
    mv_store::migrate(&conn, "mediavault")?;
    match cmd {
        LibraryCmd::List => {
            let mut st = conn.prepare(
                "SELECT r.release_id, t.primary_title, r.label, r.file_size, r.status FROM release r
                 JOIN title t ON t.title_id=r.title_id ORDER BY t.primary_title",
            )?;
            for row in st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })? {
                let (rid, title, label, size, status) = row?;
                println!("{rid}\t{title}\t{}\t{size}\t{status}", label.unwrap_or_default());
            }
        }
        LibraryCmd::Show { release_id } => {
            let mut st = conn.prepare(
                "SELECT label, original_filename, file_size, file_sha256, record_size, record_count, encrypted_size, status, manifest_hash
                 FROM release WHERE release_id=?1",
            )?;
            let row = st
                .query_row([release_id.as_str()], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, Option<String>>(8)?,
                    ))
                })
                .map_err(|_| anyhow!("release {release_id} not found"))?;
            println!("label: {:?}", row.0);
            println!("file:  {:?}", row.1);
            println!("size:  {} (encrypted {})", row.2, row.6);
            println!("sha256: {}", row.3);
            println!("records: {} x {}", row.5, row.4);
            println!("status: {}", row.7);
            println!("manifest: {}", row.8.unwrap_or_default());
        }
    }
    Ok(())
}

async fn catalog_cmd(cmd: CatalogCmd, data_dir: &PathBuf) -> Result<()> {
    let cfg = load_cfg(data_dir)?;
    let identity = load_identity(data_dir)?;
    match cmd {
        CatalogCmd::Snapshot => {
            // live transport (grammers/libsql) must open its session BEFORE
            // the rusqlite catalog initializes the shared sqlite3 symbols.
            let transport = transport_for(&cfg, &data_dir).await?;
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            pipeline::publish_snapshot(&identity, &data_dir.join("mediavault.db"), transport, &conn, CancellationToken::new()).await?;
            println!("snapshot published");
        }
        CatalogCmd::Status => {
            let conn = open_db(&data_dir.join("mediavault.db"))?;
            mv_store::migrate(&conn, "mediavault")?;
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM release WHERE status='active'", [], |r| r.get(0))
                .unwrap_or(0);
            let w: i64 = conn
                .query_row("SELECT COUNT(*) FROM release WHERE status='withdrawn'", [], |r| r.get(0))
                .unwrap_or(0);
            println!("active releases: {n}, withdrawn: {w}");
        }
    }
    Ok(())
}

fn config_cmd(cmd: ConfigCmd, data_dir: &PathBuf) -> Result<()> {
    match cmd {
        ConfigCmd::Show => {
            let mut cfg = load_cfg(data_dir)?;
            if !cfg.telegram.api_hash.is_empty() {
                cfg.telegram.api_hash = "<redacted>".into();
            }
            if !cfg.ai.api_key.is_empty() {
                cfg.ai.api_key = "<redacted>".into();
            }
            println!("{}", toml::to_string(&cfg).map_err(|e| anyhow!(e))?);
        }
        ConfigCmd::Set { key, value } => {
            // setting a known top-level dotted key
            let cfg_path = data_dir.join("config.toml");
            let mut cfg = load_cfg(data_dir)?;
            match key.as_str() {
                "general.data_dir" => cfg.general.data_dir = value.clone(),
                "telegram.api_id" => cfg.telegram.api_id = value.parse().map_err(|_| anyhow!("telegram.api_id: expected integer"))?,
                "telegram.api_hash" => cfg.telegram.api_hash = value.clone(),
                "publish.record_size_mib" => cfg.publish.record_size_mib = value.parse().map_err(|_| anyhow!("expected integer"))?,
                "publish.object_target_bytes" => cfg.publish.object_target_bytes = value.parse().map_err(|_| anyhow!("expected integer"))?,
                "publish.distribution_policy" => cfg.publish.distribution_policy = value.clone(),
                "publish.replica_count" => cfg.publish.replica_count = value.parse().map_err(|_| anyhow!("expected integer"))?,
                "logging.level" => cfg.logging.level = value.clone(),
                other => return Err(anyhow!("unknown config key {other}")),
            }
            cfg.validate().map_err(|e| anyhow!(ConfigError).context(e))?;
            std::fs::write(&cfg_path, toml::to_string(&cfg).map_err(|e| anyhow!(e))?)?;
            println!("{key} = {value}");
        }
        ConfigCmd::Path => {
            println!("{}", data_dir.join("config.toml").display());
        }
    }
    Ok(())
}

async fn doctor(data_dir: &PathBuf) -> Result<()> {
    let cfg = load_cfg(data_dir)?;
    let conn = open_db(&data_dir.join("mediavault.db"))?;
    mv_store::migrate(&conn, "mediavault")?;
    println!("doctor:");
    // crypto KAT self-check
    let dek = [1u8; 32];
    let ctx = mv_crypto::ReleaseCtx::from_dek(&dek, [2u8; 12], [3u8; 16]);
    let w = mv_crypto::encrypt_record(&ctx, 0, b"probe")?;
    let ok = mv_crypto::decrypt_record(&ctx, 0, &w).is_ok();
    println!("  crypto KAT: {}", if ok { "ok" } else { "FAIL" });
    // FTS5 self-check (streambridge side; check the store builds here too)
    let mem = mv_store::open_in_memory()?;
    mv_store::migrate(&mem, "streambridge")?;
    println!("  FTS5: {}", if mv_store::fts_self_check(&mem)? { "ok" } else { "FAIL" });
    // channels
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM channel WHERE verified=1", [], |r| r.get(0)).unwrap_or(0);
    println!("  verified channels: {n}");
    // nostr fabric (v3.4)
    let nr = mv_store::nostr_relay_states(&conn).len();
    println!("  nostr relays tracked: {nr}");
    // disk space (data dir)
    let free = fs_free(&data_dir);
    println!("  disk free: {}", free.map(|b| format!("{b} bytes")).unwrap_or_else(|| "unknown".into()));
    // telegram
    println!(
        "  telegram: {}",
        if cfg.telegram.api_id != 0 { "configured" } else { "not configured" }
    );
    Ok(())
}

fn fs_free(path: &PathBuf) -> Option<u64> {
    // best-effort via statvfs on unix
    #[cfg(unix)]
    {
        use std::ffi::CString;
        let c = CString::new(path.to_str()?).ok()?;
        let st = unsafe {
            let mut st: libc_stat = std::mem::zeroed();
            if statvfs(c.as_ptr(), &mut st) == 0 {
                st
            } else {
                return None;
            }
        };
        Some(st.f_bavail as u64 * st.f_bsize as u64)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
#[allow(non_camel_case_types)]
type libc_stat = nix_like_statvfs;

#[cfg(unix)]
#[repr(C)]
#[allow(non_camel_case_types)]
struct nix_like_statvfs {
    f_bsize: u64,
    f_frsize: u64,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_favail: u64,
    f_fsid: u64,
    f_flag: u64,
    f_namemax: u64,
    _spare: [u64; 4],
}

#[cfg(unix)]
extern "C" {
    #[link_name = "statvfs64"]
    fn statvfs(path: *const std::os::raw::c_char, buf: &mut nix_like_statvfs) -> i32;
}

/// Transport construction. The mock transport is a TEST double (SRD §9.7) and
/// is never used by the CLI binary; live transport requires api_id/api_hash
/// and the `live-telegram` feature.
#[cfg(not(feature = "live-telegram"))]
async fn transport_for(
    _cfg: &Config,
    _data_dir: &Path,
) -> Result<std::sync::Arc<dyn mv_telegram::TelegramTransport>> {
    Err(anyhow!(NetErr).context(
        "live Telegram transport requires --features live-telegram, api_id/api_hash and an interactive login (docs/OPERATIONS.md); automated tests use the mock transport",
    ))
}

#[cfg(feature = "live-telegram")]
async fn transport_for(
    cfg: &Config,
    data_dir: &Path,
) -> Result<std::sync::Arc<dyn mv_telegram::TelegramTransport>> {
    let mut t = live_transport(cfg, data_dir).await?;
    let auth = t.is_authorized().await.map_err(|e| anyhow!("{e}"))?;
    if !auth {
        return Err(anyhow!(
            "telegram session not authorized — run `telegram login` first"
        ));
    }
    Ok(std::sync::Arc::new(t))
}
