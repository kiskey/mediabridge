
//! Flood-wait and throttle governor (SRD §9.6; v3.6 §9.6.1 admission control).
//!
//! One governor per (DC, method class). Starts unthrottled; on FLOOD_WAIT_X
//! sets cooldown = X + jitter(0..5)s and halves the class rate for 60 s.
//! Nothing persists across restarts except diagnostics.
//!
//! v3.6 (review §2B "centralized flood-wait protection"): the governor now
//! also owns ADMISSION CONTROL for upload traffic — a global in-flight part
//! budget plus a per-channel budget. Parallel part workers MUST hold one
//! permit of each for every in-flight `upload.save*FilePart` call, so the
//! combined traffic of every file, replica and channel stays bounded no
//! matter how many workers exist. A FLOOD_WAIT applies a shared cooldown to
//! the whole UploadWrite class (all workers pause), never per-worker
//! independent retries.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// Typed outcome when waiting for governor admission cannot complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GovernorWaitError {
    #[error("cancelled while waiting for telegram governor")]
    Cancelled,
    #[error("deadline exceeded while waiting for telegram governor")]
    DeadlineExceeded,
}

impl From<GovernorWaitError> for crate::error::TelegramError {
    fn from(err: GovernorWaitError) -> Self {
        match err {
            GovernorWaitError::Cancelled => crate::error::TelegramError::Cancelled,
            GovernorWaitError::DeadlineExceeded => crate::error::TelegramError::DeadlineExceeded,
        }
    }
}

/// Default global in-flight upload part budget (review §2B: the 4–8 figure is
/// per-file tuning; the account-wide budget must dominate it).
pub const DEFAULT_GLOBAL_UPLOAD_INFLIGHT: usize = 16;
/// Default per-channel in-flight upload part budget.
pub const DEFAULT_CHANNEL_UPLOAD_INFLIGHT: usize = 8;
/// 30.8 audit §4.1 (3.9): minimum spacing between ChannelAdmin-class RPCs
/// (getHistory pages, getMessages refreshes, channel resolves). Proactive
/// pacing so a directory scan + publisher sync cannot trip an account-wide
/// FLOOD_WAIT right before first playback. getHistory returns 100 messages
/// per call, so 350 ms costs milliseconds per batch and removes the burst.
pub const DEFAULT_ADMIN_MIN_INTERVAL_MS: u64 = 350;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MethodClass {
    UploadWrite,
    GetFileRead,
    ChannelAdmin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GovernorKey {
    pub dc: i32,
    pub class: MethodClass,
}

/// RAII account-wide GetFile read admission (30.8 audit §4.2). Releases both
/// the global and per-DC permits on drop.
pub struct ReadPermit {
    _global: OwnedSemaphorePermit,
    _dc: OwnedSemaphorePermit,
}

/// 30.8 audit §4.4 (patch 2.5, completed in 3.9): read priority. Active
/// playback/seek fetches are FOREGROUND; prefetch and integrity scans are
/// BACKGROUND. When a foreground acquire is blocked (waiting for permits or
/// a cooldown), background requests fail fast with `BackgroundYielded`
/// instead of competing for the same budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadPriority {
    Foreground,
    Background,
}

impl ReadPriority {
    pub fn is_foreground(self) -> bool {
        matches!(self, ReadPriority::Foreground)
    }
}

#[derive(Clone, Default)]
struct ClassState {
    cooldown_until: Option<Instant>,
    halved_until: Option<Instant>,
    flood_wait_count: u64,
    speed_capped_count: u64,
}



pub struct TelegramGovernor {
    states: Mutex<HashMap<GovernorKey, ClassState>>,
    /// v3.6 §9.6.1: account-wide in-flight upload-part budget.
    upload_global: std::sync::Arc<Semaphore>,
    /// v3.6 §9.6.1: per-channel in-flight upload-part budgets.
    upload_per_channel: Mutex<HashMap<i64, std::sync::Arc<Semaphore>>>,
    upload_per_channel_limit: usize,
    /// 30.8 audit §4.1/§4.2: account-wide in-flight GetFile READ budget.
    /// Cooldown sleeps alone cannot bound concurrent read traffic; every
    /// engine sharing this governor (all releases, prefetch, integrity
    /// scans) shares this semaphore, so aggregate GetFile concurrency has a
    /// hard ceiling.
    read_global: std::sync::Arc<Semaphore>,
    /// Optional per-DC read budgets (keyed by DC id; dc 0 = the
    /// pre-response "unknown DC" class used before a redirect is seen).
    read_per_dc: Mutex<HashMap<i32, std::sync::Arc<Semaphore>>>,
    read_inflight_limit: usize,
    /// 30.8 audit §4.4 (3.9): count of FOREGROUND read acquires currently
    /// BLOCKED (waiting for a permit or a cooldown). While > 0, background
    /// acquires fail fast — foreground playback always wins the budget.
    fg_waiting: std::sync::atomic::AtomicUsize,
    /// 30.8 audit §4.1 (3.9): proactive pacing for ChannelAdmin-class calls
    /// (getHistory / getMessages / dialog scans / channel resolves). The
    /// discovery+sync burst on these methods is what previously tripped an
    /// account-wide FLOOD_WAIT right before first playback.
    admin_min_interval: std::time::Duration,
    last_admin_call: Mutex<Option<Instant>>,
}

impl Default for TelegramGovernor {
    fn default() -> Self {
        Self::new()
    }
}

impl TelegramGovernor {
    pub fn new() -> Self {
        Self::with_admission(
            DEFAULT_GLOBAL_UPLOAD_INFLIGHT,
            DEFAULT_CHANNEL_UPLOAD_INFLIGHT,
        )
    }

    /// Construct with explicit upload admission budgets (v3.6 §9.6.1):
    /// `global_limit` in-flight parts across the whole account,
    /// `per_channel_limit` in-flight parts per channel.
    pub fn with_admission(global_limit: usize, per_channel_limit: usize) -> Self {
        Self::with_read_admission(
            global_limit,
            per_channel_limit,
            crate::engine::DEFAULT_GLOBAL_READ_INFLIGHT,
        )
    }

    /// 30.8 audit §4.2: full constructor with an explicit account-wide
    /// GetFile read in-flight budget on top of the upload budgets.
    pub fn with_read_admission(
        global_limit: usize,
        per_channel_limit: usize,
        read_inflight: usize,
    ) -> Self {
        Self {
            states: Mutex::new(HashMap::new()),
            upload_global: std::sync::Arc::new(Semaphore::new(global_limit.max(1))),
            upload_per_channel: Mutex::new(HashMap::new()),
            upload_per_channel_limit: per_channel_limit.max(1),
            read_global: std::sync::Arc::new(Semaphore::new(read_inflight.max(1))),
            read_per_dc: Mutex::new(HashMap::new()),
            read_inflight_limit: read_inflight.max(1),
            fg_waiting: std::sync::atomic::AtomicUsize::new(0),
            admin_min_interval: Duration::from_millis(DEFAULT_ADMIN_MIN_INTERVAL_MS),
            last_admin_call: Mutex::new(None),
        }
    }

    /// Number of foreground read acquires currently blocked (diagnostics).
    pub fn foreground_waiting(&self) -> usize {
        self.fg_waiting.load(std::sync::atomic::Ordering::Acquire)
    }

    /// 30.8 audit §4.2: acquire an account-wide GetFile read permit for DC
    /// `dc` (0 = unknown/pre-response class). Cancellable and
    /// deadline-aware. Hold for exactly one in-flight `upload.GetFile`
    /// request. The account-wide `read_global` semaphore dominates; the
    /// per-DC semaphore subdivides it for DC fairness.
    ///
    /// 3.9 (audit §4.4 / patch 2.5): FOREGROUND acquires register in
    /// `fg_waiting` while blocked, so concurrent BACKGROUND acquires see
    /// them and yield (`try_acquire_read_background`) instead of competing
    /// with an actively waiting player request.
    pub async fn acquire_read_cancellable(
        &self,
        dc: i32,
        cancel: &CancellationToken,
        deadline: Option<Instant>,
    ) -> Result<ReadPermit, crate::error::TelegramError> {
        self.acquire_read(dc, cancel, deadline, ReadPriority::Foreground)
            .await
    }

    /// Priority-aware read admission (see `ReadPriority`).
    pub async fn acquire_read(
        &self,
        dc: i32,
        cancel: &CancellationToken,
        deadline: Option<Instant>,
        priority: ReadPriority,
    ) -> Result<ReadPermit, crate::error::TelegramError> {
        let per_dc = {
            let mut m = self.read_per_dc.lock().unwrap();
            std::sync::Arc::clone(
                m.entry(dc)
                    .or_insert_with(|| std::sync::Arc::new(Semaphore::new(self.read_inflight_limit))),
            )
        };
        // Fast path: a permit is available right now — no priority bookkeeping.
        if let Some(permit) = self.try_take_read(&self.read_global, &per_dc) {
            return Ok(permit);
        }
        // Blocked. Foreground registers as waiting (background yields to it);
        // background waits too but does not register.
        let registered = priority.is_foreground();
        if registered {
            self.fg_waiting.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        let out = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                Err(crate::error::TelegramError::Cancelled)
            }
            r = async {
                let g = self
                    .read_global
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("governor read semaphore closed");
                let c = per_dc
                    .acquire_owned()
                    .await
                    .expect("governor per-dc read semaphore closed");
                ReadPermit { _global: g, _dc: c }
            } => Ok(r),
            _ = async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                Err(crate::error::TelegramError::DeadlineExceeded)
            }
        };
        if registered {
            self.fg_waiting.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
        out
    }

    fn try_take_read(
        &self,
        global: &std::sync::Arc<Semaphore>,
        per_dc: &std::sync::Arc<Semaphore>,
    ) -> Option<ReadPermit> {
        // Owned permits (Arc-consuming try_acquire) so the ReadPermit is
        // self-contained; acquire both or none.
        let g = std::sync::Arc::clone(global).try_acquire_owned().ok()?;
        let c = match std::sync::Arc::clone(per_dc).try_acquire_owned() {
            Ok(c) => c,
            Err(_) => {
                drop(g);
                return None;
            }
        };
        Some(ReadPermit { _global: g, _dc: c })
    }

    /// 3.9 (audit §4.4 / patch 2.5): BACKGROUND read admission — NEVER waits.
    /// Returns `Err(TelegramError::BackgroundYielded)` immediately when a
    /// cooldown is active on the GetFileRead class, when any FOREGROUND
    /// acquire is currently blocked, or when no permit is free. Prefetch and
    /// integrity scans use this so they can never steal budget from (or
    /// queue ahead of) an actively waiting playback request.
    pub fn try_acquire_read_background(&self, dc: i32) -> Result<ReadPermit, crate::error::TelegramError> {
        // 1. a cooldown on the read class blocks everything — background
        //    must not even look at permits (it would consume the first ones
        //    freed when the cooldown ends, ahead of waiting foreground).
        let st = self.state(GovernorKey { dc, class: MethodClass::GetFileRead });
        if st.cooldown_until.map(|u| u > Instant::now()).unwrap_or(false) {
            return Err(crate::error::TelegramError::BackgroundYielded);
        }
        // 2. foreground is actively waiting for capacity — yield.
        if self.fg_waiting.load(std::sync::atomic::Ordering::Acquire) > 0 {
            return Err(crate::error::TelegramError::BackgroundYielded);
        }
        // 3. no free permit — yield (never queue).
        let per_dc = {
            let mut m = self.read_per_dc.lock().unwrap();
            std::sync::Arc::clone(
                m.entry(dc)
                    .or_insert_with(|| std::sync::Arc::new(Semaphore::new(self.read_inflight_limit))),
            )
        };
        self.try_take_read(&self.read_global, &per_dc)
            .ok_or(crate::error::TelegramError::BackgroundYielded)
    }

    fn state(&self, key: GovernorKey) -> ClassState {
        self.states.lock().unwrap().entry(key).or_default().clone()
    }

    /// v3.6 §9.6.1: acquire BOTH the global and the per-channel upload
    /// in-flight permits. Hold them for exactly one in-flight part send.
    /// Never hold across a finalize call.
    pub async fn acquire_upload(
        &self,
        channel_id: i64,
    ) -> (OwnedSemaphorePermit, OwnedSemaphorePermit) {
        let chan = {
            let mut m = self.upload_per_channel.lock().unwrap();
            std::sync::Arc::clone(
                m.entry(channel_id)
                    .or_insert_with(|| {
                        std::sync::Arc::new(Semaphore::new(self.upload_per_channel_limit))
                    }),
            )
        };
        let g = self
            .upload_global
            .clone()
            .acquire_owned()
            .await
            .expect("governor global semaphore closed");
        let c = chan
            .acquire_owned()
            .await
            .expect("governor channel semaphore closed");
        (g, c)
    }

    /// Wait (async) until the class is allowed to proceed. Call before every
    /// network call of that class.
    pub async fn acquire(&self, key: GovernorKey) {
        let never = CancellationToken::new();
        let _ = self.acquire_cancellable(key, &never, None).await;
    }

    /// Wait (async) until the class is allowed to proceed, interrupting
    /// immediately when `cancel` fires or `deadline` expires.
    pub async fn acquire_cancellable(
        &self,
        key: GovernorKey,
        cancel: &CancellationToken,
        deadline: Option<Instant>,
    ) -> Result<(), GovernorWaitError> {
        loop {
            if cancel.is_cancelled() {
                return Err(GovernorWaitError::Cancelled);
            }
            let now = Instant::now();
            if let Some(dl) = deadline {
                if now >= dl {
                    return Err(GovernorWaitError::DeadlineExceeded);
                }
            }
            // 3.9 (audit §4.1): PROACTIVE pacing for ChannelAdmin-class RPCs
            // (getHistory / getMessages / resolves / dialog scans). The
            // discovery+sync path issues these in bursts; pacing them here
            // prevents tripping an account-wide FLOOD_WAIT in the first
            // place, instead of only reacting to one afterwards.
            if key.class == MethodClass::ChannelAdmin {
                let wait = {
                    let mut last = self.last_admin_call.lock().unwrap();
                    let earliest = last
                        .map(|t| t + self.admin_min_interval)
                        .unwrap_or(now);
                    if earliest > now {
                        earliest.saturating_duration_since(now)
                    } else {
                        *last = Some(now);
                        Duration::ZERO
                    }
                };
                if !wait.is_zero() {
                    let sleep_dur = match deadline {
                        Some(dl) => wait.min(dl.saturating_duration_since(now)),
                        None => wait,
                    };
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(GovernorWaitError::Cancelled);
                        }
                        _ = tokio::time::sleep(sleep_dur) => {}
                    }
                    // re-check cancel/deadline, then loop (the pacing slot is
                    // claimed on the next iteration's timestamp check)
                    if cancel.is_cancelled() {
                        return Err(GovernorWaitError::Cancelled);
                    }
                    if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            return Err(GovernorWaitError::DeadlineExceeded);
                        }
                    }
                    continue;
                }
            }
            let st = self.state(key);
            if let Some(until) = st.cooldown_until {
                if until > now {
                    let sleep_until = match deadline {
                        Some(dl) if dl < until => dl,
                        _ => until,
                    };
                    let dur = sleep_until.saturating_duration_since(now);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(GovernorWaitError::Cancelled);
                        }
                        _ = tokio::time::sleep(dur) => {
                            if let Some(dl) = deadline {
                                if Instant::now() >= dl {
                                    return Err(GovernorWaitError::DeadlineExceeded);
                                }
                            }
                            continue;
                        }
                    }
                }
            }
            if let Some(until) = st.halved_until {
                if until > now {
                    // halved rate: small pacing delay (reactive smoothing)
                    let pace = Duration::from_millis(20);
                    let sleep_dur = match deadline {
                        Some(dl) => pace.min(dl.saturating_duration_since(now)),
                        None => pace,
                    };
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(GovernorWaitError::Cancelled);
                        }
                        _ = tokio::time::sleep(sleep_dur) => {}
                    }
                    if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            return Err(GovernorWaitError::DeadlineExceeded);
                        }
                    }
                }
            }
            return Ok(());
        }
    }

    /// React to a flood error (SRD §9.6): cooldown = X + jitter(0..5)s,
    /// halve rate for 60 s.
    pub fn on_flood_wait(&self, key: GovernorKey, wait_s: i32) {
        let jitter_ms = (rand::random::<u64>() % 5000) as u64;
        let now = Instant::now();
        let until = now + Duration::from_secs(wait_s.max(0) as u64) + Duration::from_millis(jitter_ms);
        let halved = now + Duration::from_secs(60);
        let mut m = self.states.lock().unwrap();
        let st = m.entry(key).or_default();
        st.cooldown_until = Some(st.cooldown_until.map_or(until, |u| u.max(until)));
        st.halved_until = Some(st.halved_until.map_or(halved, |u| u.max(halved)));
        st.flood_wait_count += 1;
    }

    /// U7: record slowness/timeout pacing without touching an active flood cooldown.
    pub fn note_slow(&self, key: GovernorKey) {
        let halved = Instant::now() + Duration::from_secs(60);
        let mut m = self.states.lock().unwrap();
        let st = m.entry(key).or_default();
        st.halved_until = Some(st.halved_until.map_or(halved, |u| u.max(halved)));
    }

    /// FLOOD_PREMIUM_WAIT_X: same wait semantics, distinct diagnostic state
    /// ("speed-capped: non-premium Telegram account" — Telegram's intended
    /// behavior, not an error).
    pub fn on_speed_capped(&self, key: GovernorKey, wait_s: i32) {
        self.on_flood_wait(key, wait_s);
        let mut m = self.states.lock().unwrap();
        m.entry(key).or_default().speed_capped_count += 1;
    }

    pub fn diagnostics(&self, key: GovernorKey) -> GovernorDiagnostics {
        let st = self.state(key);
        // 30.10: remaining cooldown (ms), clamped at 0
        let cooldown_remaining_ms = st
            .cooldown_until
            .map(|u| u.saturating_duration_since(Instant::now()).as_millis() as u64)
            .unwrap_or(0);
        GovernorDiagnostics {
            flood_wait_count: st.flood_wait_count,
            speed_capped_count: st.speed_capped_count,
            cooling_down: st.cooldown_until.map(|u| u > Instant::now()).unwrap_or(false),
            cooldown_remaining_ms,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GovernorDiagnostics {
    pub flood_wait_count: u64,
    pub speed_capped_count: u64,
    pub cooling_down: bool,
    /// 30.10: milliseconds until the class's cooldown clears (0 = none) —
    /// surfaces "why is playback waiting" in diagnostics.
    pub cooldown_remaining_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn flood_wait_cooldown_and_jitter() {
        let g = TelegramGovernor::new();
        let k = GovernorKey { dc: 2, class: MethodClass::GetFileRead };
        g.acquire(k).await; // no cooldown, immediate
        g.on_flood_wait(k, 1);
        let d = g.diagnostics(k);
        assert_eq!(d.flood_wait_count, 1);
        assert!(d.cooling_down);
        // waiting acquires after ~1s cooldown
        let t0 = std::time::Instant::now();
        g.acquire(k).await;
        assert!(t0.elapsed() >= Duration::from_millis(900), "should have waited cooldown");
    }

    #[tokio::test]
    async fn speed_capped_is_distinct_state() {
        let g = TelegramGovernor::new();
        let k = GovernorKey { dc: 2, class: MethodClass::UploadWrite };
        g.on_speed_capped(k, 0);
        let d = g.diagnostics(k);
        assert_eq!(d.speed_capped_count, 1);
    }

    #[tokio::test]
    async fn admission_bounded_globally_and_per_channel() {
        // v3.6 §9.6.1: the global budget bounds the combined in-flight parts of
        // ALL channels; each channel additionally gets its own budget.
        let g = TelegramGovernor::with_admission(2, 2);
        let c1 = 111;
        let c2 = 222;
        // exhaust the global budget with permits on channel c1
        let p1 = g.acquire_upload(c1).await;
        let p2 = g.acquire_upload(c1).await;
        // third acquisition must block (global = 2): assert it does not
        // resolve within a short window
        let mut third = Box::pin(g.acquire_upload(c2));
        let done = tokio::time::timeout(std::time::Duration::from_millis(50), &mut third).await;
        assert!(done.is_err(), "global budget must bound cross-channel in-flight");
        drop(p2);
        // released one global slot → the pending acquisition completes
        let _p3 = tokio::time::timeout(std::time::Duration::from_millis(200), &mut third)
            .await
            .expect("permit after release");
        drop(p1);
        drop(_p3);
    }

    #[tokio::test]
    async fn per_channel_budget_is_isolated() {
        let g = TelegramGovernor::with_admission(16, 1);
        let _a = g.acquire_upload(1).await;
        // channel 1 is saturated; channel 2 still admits (per-channel isolation)
        let mut b = Box::pin(g.acquire_upload(2));
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut b)
            .await
            .expect("other channel unaffected by one channel's budget");
    }

    #[tokio::test]
    async fn acquire_cancellable_interrupts_cooldown_immediately() {
        let g = TelegramGovernor::new();
        let k = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
        g.on_speed_capped(k, 300); // long cooldown that must NOT be waited out
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            cancel_trigger.cancel();
        });
        let t0 = Instant::now();
        let res = g.acquire_cancellable(k, &cancel, None).await;
        assert_eq!(res, Err(GovernorWaitError::Cancelled));
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "cancel must interrupt cooldown sleep promptly (took {:?})",
            t0.elapsed()
        );
    }

    #[tokio::test]
    async fn acquire_cancellable_respects_absolute_deadline() {
        let g = TelegramGovernor::new();
        let k = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
        g.on_flood_wait(k, 300);
        let cancel = CancellationToken::new();
        let dl = Instant::now() + Duration::from_millis(60);
        let t0 = Instant::now();
        let res = g.acquire_cancellable(k, &cancel, Some(dl)).await;
        assert_eq!(res, Err(GovernorWaitError::DeadlineExceeded));
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "deadline must abort cooldown sleep promptly (took {:?})",
            t0.elapsed()
        );
    }
}

#[cfg(test)]
mod tests_3_9 {
    use super::*;
    use crate::error::TelegramError;
    use tokio_util::sync::CancellationToken;

    /// 3.9 §4.4: while a FOREGROUND acquire is blocked waiting for the last
    /// read permit, a BACKGROUND acquire must fail fast with
    /// BackgroundYielded — prefetch can never queue ahead of the player.
    #[tokio::test]
    async fn background_yields_while_foreground_blocked() {
        let g = TelegramGovernor::with_read_admission(16, 8, 1); // ONE read permit
        let cancel = CancellationToken::new();
        // foreground takes the only permit and holds it
        let fg_permit = g
            .acquire_read(0, &cancel, None, ReadPriority::Foreground)
            .await
            .expect("first foreground acquire must succeed");
        // a second FOREGROUND acquire blocks (registered in fg_waiting)
        let g2 = std::sync::Arc::new(TelegramGovernor::with_read_admission(16, 8, 1));
        // (use a fresh governor for the blocked-waiter scenario below)
        drop(fg_permit);
        drop(g);

        // Fresh governor, one permit held by a foreground caller:
        let gg = std::sync::Arc::new(g2);
        let cancel2 = CancellationToken::new();
        let held = gg
            .acquire_read(0, &cancel2, None, ReadPriority::Foreground)
            .await
            .unwrap();
        // spawn a blocked foreground waiter
        let gw = std::sync::Arc::clone(&gg);
        let cw = CancellationToken::new();
        let waiter = tokio::spawn(async move {
            gw.acquire_read(0, &cw, None, ReadPriority::Foreground).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(gg.foreground_waiting(), 1, "blocked foreground must register");
        // background must yield immediately (not wait, not take the next permit)
        let bg = gg.try_acquire_read_background(0);
        assert!(
            matches!(bg, Err(TelegramError::BackgroundYielded)),
            "background must yield while a foreground acquire is blocked"
        );
        // release the held permit → the blocked foreground waiter proceeds
        drop(held);
        let got = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .expect("foreground waiter must be admitted after release")
            .expect("no cancel/deadline");
        drop(got);
        assert_eq!(gg.foreground_waiting(), 0);
    }

    /// 3.9 §4.4: an active cooldown on the GetFileRead class also blocks
    /// background admission (the first permits freed when the cooldown ends
    /// must go to waiting foreground requests, not prefetch).
    #[tokio::test]
    async fn background_yields_during_cooldown() {
        let g = TelegramGovernor::with_read_admission(16, 8, 8);
        let key = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
        g.on_flood_wait(key, 30);
        assert!(matches!(
            g.try_acquire_read_background(0),
            Err(TelegramError::BackgroundYielded)
        ));
    }

    /// 3.9 §4.4: with free permits, no cooldown and no blocked foreground,
    /// background admission succeeds instantly.
    #[tokio::test]
    async fn background_admits_when_idle() {
        let g = TelegramGovernor::with_read_admission(16, 8, 8);
        assert!(g.try_acquire_read_background(0).is_ok());
    }

    /// 30.10: diagnostics expose the REMAINING cooldown (ms) — the single
    /// number that explains "engine healthy but playback waits" during a
    /// post-discovery flood-wait.
    #[tokio::test]
    async fn diagnostics_report_cooldown_remaining() {
        let g = TelegramGovernor::with_read_admission(16, 8, 8);
        let key = GovernorKey { dc: 0, class: MethodClass::GetFileRead };
        assert_eq!(g.diagnostics(key).cooldown_remaining_ms, 0, "no cooldown yet");
        g.on_flood_wait(key, 30);
        let rem = g.diagnostics(key).cooldown_remaining_ms;
        assert!(rem > 25_000 && rem <= 35_000, "cooldown remaining in (25s, 35s]: {rem}");
        assert!(g.diagnostics(key).cooling_down);
    }

    /// 3.9 §4.1: ChannelAdmin pacing — consecutive metadata-class admissions
    /// are spaced by at least the configured minimum interval.
    #[tokio::test]
    async fn channel_admin_calls_are_paced() {
        let g = TelegramGovernor::with_read_admission(16, 8, 8);
        let key = GovernorKey { dc: 0, class: MethodClass::ChannelAdmin };
        let cancel = CancellationToken::new();
        let t0 = std::time::Instant::now();
        g.acquire_cancellable(key, &cancel, None).await.unwrap();
        g.acquire_cancellable(key, &cancel, None).await.unwrap();
        g.acquire_cancellable(key, &cancel, None).await.unwrap();
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(2 * DEFAULT_ADMIN_MIN_INTERVAL_MS),
            "three ChannelAdmin admissions must be spaced ({elapsed:?} < 2× interval)"
        );
    }
}
