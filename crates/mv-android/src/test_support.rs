//! Integration-test support (doc-hidden, not part of the public contract).
//! Exposes narrowly-scoped helpers so tests can seed/inspect durable state
//! that the FFI layer keeps private.

use rusqlite::Connection;

#[doc(hidden)]
pub fn open_mv_db(core: &crate::MediaVaultCore) -> Connection {
    crate::mvcore::open_db(&core.data_dir.join("mediavault.db"))
        .expect("open mediavault.db")
}

/// Insert/replace a permission record for a channel-access key using the
/// same table shape the production code uses.
#[doc(hidden)]
pub fn set_access_state(conn: &Connection, ch_key: &str, state: &str) {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS channel_access(
            ch_key TEXT PRIMARY KEY,
            state TEXT NOT NULL,
            checked_at TEXT NOT NULL,
            detail TEXT NOT NULL DEFAULT '')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO channel_access(ch_key, state, checked_at, detail) VALUES (?1,?2,'2026-01-01T00:00:00Z','test')
         ON CONFLICT(ch_key) DO UPDATE SET state=excluded.state, checked_at=excluded.checked_at",
        rusqlite::params![ch_key, state],
    )
    .unwrap();
}

