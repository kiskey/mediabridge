//! Coalescing sync scheduler (v3.6 SB-106, review §5).
//!
//! Replaces the fixed "sleep 2 s + drain" debounce with a proper coalescer:
//!
//! 1. Wait for the first trigger, then keep extending the window while new
//!    triggers keep arriving (trailing edge), bounded by a max window.
//! 2. Deduplicate affected publisher ids — hundreds of updates from one
//!    publisher are ONE cycle trigger, not hundreds.
//! 3. Triggers arriving DURING a sync cycle are preserved (they simply stay
//!    in the channel and fire the next cycle) — a continuous stream of
//!    updates can never starve synchronization.
//!
//! The coalescer does NOT decide WHAT to sync: the cycle itself remains the
//! full merged discovery+sync (correctness first — SUB delivery is a
//! latency optimization, the interval cycle is the fallback).

use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::mpsc::Receiver;

/// One sync trigger: the publisher id whose fabric event fired (known), or
/// `None` for a generic/interval-ish trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    Event(Option<String>),
}

/// Result of one coalescing window: how many triggers were absorbed and
/// which publishers they covered (deduplicated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coalesced {
    pub trigger_count: usize,
    pub publishers: HashSet<String>,
}

pub struct Coalescer {
    /// quiet window — a new trigger restarts it (trailing edge)
    window: Duration,
    /// hard cap on the total coalescing window (anti-starvation of the sync)
    max_window: Duration,
    rx: Receiver<Trigger>,
}

impl Coalescer {
    pub fn new(window: Duration, max_window: Duration, rx: Receiver<Trigger>) -> Self {
        Self {
            window: window.max(Duration::from_millis(10)),
            max_window: max_window.max(window),
            rx,
        }
    }

    /// Block until a coalesced cycle is due. `None` = trigger channel closed
    /// (all forwarders gone) — the caller should stop relying on triggers.
    pub async fn next_cycle(&mut self) -> Option<Coalesced> {
        let first = self.rx.recv().await?;
        let mut out = Coalesced { trigger_count: 1, publishers: HashSet::new() };
        match &first {
            Trigger::Event(Some(pid)) => {
                out.publishers.insert(pid.clone());
            }
            Trigger::Event(None) => {}
        }
        let start = tokio::time::Instant::now();
        loop {
            let elapsed = start.elapsed();
            let Some(total_cap) = self.max_window.checked_sub(elapsed) else {
                // max window exhausted: run the cycle NOW; whatever arrived
                // afterwards stays queued for the next one
                self.drain(&mut out);
                return Some(out);
            };
            let wait = self.window.min(total_cap);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {
                    // quiet window elapsed with no new trigger
                    self.drain(&mut out);
                    return Some(out);
                }
                t = self.rx.recv() => {
                    match t {
                        Some(t) => {
                            out.trigger_count += 1;
                            if let Trigger::Event(Some(pid)) = t {
                                out.publishers.insert(pid);
                            }
                        }
                        None => {
                            self.drain(&mut out);
                            return Some(out);
                        }
                    }
                }
            }
        }
    }

    fn drain(&mut self, out: &mut Coalesced) {
        while let Ok(t) = self.rx.try_recv() {
            out.trigger_count += 1;
            if let Trigger::Event(Some(pid)) = t {
                out.publishers.insert(pid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn ms(u: u64) -> Duration {
        Duration::from_millis(u)
    }

    #[tokio::test]
    async fn single_trigger_fires_after_window() {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut c = Coalescer::new(ms(50), ms(500), rx);
        tx.send(Trigger::Event(Some("p1".into()))).await.unwrap();
        let t0 = Instant::now();
        let out = c.next_cycle().await.unwrap();
        assert!(t0.elapsed() >= ms(45), "fires after the quiet window");
        assert_eq!(out.trigger_count, 1);
        assert_eq!(out.publishers, HashSet::from(["p1".into()]));
    }

    #[tokio::test]
    async fn burst_from_same_publisher_coalesces_to_one_cycle() {
        // SB-106: hundreds of updates in a burst → ONE cycle, ONE publisher
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        let mut c = Coalescer::new(ms(50), ms(500), rx);
        for _ in 0..300 {
            tx.send(Trigger::Event(Some("p1".into()))).await.unwrap();
        }
        let out = c.next_cycle().await.unwrap();
        assert_eq!(out.publishers.len(), 1);
        assert!(out.trigger_count >= 300, "all triggers absorbed: {}", out.trigger_count);
    }

    #[tokio::test]
    async fn continuous_stream_never_exceeds_max_window() {
        // anti-starvation: even with triggers arriving forever, a cycle is
        // scheduled no later than max_window after the first trigger
        let (tx, rx) = tokio::sync::mpsc::channel(1024);
        let mut c = Coalescer::new(ms(80), ms(200), rx);
        tx.send(Trigger::Event(Some("p1".into()))).await.unwrap();
        let t0 = Instant::now();
        tokio::spawn(async move {
            // a trigger every 30 ms — always inside the quiet window
            for i in 0..100 {
                tokio::time::sleep(ms(30)).await;
                let _ = tx.send(Trigger::Event(Some(format!("p{}", i % 5)))).await;
            }
        });
        let out = c.next_cycle().await.unwrap();
        assert!(t0.elapsed() < ms(500), "cycle must fire by max_window, took {:?}", t0.elapsed());
        assert!(out.trigger_count >= 2);
    }

    #[tokio::test]
    async fn events_during_cycle_are_preserved_for_next() {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut c = Coalescer::new(ms(30), ms(300), rx);
        tx.send(Trigger::Event(Some("p1".into()))).await.unwrap();
        let first = c.next_cycle().await.unwrap();
        assert_eq!(first.trigger_count, 1);
        // triggers arriving while "the cycle runs" (we are not polling)
        tx.send(Trigger::Event(Some("p2".into()))).await.unwrap();
        tx.send(Trigger::Event(Some("p2".into()))).await.unwrap();
        tokio::time::sleep(ms(60)).await;
        let second = c.next_cycle().await.unwrap();
        assert_eq!(second.trigger_count, 2, "both preserved and deduped");
        assert_eq!(second.publishers, HashSet::from(["p2".into()]));
    }

    #[tokio::test]
    async fn closed_channel_returns_none() {
        let (tx, rx) = tokio::sync::mpsc::channel::<Trigger>(4);
        drop(tx); // ALL senders gone → recv must yield None, not block
        let mut c = Coalescer::new(ms(10), ms(100), rx);
        assert!(c.next_cycle().await.is_none());
    }
}

