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
        Self {
            states: Mutex::new(HashMap::new()),
            upload_global: std::sync::Arc::new(Semaphore::new(global_limit.max(1))),
            upload_per_channel: Mutex::new(HashMap::new()),
            upload_per_channel_limit: per_channel_limit.max(1),
        }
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
        let until = Instant::now() + Duration::from_secs(wait_s.max(0) as u64) + Duration::from_millis(jitter_ms);
        let mut m = self.states.lock().unwrap();
        let st = m.entry(key).or_default();
        st.cooldown_until = Some(until);
        st.halved_until = Some(Instant::now() + Duration::from_secs(60));
        st.flood_wait_count += 1;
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
        GovernorDiagnostics {
            flood_wait_count: st.flood_wait_count,
            speed_capped_count: st.speed_capped_count,
            cooling_down: st.cooldown_until.map(|u| u > Instant::now()).unwrap_or(false),
        }
    }
}

#[derive(Debug, Clone)]
pub struct GovernorDiagnostics {
    pub flood_wait_count: u64,
    pub speed_capped_count: u64,
    pub cooling_down: bool,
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
