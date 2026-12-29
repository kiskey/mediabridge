package org.mediavault.shared

/**
 * Tri-state Doctor classification (P2.14):
 * - PASS: verified healthy
 * - NEEDS_SETUP: missing user configuration/setup on fresh install (not an error)
 * - FAIL: real crypto, SQLite, FTS5, or filesystem integrity failure
 */
enum class CheckSeverity(val label: String) {
    PASS("PASS"),
    NEEDS_SETUP("Needs setup"),
    FAIL("FAIL"),
}

object DoctorClassifier {
    private val setupCheckNames = setOf(
        "verified channels",
        "nostr relays tracked",
        "telegram configured",
        "publishers",
        "sqlite init order (k.1)",
    )

    fun classify(name: String, ok: Boolean, detail: String): CheckSeverity {
        if (ok) return CheckSeverity.PASS
        val normalized = name.trim().lowercase()
        val detailLower = detail.trim().lowercase()
        if (normalized in setupCheckNames) {
            val isExpectedSetupState = detailLower == "0" ||
                detailLower.contains("not configured") ||
                detailLower.contains("pending restart")
            if (isExpectedSetupState) {
                return CheckSeverity.NEEDS_SETUP
            }
        }
        return CheckSeverity.FAIL
    }
}

