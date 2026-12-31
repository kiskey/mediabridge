package org.mediavault.shared

/**
 * Section-aware TOML parser, validator, and secret redactor (P0.3 & P2.2).
 *
 * Ensures raw config editors never expose `api_hash`, `api_key`, or `lan_token`
 * in plain text unless explicitly revealed, while preserving stored secrets across
 * saves whenever the user leaves the placeholder untouched.
 */
object ConfigSecretCodec {
    /**
 * Editor placeholder for redacted secret values. Follow-up audit §6.2: the
 * wording is deliberately factual — values with this placeholder are
 * preserved on save; they remain in app-private `config.toml` and are
 * MASKED, not encrypted at rest.
 */
const val REDACTED_PLACEHOLDER = "<saved — masked>"
    val SECRET_KEYS: Set<String> = setOf("api_hash", "api_key", "lan_token")

    private val sectionHeaderRe = Regex("""^\s*\[([^\[\]]+)]\s*(?:#.*)?$""")
    private val kvStringRe = Regex("""^(\s*)([A-Za-z0-9_]+)(\s*=\s*)"((?:\\.|[^"\\])*)"(.*)$""")
    private val kvSingleStringRe = Regex("""^(\s*)([A-Za-z0-9_]+)(\s*=\s*)'([^']*)'(.*)$""")
    private val kvScalarRe = Regex("""^(\s*)([A-Za-z0-9_]+)(\s*=\s*)([^#\r\n]*)(.*)$""")

    /** Mask all non-empty secret string keys in TOML for safe default UI display. */
    fun redactTomlForDisplay(rawToml: String): String {
        return rawToml.lines().joinToString("\n") { line ->
            val m = kvStringRe.matchEntire(line)
            val ms = if (m == null) kvSingleStringRe.matchEntire(line) else null
            val match = m ?: ms
            if (match != null) {
                val indent = match.groupValues[1]
                val key = match.groupValues[2]
                val eq = match.groupValues[3]
                val value = match.groupValues[4]
                val tail = match.groupValues[5]
                if (key in SECRET_KEYS && value.isNotEmpty()) {
                    """$indent$key$eq"$REDACTED_PLACEHOLDER"$tail"""
                } else {
                    line
                }
            } else {
                line
            }
        }
    }

    /**
     * Restore original secret values from [originalRawToml] for any secret key whose
     * edited value is still [REDACTED_PLACEHOLDER]. If the user explicitly changed or
     * cleared the value, their new value is kept.
     */
    fun restoreRedactedSecrets(editedToml: String, originalRawToml: String): String {
        var currentSection: String? = null
        return editedToml.lines().joinToString("\n") { line ->
            val hdr = sectionHeaderRe.matchEntire(line)
            if (hdr != null) {
                currentSection = hdr.groupValues[1].trim()
                return@joinToString line
            }
            val m = kvStringRe.matchEntire(line) ?: kvSingleStringRe.matchEntire(line)
            if (m != null) {
                val indent = m.groupValues[1]
                val key = m.groupValues[2]
                val eq = m.groupValues[3]
                val value = m.groupValues[4]
                val tail = m.groupValues[5]
                if (key in SECRET_KEYS && value == REDACTED_PLACEHOLDER) {
                    val originalVal = readTomlString(originalRawToml, key, currentSection) ?: ""
                    val escaped = escapeTomlString(originalVal)
                    """$indent$key$eq"$escaped"$tail"""
                } else {
                    line
                }
            } else {
                line
            }
        }
    }

    fun containsSecretLiteral(text: String): Boolean {
        val secretAssign = Regex("""(?i)\b(api_hash|api_key|lan_token)\s*=\s*(?:"([^"]+)"|'([^']+)')""")
        return secretAssign.findAll(text).any { match ->
            val v = match.groupValues[2].ifEmpty { match.groupValues[3] }
            v.isNotBlank() && v != REDACTED_PLACEHOLDER
        }
    }

    fun readTomlScalar(toml: String, key: String, section: String? = null): String? {
        var activeSection: String? = null
        for (line in toml.lines()) {
            val hdr = sectionHeaderRe.matchEntire(line)
            if (hdr != null) {
                activeSection = hdr.groupValues[1].trim()
                continue
            }
            if (section != null && activeSection != section) continue
            val ms = kvStringRe.matchEntire(line)
            if (ms != null && ms.groupValues[2] == key) {
                return unescapeTomlString(ms.groupValues[4])
            }
            val mss = kvSingleStringRe.matchEntire(line)
            if (mss != null && mss.groupValues[2] == key) {
                return mss.groupValues[4]
            }
            val m = kvScalarRe.matchEntire(line)
            if (m != null && m.groupValues[2] == key) {
                return m.groupValues[4].trim().trim('"', '\'')
            }
        }
        return null
    }

    fun readTomlString(toml: String, key: String, section: String? = null): String? {
        var activeSection: String? = null
        for (line in toml.lines()) {
            val hdr = sectionHeaderRe.matchEntire(line)
            if (hdr != null) {
                activeSection = hdr.groupValues[1].trim()
                continue
            }
            if (section != null && activeSection != section) continue
            val ms = kvStringRe.matchEntire(line)
            if (ms != null && ms.groupValues[2] == key) {
                return unescapeTomlString(ms.groupValues[4])
            }
            val mss = kvSingleStringRe.matchEntire(line)
            if (mss != null && mss.groupValues[2] == key) {
                return mss.groupValues[4]
            }
        }
        return null
    }

    fun upsertTomlScalar(toml: String, key: String, value: String, section: String? = null): String {
        val lines = toml.lines().toMutableList()
        var activeSection: String? = null
        var sectionStartIdx = -1
        var lastInSectionIdx = -1

        for (i in lines.indices) {
            val line = lines[i]
            val hdr = sectionHeaderRe.matchEntire(line)
            if (hdr != null) {
                activeSection = hdr.groupValues[1].trim()
                if (section != null && activeSection == section) {
                    sectionStartIdx = i
                    lastInSectionIdx = i
                }
                continue
            }
            val matchesSection = section == null || activeSection == section
            if (!matchesSection) continue
            if (line.isNotBlank() && !line.trimStart().startsWith("#")) {
                lastInSectionIdx = i
            }
            val m = kvScalarRe.matchEntire(line)
            if (m != null && m.groupValues[2] == key) {
                val tail = m.groupValues[5]
                lines[i] = "${m.groupValues[1]}$key${m.groupValues[3]}$value$tail"
                return lines.joinToString("\n")
            }
        }
        if (section != null && sectionStartIdx >= 0) {
            lines.add(lastInSectionIdx + 1, "$key = $value")
        } else if (section != null) {
            if (lines.lastOrNull()?.isNotBlank() == true) lines.add("")
            lines.add("[$section]")
            lines.add("$key = $value")
        } else {
            lines.add("$key = $value")
        }
        return lines.joinToString("\n")
    }

    fun upsertTomlString(toml: String, key: String, value: String, section: String? = null): String {
        val escaped = escapeTomlString(value)
        return upsertTomlScalar(toml, key, "\"$escaped\"", section)
    }

    fun escapeTomlString(value: String): String =
        value.replace("\\", "\\\\").replace("\"", "\\\"")

    fun unescapeTomlString(value: String): String =
        value.replace("\\\"", "\"").replace("\\\\", "\\")

    /** Client-side pre-flight checks mirroring MediaVault Config::validate(). */
    fun validateMediaVaultPublishSettings(
        recordSizeMib: Int?,
        policy: String,
        replicaCount: Int?,
        uploadInflightParts: Int?,
        uploadGlobalInflight: Int?,
        uploadChannelInflight: Int?,
        uploadPartBytes: Int?,
    ): String? {
        if (recordSizeMib !in setOf(1, 2, 4)) return "Record size must be 1, 2, or 4 MiB."
        if (policy !in setOf("fill-first", "round-robin", "spread")) return "Distribution policy must be spread, fill-first, or round-robin."
        if (replicaCount == null || replicaCount < 1) return "Replica count must be at least 1."
        if (uploadPartBytes == null || uploadPartBytes <= 0 || uploadPartBytes % 1024 != 0 || 524288 % uploadPartBytes != 0) {
            return "Upload part size must be a power/divisor of 512 KiB (multiple of 1024)."
        }
        if (uploadInflightParts == null || uploadInflightParts !in 1..8) return "In-flight parts per upload must be 1..8."
        if (uploadGlobalInflight == null || uploadGlobalInflight !in 1..64) return "Global Telegram in-flight limit must be 1..64."
        if (uploadChannelInflight == null || uploadChannelInflight !in 1..16) return "Per-channel Telegram in-flight limit must be 1..16."
        return null
    }

    /** Client-side pre-flight checks mirroring StreamBridge Config::validate(). */
    fun validateStreamBridgeSettings(
        partBytes: Int?,
        workers: Int?,
        port: Int?,
        lanEnabled: Boolean,
        lanToken: String,
        targetBufferBytes: Long?,
        discoveryOrder: String,
        acceptPublishers: String,
        reconnectOverlapSec: Int?,
    ): String? {
        if (partBytes != 262144 && partBytes != 524288) {
            return "Download part size must be 256 KiB (262144) or 512 KiB (524288)."
        }
        if (workers == null || workers !in 1..8) return "Download workers must be 1..8."
        if (port == null || port !in 1..65535) return "Server port must be 1..65535."
        if (lanEnabled && lanToken.isBlank()) return "LAN access requires a non-empty LAN token."
        if (targetBufferBytes == null || targetBufferBytes !in 0L..67_108_864L) {
            return "Target buffer bytes cannot exceed 64 MiB (67,108,864 bytes)."
        }
        if (discoveryOrder !in setOf("directory-first", "nostr-first", "nostr-only")) {
            return "Discovery order must be directory-first, nostr-first, or nostr-only."
        }
        if (acceptPublishers !in setOf("any", "allowlist")) {
            return "Accepted publishers mode must be any or allowlist."
        }
        if (reconnectOverlapSec == null || reconnectOverlapSec !in 1..3600) {
            return "Nostr reconnect overlap must be 1..3600 seconds."
        }
        return null
    }
}
