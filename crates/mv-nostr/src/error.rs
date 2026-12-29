//! Typed errors for the Nostr discovery fabric (SRD §8.7, §18.1).

use thiserror::Error;

#[derive(Debug, Error)]
pub enum NostrError {
    #[error("relay {relay}: network: {detail}")]
    Network { relay: String, detail: String },
    #[error("relay {relay}: timeout during {phase}")]
    Timeout { relay: String, phase: &'static str },
    #[error("relay {relay}: rejected ({code}): {detail}")]
    Rejected { relay: String, code: String, detail: String },
    #[error("relay {relay}: protocol fault: {detail}")]
    Protocol { relay: String, detail: String },
    #[error("cancelled")]
    Cancelled,
    #[error("io: {0}")]
    Io(String),
}

impl NostrError {
    pub fn relay(&self) -> &str {
        match self {
            NostrError::Network { relay, .. }
            | NostrError::Timeout { relay, .. }
            | NostrError::Rejected { relay, .. }
            | NostrError::Protocol { relay, .. } => relay,
            _ => "",
        }
    }
}

/// Per-check rejection reasons of the §8.7.3 verification chain (typed, never
/// retried — a rejected event is bad bytes or a forgery, not a flaky network).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RejectReason {
    #[error("syntax: {0}")]
    Syntax(String),
    #[error("event id mismatch (content does not hash to id)")]
    IdMismatch,
    #[error("event signature invalid")]
    BadSignature,
    #[error("bootstrap content: {0}")]
    Content(String),
    #[error("key binding mismatch: nostr_pubkey ≠ event pubkey")]
    KeyBinding,
    #[error("oversized event (bound {bound} bytes, got {got})")]
    Oversized { bound: usize, got: usize },
}

impl RejectReason {
    /// Maps onto the §18.1 taxonomy.
    pub fn error_code(&self) -> &'static str {
        match self {
            RejectReason::Syntax(_) | RejectReason::IdMismatch | RejectReason::Oversized { .. } => "bootstrap_invalid",
            RejectReason::BadSignature | RejectReason::KeyBinding => "crypto_auth",
            RejectReason::Content(_) => "bootstrap_invalid",
        }
    }
}

/// A record rejected by the discovery pipeline, with its typed reason.
#[derive(Debug, Error, Clone)]
#[error("{reason}")]
pub struct FabricReject {
    pub relay: String,
    pub reason: RejectReason,
}

