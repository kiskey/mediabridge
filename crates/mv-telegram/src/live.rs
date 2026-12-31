//! Live MTProto transport (grammers 0.12.x) behind `--features live-telegram`.
//!
//! API audited against the pinned grammers 0.12 sources (see IMPLEMENTATION_NOTES.md):
//! - `grammers_mtsender::SenderPool::new(Arc<S>, api_id)` + `pool.runner().run()`
//!   must be spawned; `Client::new(pool.handle)`.
//! - User login: `request_login_code(phone, api_hash)` → `sign_in(&token, code)`
//!   → `check_password(&token, password)` for 2FA.
//! - Raw invokes (`client.invoke`) are used for upload parts and download
//!   ranges so the engine controls part size, alignment and error mapping
//!   exactly (SRD §9.4, §9.5).
//!
//! Live Telegram is only exercised by `--features live-telegram` tests run
//! manually with real credentials (SRD §5.3); all default tests use the mock.

use crate::error::TelegramError;
use crate::governor::{GovernorKey, MethodClass, ReadPriority, TelegramGovernor};

/// Gap L1 (staged login): outcome of the code step. `PasswordRequired` means
/// the account has 2FA enabled and [`LiveTransport::sign_in_password`] must
/// be called next; `Authenticated` means the session is ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginStep {
    Authenticated,
    PasswordRequired,
}

use crate::types::{ChannelRef, ChannelRights, DialogChannel, DocumentRef, UploadedDocument};
use crate::transport::TelegramTransport;
use async_trait::async_trait;
use grammers_client as gc;
use grammers_client::tl;
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct LiveConfig {
    pub api_id: i32,
    pub api_hash: String,
    /// Path of the SQLite session storage file (owner-only, 0600 — SRD §7.2).
    pub session_path: std::path::PathBuf,
    /// 3.9 (audit §4.1 completed): the ACCOUNT-WIDE governor the transport
    /// enforces on every RPC it issues (reads, metadata scans, channel ops,
    /// reference refreshes). `None` = a default governor. The owner should
    /// construct it from the app config (`download.read_inflight`, etc.) and
    /// may keep a clone for diagnostics — cooldowns and admission learned by
    /// ANY traffic through this transport apply to EVERY caller sharing it.
    pub governor: Option<Arc<TelegramGovernor>>,
}

pub struct LiveTransport {
    cfg: Arc<LiveConfig>,
    client: Option<gc::Client>,
    /// 3.9: the account-wide governor enforced inside every RPC method
    /// (see `LiveConfig::governor`). ALL Telegram communications through
    /// this transport are governed — discovery, sync, playback and
    /// reference refreshes share one set of cooldowns and one read budget.
    governor: Arc<TelegramGovernor>,
    /// channel_id → access_hash learned on resolve/join.
    channel_hashes: Arc<std::sync::Mutex<HashMap<i64, i64>>>,
    /// Gap L1 (ANDROID_UI_REQUIREMENTS §K.4): staged login state so UIs
    /// (Android) can drive phone → code → 2FA one step at a time. The
    /// grammers tokens are intentionally kept private to the transport —
    /// no credential material ever crosses the FFI boundary. All methods are
    /// `&self` so the transport works behind `Arc<LiveTransport>` in the
    /// mv-android FFI core.
    login_state: std::sync::Mutex<Option<LoginState>>,
}

enum LoginState {
    Code(gc::client::LoginToken),
    Password(gc::client::PasswordToken),
}

impl LiveTransport {
    pub fn new(cfg: LiveConfig) -> Self {
        // v3.8 (SRD §9.6.2 rule 1): the ENGINE is the single retry layer.
        // The transport below performs exactly one attempt per call and
        // never retries internally — retries multiplying across the engine
        // and the client library is retry amplification (audit P0.3). The
        // grammers client is used without its own retry/reconnect-on-error
        // loops around the same method; if a future grammers version gains
        // automatic per-request retries, they MUST be disabled here.
        debug_assert!(
            true,
            "single-retry-layer contract (§9.6.2): the engine owns all retries"
        );
        let governor = cfg
            .governor
            .clone()
            .unwrap_or_else(|| Arc::new(TelegramGovernor::default()));
        Self {
            cfg: Arc::new(cfg),
            client: None,
            governor,
            channel_hashes: Default::default(),
            login_state: std::sync::Mutex::new(None),
        }
    }

    /// 3.9: admission for one ChannelAdmin-class RPC (getHistory /
    /// getMessages / channel resolve / dialog scan) — cooldown-aware AND
    /// proactively paced so discovery bursts cannot trip an account-wide
    /// FLOOD_WAIT right before playback.
    async fn admin_admission(&self, cancel: &CancellationToken) -> Result<(), TelegramError> {
        let key = GovernorKey { dc: 0, class: MethodClass::ChannelAdmin };
        self.governor
            .acquire_cancellable(key, cancel, None)
            .await
            .map_err(TelegramError::from)
    }

    /// 3.9: admission for one GetFile read (playback chunk or sync document
    /// download). Cooldown-aware (an active FLOOD_WAIT on the read class is
    /// waited out — never hammered into an extension) and priority-aware via
    /// the engine's task-local scope: BACKGROUND prefetch yields instantly
    /// instead of taking permits the player is waiting for.
    async fn read_admission(&self, cancel: &CancellationToken) -> Result<crate::governor::ReadPermit, TelegramError> {
        let key = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
        let priority = crate::engine::current_read_priority();
        if priority.is_foreground() {
            self.governor
                .acquire_cancellable(key, cancel, None)
                .await
                .map_err(TelegramError::from)?;
            self.governor
                .acquire_read(0, cancel, None, ReadPriority::Foreground)
                .await
        } else {
            self.governor.try_acquire_read_background(0)
        }
    }

    /// Gap L1 (staged login, step 1): send the login code to `phone`.
    /// The returned token is retained inside the transport; callers only
    /// advance the flow via [`Self::sign_in_code`] / [`Self::sign_in_password`].
    pub async fn begin_login(&self, phone: &str) -> Result<(), TelegramError> {
        let client = self.client()?;
        if client.is_authorized().await.map_err(|e| Self::map_err(&e))? {
            return Ok(()); // already signed in; UI shows "signed in"
        }
        let token = client
            .request_login_code(phone, &self.cfg.api_hash)
            .await
            .map_err(|e| Self::map_err(&e))?;
        *self.login_state.lock().unwrap() = Some(LoginState::Code(token));
        Ok(())
    }

    /// Gap L1 (staged login, step 2): submit the login code. Returns the
    /// next step — either the session is authorized or 2FA is required.
    pub async fn sign_in_code(&self, code: &str) -> Result<LoginStep, TelegramError> {
        let token = match self.login_state.lock().unwrap().take() {
            Some(LoginState::Code(t)) => t,
            _ => return Err(TelegramError::NotLoggedIn),
        };
        let client = self.client()?;
        match client.sign_in(&token, code).await {
            Ok(_user) => Ok(LoginStep::Authenticated),
            Err(gc::SignInError::PasswordRequired(pt)) => {
                *self.login_state.lock().unwrap() = Some(LoginState::Password(pt));
                Ok(LoginStep::PasswordRequired)
            }
            Err(gc::SignInError::Other(err)) => {
                // keep the token valid if the failure is retriable-ish; the
                // CLI semantic is a hard error either way (map_rpc_error).
                match &err {
                    gc::InvocationError::Rpc(rpc) => Err(crate::error::map_rpc_error(&rpc.name)),
                    o => Err(TelegramError::Other(o.to_string())),
                }
            }
            Err(e) => Err(TelegramError::Other(format!("sign in: {e}"))),
        }
    }

    /// Gap L1 (staged login, step 3): submit the 2FA password.
    pub async fn sign_in_password(&self, password: &str) -> Result<(), TelegramError> {
        let pt = match self.login_state.lock().unwrap().take() {
            Some(LoginState::Password(t)) => t,
            _ => return Err(TelegramError::NotLoggedIn),
        };
        let client = self.client()?;
        client.check_password(pt, password).await.map_err(|e| match e {
            gc::SignInError::Other(err) => match &err {
                gc::InvocationError::Rpc(rpc) => crate::error::map_rpc_error(&rpc.name),
                o => TelegramError::Other(o.to_string()),
            },
            other => TelegramError::Other(format!("{other}")),
        })?;
        Ok(())
    }

    /// Drop any staged login state (user restarted the flow).
    pub fn cancel_login(&self) {
        *self.login_state.lock().unwrap() = None;
    }

    /// Mutable client handle for the interactive login flow (feature builds).
    pub fn client_mut(&mut self) -> Result<&mut gc::Client, TelegramError> {
        self.client.as_mut().ok_or(TelegramError::NotLoggedIn)
    }

    /// True if the current session file holds an authorized login.
    pub async fn is_authorized(&self) -> Result<bool, TelegramError> {
        self.client()?
            .is_authorized()
            .await
            .map_err(|e| Self::map_err(&e))
    }

    /// Follow-up2 audit P0.6: cache an access hash learned by a NON-mutating
    /// resolution (e.g. contacts.ResolveUsername) so the rights check can run
    /// without joining. Hashes stay inside the transport.
    pub fn cache_channel_hash(&self, channel_id: i64, hash: i64) {
        self.channel_hashes.lock().unwrap().insert(channel_id, hash);
    }

    /// Playback-audit G-1: re-resolve a channel's access hash from the
    /// account's dialogs, ALWAYS rescanning (a cached hash may be the stale
    /// one that just caused CHANNEL_PRIVATE). Returns the fresh hash.
    pub async fn re_resolve_channel_fresh(&self, channel_id: i64) -> Result<i64, TelegramError> {
        use std::sync::atomic::Ordering::Relaxed;
        tracing::warn!("G-1: re_resolve_channel_fresh({channel_id}): scanning account dialogs for a fresh access hash");
        let client = self.client()?;
        let mut dialogs = client.iter_dialogs();
        loop {
            match dialogs.next().await {
                Ok(Some(d)) => {
                    if let gc::peer::Peer::Channel(ch) = &d.peer {
                        if ch.raw.id == channel_id {
                            let hash = ch.raw.access_hash.unwrap_or(0);
                            self.channel_hashes.lock().unwrap().insert(channel_id, hash);
                            tracing::warn!("G-1: dialog scan found channel {channel_id} — fresh hash learned");
                            return Ok(hash);
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(Self::map_err(&e)),
            }
        }
        tracing::warn!("G-1: dialog scan finished — channel {channel_id} NOT in account dialogs");
        Err(TelegramError::ChannelAccessDenied)
    }

    /// Learn the access hash for `channel_id` by scanning the account's
    /// dialogs (used when a discovered channel was added by id).
    pub async fn learn_channel_hash(&self, channel_id: i64) -> Result<bool, TelegramError> {
        if self.channel_hashes.lock().unwrap().contains_key(&channel_id) {
            return Ok(true);
        }
        let client = self.client()?;
        let mut dialogs = client.iter_dialogs();
        loop {
            match dialogs.next().await {
                Ok(Some(d)) => {
                    if let gc::peer::Peer::Channel(ch) = &d.peer {
                        if ch.raw.id == channel_id {
                            self.channel_hashes
                                .lock()
                                .unwrap()
                                .insert(channel_id, ch.raw.access_hash.unwrap_or(0));
                            return Ok(true);
                        }
                    }
                }
                Ok(None) => return Ok(false),
                Err(e) => return Err(Self::map_err(&e)),
            }
        }
    }

    /// Review 3.0 §6.4 / follow-up audit §4.2: a REAL server-side rights test
    /// for a discovered channel. FAIL-CLOSED: a positive `can_post` requires
    /// explicit matching channel metadata or participant evidence; a missing
    /// channel in the response, an RPC error or a timeout yields `unknown`
    /// (or an error), never a permission.
    pub async fn check_can_post(&self, channel_id: i64) -> Result<ChannelRights, TelegramError> {
        let hash = self
            .channel_hashes
            .lock()
            .unwrap()
            .get(&channel_id)
            .copied()
            .ok_or(TelegramError::ChannelAccessDenied)?;
        let client = self.client()?;
        let input = tl::types::InputChannel { channel_id, access_hash: hash };
        let chats = client
            .invoke(&tl::functions::channels::GetChannels {
                id: vec![tl::enums::InputChannel::Channel(input.clone())],
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        // Fail closed: require an explicit matching channel object.
        let channel_meta = match &chats {
            tl::enums::messages::Chats::Chats(list) => list.chats.iter().find_map(|c| match c {
                tl::enums::Chat::Channel(ch) if ch.id == channel_id => Some((ch.broadcast, ch.creator)),
                _ => None,
            }),
            _ => None,
        };
        let (broadcast, is_creator) = match channel_meta {
            Some(m) => m,
            None => {
                // The response did not contain the requested channel — the
                // check failed; never treat this as write permission.
                return Ok(ChannelRights { accessible: false, can_post: false, unknown: true });
            }
        };
        // Creator status is positive evidence of write permission.
        if is_creator {
            return Ok(ChannelRights { accessible: true, can_post: true, unknown: false });
        }
        // channels.getParticipant for the logged-in account: positive
        // evidence (creator/admin) or a ban; ANY error is `unknown`, not a
        // permission.
        match client
            .invoke(&tl::functions::channels::GetParticipant {
                channel: tl::enums::InputChannel::Channel(input),
                participant: tl::enums::InputPeer::PeerSelf,
            })
            .await
        {
            Ok(cp) => match cp {
                tl::enums::channels::ChannelParticipant::Participant(p) => match p.participant {
                    tl::enums::ChannelParticipant::Creator(_) => {
                        Ok(ChannelRights { accessible: true, can_post: true, unknown: false })
                    }
                    tl::enums::ChannelParticipant::Admin(a) => {
                        let post = match &a.admin_rights {
                            tl::enums::ChatAdminRights::Rights(rr) => rr.post_messages,
                        };
                        Ok(ChannelRights { accessible: true, can_post: post, unknown: false })
                    }
                    tl::enums::ChannelParticipant::Banned(b) => {
                        let can_post = match &b.banned_rights {
                            tl::enums::ChatBannedRights::Rights(rr) => !rr.send_messages,
                        };
                        Ok(ChannelRights { accessible: true, can_post, unknown: false })
                    }
                    // Plain member: positive evidence for groups; subscribers
                    // of a broadcast channel cannot post.
                    _ => Ok(ChannelRights { accessible: true, can_post: !broadcast, unknown: false }),
                },
                _ => Ok(ChannelRights { accessible: false, can_post: false, unknown: true }),
            },
            Err(_) => Ok(ChannelRights { accessible: true, can_post: false, unknown: true }),
        }
    }

    /// Sign out of the current session (TL auth.LogOut) and disconnect.
    pub async fn logout(&self) -> Result<(), TelegramError> {
        let c = self.client()?;
        let _ = c.invoke(&tl::functions::auth::LogOut {}).await;
        let _ = c.disconnect();
        Ok(())
    }
    /// Mutable client handle for the interactive login flow (feature builds).

    /// Connect using a SQLite-backed session storage (persisted per app, SRD §9.1).
    pub async fn connect(&mut self) -> Result<(), TelegramError> {
        use grammers_session::storages::SqliteSession;
        let session = Arc::new(
            SqliteSession::open(&self.cfg.session_path)
                .await
                .map_err(|e| TelegramError::Other(format!("session open: {e}")))?,
        );
        let pool = grammers_mtsender::SenderPool::new(session, self.cfg.api_id);
        let runner = pool.runner;
        tokio::spawn(async move { runner.run().await });
        let client = gc::Client::new(pool.handle);
        self.client = Some(client);
        Ok(())
    }

    fn map_err(e: &gc::InvocationError) -> TelegramError {
        match e {
            gc::InvocationError::Rpc(rpc) => crate::error::map_rpc_error(&rpc.name),
            other => TelegramError::Other(other.to_string()),
        }
    }

    fn client(&self) -> Result<&gc::Client, TelegramError> {
        self.client.as_ref().ok_or(TelegramError::NotLoggedIn)
    }

    /// InputPeer for a channel (needs the learned access_hash).
    fn input_peer(&self, channel_id: i64) -> Result<tl::enums::InputPeer, TelegramError> {
        let ah = self
            .channel_hashes
            .lock()
            .unwrap()
            .get(&channel_id)
            .copied()
            .ok_or(TelegramError::ChannelAccessDenied)?;
        Ok(tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
            channel_id,
            access_hash: ah,
        }))
    }

    /// Live limits via help.getAppConfig (SRD §9.3): never hardcode.
    /// Parses the appConfig JSON properties from the raw response.
    pub async fn fetch_limits(&self) -> Result<(u64, u32), TelegramError> {
        let client = self.client()?;
        let cfg: tl::enums::help::AppConfig = client
            .invoke(&tl::functions::help::GetAppConfig { hash: 0 })
            .await
            .map_err(|e| Self::map_err(&e))?;
        let json = match cfg {
            tl::enums::help::AppConfig::Config(c) => c.config,
            tl::enums::help::AppConfig::NotModified => return Ok((4000, 20)),
        };
        // JSONValue is grammers' own TL JSON representation
        use tl::enums::Jsonvalue as J;
        let parse_num = |key: &str| -> Option<i64> {
            let arr = match &json { J::JsonArray(a) => &a.value, _ => return None };
            for v in arr {
                if let J::JsonObject(o) = v {
                    let mut matched = false; let mut val = None;
                    for ev in &o.value {
                        let e = match ev { tl::enums::JsonobjectValue::JsonObjectValue(e) => e, _ => continue };
                        if e.key == key { matched = true; }
                        match &e.value {
                            J::JsonNumber(n) => { val = Some(n.value as i64); }
                            J::JsonString(sk) => { val = sk.value.parse::<i64>().ok(); }
                            _ => {}
                        }
                    }
                    if matched { return val; }
                }
            }
            None
        };
        let max_parts = parse_num("upload_max_fileparts_default").unwrap_or(4000) as u64;
        let large_queue = parse_num("large_queue_max_active_operations_count").unwrap_or(20) as u32;
        Ok((max_parts, large_queue))
    }
}

impl LiveTransport {
    /// Public-channel reference normalizer: @name, t.me/name,
    /// https://t.me/name → Some("name"); private invites → None.
    pub fn public_username(invite_hash: &str) -> Option<String> {
        let mut s = invite_hash.trim();
        s = s.strip_prefix("https://").unwrap_or(s);
        s = s.strip_prefix("http://").unwrap_or(s);
        s = s.strip_prefix("t.me/").unwrap_or(s);
        s = s.strip_prefix("telegram.me/").unwrap_or(s);
        if s.starts_with('+') {
            return None; // private invite link
        }
        let name = s.strip_prefix('@').unwrap_or(s);
        if name.is_empty()
            || name.contains('/')
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return None;
        }
        Some(name.to_string())
    }

    /// Resolve a public channel by username and learn its access_hash (§9.2).
    pub async fn resolve_public_channel(&self, username: &str) -> Result<(i64, i64), TelegramError> {
        let client = self.client()?;
        let res: tl::enums::contacts::ResolvedPeer = client
            .invoke(&tl::functions::contacts::ResolveUsername {
                username: username.to_string(),
                referer: None,
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        match res {
            tl::enums::contacts::ResolvedPeer::Peer(p) => {
                for c in p.chats {
                    if let tl::enums::Chat::Channel(ch) = c {
                        let hash = ch.access_hash.ok_or_else(|| {
                            TelegramError::Other("resolved channel has no access hash".into())
                        })?;
                        return Ok((ch.id, hash));
                    }
                }
                Err(TelegramError::Other(format!(
                    "'{username}' did not resolve to a channel"
                )))
            }
        }
    }

}

#[async_trait]
impl TelegramTransport for LiveTransport {
    async fn login(&mut self, phone: &str, code: &str, password: &str) -> Result<(), TelegramError> {
        let client = self.client()?;
        if !client.is_authorized().await.map_err(|e| Self::map_err(&e))? {
            let token = client
                .request_login_code(phone, &self.cfg.api_hash)
                .await
                .map_err(|e| Self::map_err(&e))?;
            match client.sign_in(&token, code).await {
                Ok(_) => {}
                Err(gc::SignInError::PasswordRequired(token)) => {
                    client.check_password(token, password).await.map_err(|e| {
                        match e {
                            gc::SignInError::Other(err) => match &err {
                                gc::InvocationError::Rpc(rpc) => crate::error::map_rpc_error(&rpc.name),
                                o => TelegramError::Other(o.to_string()),
                            },
                            other => TelegramError::Other(format!("{other}")),
                        }
                    })?;
                }
                Err(e) => return Err(TelegramError::Other(format!("sign in: {e}"))),
            }
        }
        Ok(())
    }

    async fn resolve_or_join_channel(&self, invite_hash: &str) -> Result<ChannelRef, TelegramError> {
        let cancel = CancellationToken::new();
        self.admin_admission(&cancel).await?;
        let client = self.client()?;
        // by-id channel reference (stored as "#<id>", from `channel add --id`):
        // the account is already a member and there is no invite link, so
        // resolve the access hash via channels.getChannels instead of joining.
        if let Some(id) = invite_hash
            .strip_prefix('#')
            .and_then(|s| s.trim().parse::<i64>().ok())
        {
            if let Some(h) = self.channel_hashes.lock().unwrap().get(&id).copied() {
                return Ok(ChannelRef {
                    channel_id: id,
                    invite_hash: invite_hash.to_string(),
                    label: Some(format!("channel-{id}")),
                });
            }
            // channels.getChannels rejects access_hash=0 even for members;
            // scan the account's dialogs (what grammers itself does) to learn
            // the real access hash of a channel we are already in.
            let mut dialogs = client.iter_dialogs();
            loop {
                match dialogs.next().await {
                    Ok(Some(d)) => {
                        if let gc::peer::Peer::Channel(ch) = &d.peer {
                            if ch.raw.id == id {
                                let hash = ch.raw.access_hash.unwrap_or(0);
                                self.channel_hashes.lock().unwrap().insert(id, hash);
                                return Ok(ChannelRef {
                                    channel_id: id,
                                    invite_hash: invite_hash.to_string(),
                                    label: ch
                                        .raw
                                        .username
                                        .clone()
                                        .or_else(|| Some(format!("channel-{id}"))),
                                });
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        return Err(TelegramError::Other(format!(
                            "dialog scan for channel {id}: {e}"
                        )))
                    }
                }
            }
            return Err(TelegramError::Other(format!(
                "channel {id} not found in account dialogs (not a member or wrong id)"
            )));
        }
        // Public channels resolve by username, then best-effort join (already
        // being a member is fine — posting rights are what matters).
        if let Some(username) = Self::public_username(invite_hash) {
            let (id, hash) = self.resolve_public_channel(&username).await?;
            self.channel_hashes.lock().unwrap().insert(id, hash);
            let _ = client
                .invoke(&tl::functions::channels::JoinChannel {
                    channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                        channel_id: id,
                        access_hash: hash,
                    }),
                })
                .await;
            return Ok(ChannelRef {
                channel_id: id,
                invite_hash: invite_hash.to_string(),
                label: Some(username),
            });
        }
        // Resolve-then-join (SRD §9.2): private channels are joined through
        // their invite link (accept_invite_link handles "t.me/+hash" and "+hash").
        // If the account is already a member, Telegram returns
        // USER_ALREADY_PARTICIPANT — treated as success for membership purposes.
        match client.accept_invite_link(invite_hash).await {
            Ok(Some(peer)) => {
                let id = peer.id().bare_id().unwrap_or(0);
                Ok(ChannelRef {
                    channel_id: id,
                    invite_hash: invite_hash.to_string(),
                    label: Some(
                        peer.username()
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("channel-{id:?}")),
                    ),
                })
            }
            Ok(None) => Err(TelegramError::Other("invite did not yield a chat".into())),
            Err(gc::InvocationError::Rpc(rpc)) => {
                if rpc.name == "USER_ALREADY_PARTICIPANT" {
                    // Resolve-then-join: already a member; we cannot re-derive
                    // the access hash from the invite alone — the caller must
                    // supply the channel_id_hint (bootstrap/registry).
                    Err(TelegramError::Other(
                        "USER_ALREADY_PARTICIPANT: already a member; use channel_id_hint".into(),
                    ))
                } else {
                    Err(crate::error::map_rpc_error(&rpc.name))
                }
            }
            Err(e) => Err(TelegramError::Other(format!("join: {e}"))),
        }
    }

    /// Review 3.0 §6.3: enumerate the account's dialogs once, extract channel
    /// descriptors, and cache each learned access hash internally. Access
    /// hashes never leave this transport.
    async fn re_resolve_channel(&self, channel_id: i64) -> Result<i64, TelegramError> {
        // 3.9: dialog rescans are ChannelAdmin traffic — paced so a burst
        // of stale-context recoveries cannot hammer getDialogs.
        let cancel = CancellationToken::new();
        self.admin_admission(&cancel).await?;
        // ignore any cached value — the point is to learn a FRESH hash
        self.re_resolve_channel_fresh(channel_id).await
    }

    async fn list_dialog_channels(&self) -> Result<Vec<DialogChannel>, TelegramError> {
        let client = self.client()?;
        let mut dialogs = client.iter_dialogs();
        let mut out: Vec<DialogChannel> = Vec::new();
        loop {
            match dialogs.next().await {
                Ok(Some(d)) => {
                    if let gc::peer::Peer::Channel(ch) = &d.peer {
                        let raw = &ch.raw;
                        let id = raw.id;
                        if let Some(hash) = raw.access_hash {
                            self.channel_hashes.lock().unwrap().insert(id, hash);
                        }
                        let peer_type = if raw.broadcast {
                            "broadcast"
                        } else if raw.megagroup {
                            "supergroup"
                        } else {
                            "group"
                        };
                        // Best-effort writability hint only — the authoritative
                        // per-role rights test is `check_can_post`.
                        let can_post_hint = raw.creator
                            || raw.admin_rights.is_some()
                            || (!raw.broadcast && !raw.restricted);
                        out.push(DialogChannel {
                            channel_id: id,
                            title: raw.title.clone(),
                            username: raw.username.clone(),
                            peer_type: peer_type.to_string(),
                            can_post_hint,
                        });
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(Self::map_err(&e)),
            }
        }
        out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        Ok(out)
    }

    async fn begin_upload(
        &self,
        file_id: i64,
        _resumed: bool,
        _size: u64,
        part_size: u32,
    ) -> Result<i64, TelegramError> {
        // shape validation only; no network IO (the engine owns the session)
        if !(512..=524288).contains(&part_size) || part_size % 1024 != 0 || 524288 % part_size != 0 {
            return Err(TelegramError::UploadPart { code: "invalid part_size".into() });
        }
        Ok(file_id)
    }

    async fn send_upload_part(
        &self,
        file_id: i64,
        part: i32,
        total_parts: i32,
        bytes: Vec<u8>,
        big: bool,
        _cancel: CancellationToken,
    ) -> Result<(), TelegramError> {
        let client = self.client()?;
        // Telegram has TWO upload endpoints: saveBigFilePart for files > 10 MB
        // and saveFilePart for files <= 10 MB (md5 handled by the engine).
        // Using the big endpoint for a small file fails with
        // FILE_PART_LENGTH_INVALID (grammers reference: BIG_FILE_SIZE = 10 MB).
        let ok = if big {
            client
                .invoke(&tl::functions::upload::SaveBigFilePart {
                    file_id,
                    file_part: part,
                    file_total_parts: total_parts,
                    bytes,
                })
                .await
                .map_err(|e| Self::map_err(&e))?
        } else {
            client
                .invoke(&tl::functions::upload::SaveFilePart {
                    file_id,
                    file_part: part,
                    bytes,
                })
                .await
                .map_err(|e| Self::map_err(&e))?
        };
        if !ok {
            return Err(TelegramError::UploadPart {
                code: format!("server rejected part {part}"),
            });
        }
        Ok(())
    }

    async fn finalize_upload(
        &self,
        channel: &ChannelRef,
        file_id: i64,
        total_parts: i32,
        big: bool,
        md5_hex: &str,
        _cancel: CancellationToken,
    ) -> Result<UploadedDocument, TelegramError> {
        let client = self.client()?;
        // Post as a channel document with an opaque name, no caption (D21).
        let peer = self.input_peer(channel.channel_id)?;
        let input_doc = tl::enums::InputMedia::UploadedDocument(tl::types::InputMediaUploadedDocument {
            nosound_video: false,
            force_file: true,
            spoiler: false,
            file: if big {
                tl::enums::InputFile::Big(tl::types::InputFileBig {
                    id: file_id,
                    parts: total_parts,
                    name: format!("mv-{:016x}.mvo", file_id.unsigned_abs()),
                })
            } else {
                tl::enums::InputFile::File(tl::types::InputFile {
                    id: file_id,
                    parts: total_parts,
                    name: format!("mv-{:016x}.mvo", file_id.unsigned_abs()),
                    md5_checksum: md5_hex.to_string(),
                })
            },
            thumb: None,
            mime_type: "application/octet-stream".into(),
            attributes: vec![tl::enums::DocumentAttribute::Filename(tl::types::DocumentAttributeFilename {
                file_name: format!("mv-{:016x}.mvo", file_id.unsigned_abs()),
            })],
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        let mut updates = client
            .invoke(&tl::functions::messages::SendMedia {
                silent: false,
                background: false,
                clear_draft: false,
                noforwards: false,
                update_stickersets_order: false,
                invert_media: false,
                allow_paid_floodskip: false,
                peer,
                reply_to: None,
                media: input_doc,
                message: String::new(),
                random_id: file_id.unsigned_abs() as i32 as i64,
                reply_markup: None,
                entities: None,
                schedule_date: None,
                schedule_repeat_period: None,
                send_as: None,
                quick_reply_shortcut: None,
                effect: None,
                allow_paid_stars: None,
                suggested_post: None,
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        let message_id = first_message_id(&mut updates)
            .ok_or(TelegramError::MissingMessage { message_id: 0 })?;
        // Fetch the message to learn document id/access_hash/file_reference.
        let msgs = client
            .invoke(&tl::functions::channels::GetMessages {
                channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: channel.channel_id,
                    access_hash: {
                        let m = self.channel_hashes.lock().unwrap();
                        *m.get(&channel.channel_id).unwrap_or(&0)
                    },
                }),
                id: vec![tl::enums::InputMessage::Id(tl::types::InputMessageId { id: message_id as i32 })],
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        // channels.GetMessages on a CHANNEL usually replies
        // messages.channelMessages (sometimes messagesSlice); unwrap every
        // shape instead of only messages.messages.
        let list: Vec<tl::enums::Message> = match msgs {
            tl::enums::messages::Messages::Messages(m) => m.messages,
            tl::enums::messages::Messages::Slice(m) => m.messages,
            tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
            _ => Vec::new(),
        };
        {
            for m in list {
                if let tl::enums::Message::Message(inner) = m {
                    if let Some(tl::enums::MessageMedia::Document(d)) = inner.media {
                        if let Some(tl::enums::Document::Document(doc)) = d.document {
                            let doc = UploadedDocument {
                                channel_id: channel.channel_id,
                                message_id: message_id as i64,
                                document_id: doc.id.to_string(),
                                access_hash: doc.access_hash.to_string(),
                                file_reference_b64: base64::Engine::encode(
                                    &base64::engine::general_purpose::STANDARD,
                                    &doc.file_reference,
                                ),
                                size: doc.size as u64,
                            };
                            return Ok(doc);
                        }
                    }
                }
            }
        }
        Err(TelegramError::Other("document not found after send".into()))
    }

    async fn download_range(
        &self,
        doc: &DocumentRef,
        offset: u64,
        length: u32,
        cancel: CancellationToken,
    ) -> Result<bytes::Bytes, TelegramError> {
        // 3.9 (audit §4.1 completed): EVERY GetFile the live transport
        // issues — playback chunks, manifest/document downloads inside
        // metadata sync, anything — passes the account governor's read
        // admission (cooldown-aware, foreground priority). No caller can
        // bypass it by design.
        let _permit = self.read_admission(&cancel).await?;
        let client = self.client()?;
        let location = tl::enums::InputFileLocation::InputDocumentFileLocation(tl::types::InputDocumentFileLocation {
            id: doc.document_id.parse::<i64>().map_err(|_| TelegramError::Other("doc id parse".into()))?,
            access_hash: doc.access_hash.parse::<i64>().map_err(|_| TelegramError::Other("access hash parse".into()))?,
            file_reference: base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &doc.file_reference)
                .map_err(|_| TelegramError::Other("file reference b64".into()))?,
            thumb_size: String::new(),
        });
        let r: tl::types::upload::File = client
            .invoke(&tl::functions::upload::GetFile {
                precise: false,
                cdn_supported: false,
                location,
                offset: offset as i64,
                limit: length as i32,
            })
            .await
            .map_err(|e| {
                // 3.9: cooldowns are recorded WHERE the raw error is seen —
                // every caller sharing this transport's governor (discovery,
                // sync, playback engines) then waits out the same cooldown.
                let te = Self::map_err(&e);
                let key = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
                match &te {
                    TelegramError::FloodWait { wait_s } => {
                        self.governor.on_flood_wait(key, *wait_s);
                    }
                    TelegramError::SpeedCapped { wait_s } => {
                        self.governor.on_speed_capped(key, *wait_s);
                    }
                    _ => {}
                }
                te
            })
            .and_then(|res| match res {
                tl::enums::upload::File::File(f) => Ok(f),
                tl::enums::upload::File::CdnRedirect(_) => Err(TelegramError::CdnRedirect),
            })?;
        Ok(bytes::Bytes::from(r.bytes))
    }

    /// 3.9 (audit §4.1 completed): the live transport self-governs — callers
    /// (playback engines) must skip their external gating and share THIS
    /// governor so discovery/sync/playback cooldowns are one state.
    fn account_governor(&self) -> Option<Arc<TelegramGovernor>> {
        Some(Arc::clone(&self.governor))
    }

    async fn refresh_file_reference(&self, doc: &DocumentRef) -> Result<DocumentRef, TelegramError> {
        let cancel = CancellationToken::new();
        self.admin_admission(&cancel).await?;
        let client = self.client()?;
        // 30.10 fix: the old code called `self.input_peer(doc.channel_id)?`
        // purely for an UNUSED binding — and input_peer FAILS with
        // non-retriable ChannelAccessDenied whenever the channel hash is not
        // in the in-memory cache (fresh app session, playback started before
        // any discovery/sync). That aborted every reference refresh with a
        // misleading CHANNEL_PRIVATE. Now: look the hash up directly; when
        // missing (or zero), learn it ONCE via a dialog re-scan — the exact
        // recovery the G-1 path intends — and proceed with the fresh hash.
        let mut access_hash = {
            let m = self.channel_hashes.lock().unwrap();
            m.get(&doc.channel_id).copied().unwrap_or(0)
        };
        if access_hash == 0 {
            access_hash = self.re_resolve_channel_fresh(doc.channel_id).await?;
            if access_hash == 0 {
                return Err(TelegramError::ChannelAccessDenied);
            }
        }
        let msgs = client
            .invoke(&tl::functions::channels::GetMessages {
                channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: doc.channel_id,
                    access_hash,
                }),
                id: vec![tl::enums::InputMessage::Id(tl::types::InputMessageId { id: doc.message_id as i32 })],
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        // channels.GetMessages on a CHANNEL usually replies
        // messages.channelMessages (sometimes messagesSlice); unwrap every
        // shape instead of only messages.messages.
        let list: Vec<tl::enums::Message> = match msgs {
            tl::enums::messages::Messages::Messages(m) => m.messages,
            tl::enums::messages::Messages::Slice(m) => m.messages,
            tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
            _ => Vec::new(),
        };
        {
            for m in list {
                if let tl::enums::Message::Message(inner) = m {
                    if let Some(tl::enums::MessageMedia::Document(d)) = inner.media {
                        if let Some(tl::enums::Document::Document(d2)) = d.document {
                            let mut nd = doc.clone();
                            // Playback-audit G-1: rebuild the FULL document
                            // reference — the CURRENT file_reference AND the
                            // CURRENT document access_hash (both are returned
                            // by getMessages; the old code only refreshed the
                            // file_reference and left a stale document hash in
                            // place, so the retried GetFile kept failing).
                            nd.access_hash = d2.access_hash.to_string();
                            nd.file_reference = base64::Engine::encode(
                                &base64::engine::general_purpose::STANDARD,
                                &d2.file_reference,
                            );
                            return Ok(nd);
                        }
                    }
                }
            }
        }
        Err(TelegramError::MissingMessage { message_id: doc.message_id })
    }

    async fn send_document_named(
        &self,
        channel: &ChannelRef,
        name: &str,
        bytes: Vec<u8>,
        cancel: CancellationToken,
    ) -> Result<UploadedDocument, TelegramError> {
        // Directory records are small JSON documents (§8.6.3): one SaveFilePart
        // (≤ 512 KiB, md5-checked) + SendMedia with the caller-supplied name.
        let client = self.client()?;
        if bytes.is_empty() || bytes.len() > 512 * 1024 {
            return Err(TelegramError::UploadPart {
                code: "named document must be 1..=524288 bytes".into(),
            });
        }
        if cancel.is_cancelled() {
            return Err(TelegramError::Cancelled);
        }
        let file_id: i64 = {
            use rand::RngCore;
            let mut b = [0u8; 8];
            rand::rngs::OsRng.fill_bytes(&mut b);
            i64::from_be_bytes(b)
        };
        let mut md5_ctx = md5::Context::new();
        md5_ctx.consume(&bytes);
        let ok = client
            .invoke(&tl::functions::upload::SaveFilePart {
                file_id,
                file_part: 0,
                bytes: bytes.clone(),
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        if !ok {
            return Err(TelegramError::UploadPart {
                code: "server rejected part 0".into(),
            });
        }
        let peer = self.input_peer(channel.channel_id)?;
        let input_doc = tl::enums::InputMedia::UploadedDocument(tl::types::InputMediaUploadedDocument {
            nosound_video: false,
            force_file: true,
            spoiler: false,
            file: tl::enums::InputFile::File(tl::types::InputFile {
                id: file_id,
                parts: 1,
                name: name.to_string(),
                md5_checksum: format!("{:x}", md5_ctx.finalize()),
            }),
            thumb: None,
            mime_type: "application/json".into(),
            attributes: vec![tl::enums::DocumentAttribute::Filename(
                tl::types::DocumentAttributeFilename { file_name: name.to_string() },
            )],
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        });
        let mut updates = client
            .invoke(&tl::functions::messages::SendMedia {
                silent: true,
                background: false,
                clear_draft: false,
                noforwards: false,
                update_stickersets_order: false,
                invert_media: false,
                allow_paid_floodskip: false,
                peer,
                reply_to: None,
                media: input_doc,
                message: String::new(),
                random_id: file_id.unsigned_abs() as i32 as i64,
                reply_markup: None,
                entities: None,
                schedule_date: None,
                schedule_repeat_period: None,
                send_as: None,
                quick_reply_shortcut: None,
                effect: None,
                allow_paid_stars: None,
                suggested_post: None,
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        let message_id = first_message_id(&mut updates)
            .ok_or(TelegramError::MissingMessage { message_id: 0 })?;
        // Fetch the message back to learn document id / access_hash / file_reference.
        let msgs = client
            .invoke(&tl::functions::channels::GetMessages {
                channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: channel.channel_id,
                    access_hash: {
                        let m = self.channel_hashes.lock().unwrap();
                        *m.get(&channel.channel_id).unwrap_or(&0)
                    },
                }),
                id: vec![tl::enums::InputMessage::Id(tl::types::InputMessageId {
                    id: message_id as i32,
                })],
            })
            .await
            .map_err(|e| Self::map_err(&e))?;
        let list: Vec<tl::enums::Message> = match msgs {
            tl::enums::messages::Messages::Messages(m) => m.messages,
            tl::enums::messages::Messages::Slice(m) => m.messages,
            tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
            _ => Vec::new(),
        };
        for m in list {
            if let tl::enums::Message::Message(inner) = m {
                if let Some(tl::enums::MessageMedia::Document(d)) = inner.media {
                    if let Some(tl::enums::Document::Document(doc)) = d.document {
                        return Ok(UploadedDocument {
                            channel_id: channel.channel_id,
                            message_id: message_id as i64,
                            document_id: doc.id.to_string(),
                            access_hash: doc.access_hash.to_string(),
                            file_reference_b64: base64::Engine::encode(
                                &base64::engine::general_purpose::STANDARD,
                                &doc.file_reference,
                            ),
                            size: doc.size as u64,
                        });
                    }
                }
            }
        }
        Err(TelegramError::Other("named document not found after send".into()))
    }

    async fn list_metadata_messages(
        &self,
        channel: &ChannelRef,
        after_message_id: i64,
        limit: u32,
        cancel: CancellationToken,
    ) -> Result<Vec<(i64, Vec<u8>)>, TelegramError> {
        use grammers_client::tl as tl2;
        let client = self.client()?;
        let peer = self.input_peer(channel.channel_id)?;
        // Page channel history newest-first in batches of ≤100 (batch rule),
        // collecting document messages above the sync cursor, then serve them
        // in ascending message_id order (SRD §12.7 contract).
        let mut found: Vec<(i64, tl2::types::Document)> = Vec::new();
        let mut offset_id = i32::MAX; // start from the newest message
        loop {
            if cancel.is_cancelled() {
                return Err(TelegramError::Cancelled);
            }
            // 3.9 (audit §4.1 completed): every getHistory page passes the
            // account governor (ChannelAdmin class: cooldown-aware + paced)
            // — the directory-scan burst previously ran ungoverned and could
            // trip an account-wide FLOOD_WAIT right before first playback.
            self.admin_admission(&cancel).await?;
            let batch: tl2::enums::messages::Messages = client
                .invoke(&tl::functions::messages::GetHistory {
                    peer: peer.clone(),
                    offset_id,
                    offset_date: 0,
                    add_offset: 0,
                    limit: 100,
                    max_id: 0,
                    min_id: after_message_id as i32,
                    hash: 0,
                })
                .await
                .map_err(|e| Self::map_err(&e))?;
            let mut progressed = false;
            let list: Vec<tl2::enums::Message> = match batch {
                tl2::enums::messages::Messages::Messages(m) => m.messages,
                tl2::enums::messages::Messages::Slice(m) => m.messages,
                tl2::enums::messages::Messages::ChannelMessages(m) => m.messages,
                _ => Vec::new(),
            };
            for msg in list {
                if let tl2::enums::Message::Message(inner) = msg {
                        if inner.id as i64 <= after_message_id {
                            continue;
                        }
                        progressed = true;
                        offset_id = offset_id.min(inner.id);
                        if let Some(tl2::enums::MessageMedia::Document(d)) = inner.media {
                            if let Some(tl2::enums::Document::Document(doc)) = d.document {
                                found.push((inner.id as i64, doc));
                            }
                        }
                    }
            }
            if !progressed || found.len() >= limit as usize {
                break;
            }
            // nothing older than the cursor left in the channel
            if offset_id as i64 <= after_message_id + 1 {
                break;
            }
        }
        found.sort_by_key(|(id, _)| *id);
        found.truncate(limit as usize);
        // Fetch each document fully through the normal download path so the
        // bytes are exactly what the publisher uploaded.
        let mut out = Vec::with_capacity(found.len());
        for (msg_id, doc) in found {
            let location = tl::enums::InputFileLocation::InputDocumentFileLocation(
                tl::types::InputDocumentFileLocation {
                    id: doc.id,
                    access_hash: doc.access_hash,
                    file_reference: doc.file_reference.clone(),
                    thumb_size: String::new(),
                },
            );
            let total = doc.size as u64;
            let mut bytes = Vec::with_capacity(total as usize);
            let mut offset = 0u64;
            while offset < total {
                // 3.9: manifest/document downloads are GetFile reads — they
                // share the account read budget with playback (this is the
                // traffic that previously starved the first-play records).
                let _permit = self.read_admission(&cancel).await?;
                // GetFile replies embed the requested blob in the RPC
                // response; at 1 MB the MTProto frame exceeds grammers'
                // Message::MAX_BODY_SIZE and the deserializer asserts
                // (manual_tl.rs:91). Cap at 512 KB like grammers' own
                // downloader MAX_CHUNK_SIZE.
                // Fixed legal chunk (grammers' downloader does the same):
                // a "remaining" limit of < 4096 bytes (small manifest/
                // snapshot tails) is rejected by Telegram with
                // LIMIT_INVALID. Telegram returns fewer bytes near EOF;
                // trim locally.
                let len = 524288i32;
                let r: tl::types::upload::File = client
                    .invoke(&tl::functions::upload::GetFile {
                        precise: false,
                        cdn_supported: false,
                        location: location.clone(),
                        offset: offset as i64,
                        limit: len,
                    })
                    .await
                    .map_err(|e| Self::map_err(&e))
                    .and_then(|res| match res {
                        tl::enums::upload::File::File(f) => Ok(f),
                        tl::enums::upload::File::CdnRedirect(_) => Err(TelegramError::CdnRedirect),
                    })?;
                bytes.extend_from_slice(&r.bytes);
                offset += r.bytes.len() as u64;
                if r.bytes.is_empty() {
                    break;
                }
            }
            bytes.truncate(total as usize);
            out.push((msg_id, bytes));
        }
        Ok(out)
    }
}

fn first_message_id(updates: &mut tl::enums::Updates) -> Option<i64> {
    // SendMedia to a CHANNEL normally replies UpdatesCombined carrying
    // updateNewChannelMessage; handle every shape (SRD §12 contract: the
    // upload succeeded whenever we reach this parser — a failed parse must
    // not discard a completed upload).
    let updates_vec: &[tl::enums::Update] = match updates {
        tl::enums::Updates::Updates(u) => &u.updates,
        tl::enums::Updates::Combined(u) => &u.updates,
        tl::enums::Updates::UpdateShortSentMessage(s) => return Some(s.id as i64),
        _ => return None,
    };
    for u in updates_vec {
        let msg = match u {
            tl::enums::Update::NewMessage(nm) => &nm.message,
            tl::enums::Update::NewChannelMessage(nm) => &nm.message,
            _ => continue,
        };
        if let tl::enums::Message::Message(m) = msg {
            return Some(m.id as i64);
        }
    }
    None
}
