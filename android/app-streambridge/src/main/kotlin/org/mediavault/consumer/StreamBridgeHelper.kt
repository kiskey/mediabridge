package org.mediavault.consumer

import org.json.JSONObject
import java.util.Base64

/** Deep-link actions parsed from `streambridge://title/{id}` and `streambridge://import?d=...`. */
sealed interface SbDeepLink {
    data class OpenTitle(val titleId: String) : SbDeepLink
    data class ImportPublisher(val payload: String) : SbDeepLink
}

enum class PlayerRecoveryAction {
    REMINT_SAME_RELEASE,
    RECONNECTING_RETRY,
    RANGE_INTERNAL_ERROR,
    COPY_UNAVAILABLE,
    FATAL_ERROR,
}

data class ImportPreview(
    val looksRestricted: Boolean,
    val displayNameHint: String? = null,
    val publisherIdHint: String? = null,
)

data class SbChecklistSnapshot(
    val telegramReady: Boolean,
    val publisherCount: Int,
    val catalogCount: Int,
)

object StreamBridgeHelper {

    fun parseDeepLinkUri(
        scheme: String?,
        host: String?,
        pathSegments: List<String>,
        dParam: String?,
        codeParam: String?,
        idParam: String?,
    ): SbDeepLink? {
        if (!scheme.equals("streambridge", ignoreCase = true)) return null
        return when (host?.lowercase()) {
            "title" -> {
                val id = pathSegments.firstOrNull()?.takeIf { it.isNotBlank() }
                    ?: idParam?.takeIf { it.isNotBlank() }
                id?.let { SbDeepLink.OpenTitle(it) }
            }
            "import" -> {
                val payload = dParam?.takeIf { it.isNotBlank() }
                    ?: codeParam?.takeIf { it.isNotBlank() }
                SbDeepLink.ImportPublisher(payload.orEmpty())
            }
            else -> null
        }
    }

    /**
     * Classifies HTTP errors returned by the local playback loopback server (SB-10..SB-13, P1.11).
     */
    fun classifyHttpStatus(statusCode: Int): PlayerRecoveryAction = when (statusCode) {
        404 -> PlayerRecoveryAction.REMINT_SAME_RELEASE
        502, 503, 504 -> PlayerRecoveryAction.RECONNECTING_RETRY
        416 -> PlayerRecoveryAction.RANGE_INTERNAL_ERROR
        410 -> PlayerRecoveryAction.COPY_UNAVAILABLE
        else -> PlayerRecoveryAction.FATAL_ERROR
    }

    fun classifyPlaybackMessage(message: String?): PlayerRecoveryAction {
        if (message.isNullOrBlank()) return PlayerRecoveryAction.FATAL_ERROR
        return when {
            message.contains("404") || message.contains("expired", ignoreCase = true) ->
                PlayerRecoveryAction.REMINT_SAME_RELEASE
            message.contains("502") || message.contains("503") || message.contains("timeout", ignoreCase = true) ->
                PlayerRecoveryAction.RECONNECTING_RETRY
            message.contains("416") || message.contains("range", ignoreCase = true) ->
                PlayerRecoveryAction.RANGE_INTERNAL_ERROR
            message.contains("withdrawn", ignoreCase = true) || message.contains("unavailable", ignoreCase = true) ->
                PlayerRecoveryAction.COPY_UNAVAILABLE
            else -> PlayerRecoveryAction.FATAL_ERROR
        }
    }

    /**
     * Best-effort client preview of a publisher export envelope or JSON string so the UI can warn
     * transparently when a publisher uses `restricted` mode (P5.3 / SB-03).
     */
    fun inspectImportPayload(raw: String): ImportPreview {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return ImportPreview(looksRestricted = false)

        val candidates = buildList {
            add(trimmed)
            if (trimmed.startsWith("eyJ") || !trimmed.startsWith("{")) {
                runCatching {
                    val urlSafe = trimmed.replace('-', '+').replace('_', '/')
                    String(Base64.getDecoder().decode(urlSafe), Charsets.UTF_8)
                }.getOrNull()?.let { add(it) }
            }
        }

        for (candidate in candidates) {
            runCatching {
                val obj = JSONObject(candidate)
                val envelope = obj.optJSONObject("envelope") ?: obj
                val mode = envelope.optString("mode")
                    .ifBlank { envelope.optString("catalog_mode") }
                    .ifBlank { obj.optString("mode") }
                val name = envelope.optString("display_name")
                    .ifBlank { obj.optString("display_name") }
                    .takeIf { it.isNotBlank() }
                val pid = envelope.optString("publisher_id")
                    .ifBlank { obj.optString("publisher_id") }
                    .takeIf { it.isNotBlank() }
                return ImportPreview(
                    looksRestricted = mode.equals("restricted", ignoreCase = true),
                    displayNameHint = name,
                    publisherIdHint = pid,
                )
            }
        }

        return ImportPreview(
            looksRestricted = trimmed.contains("\"restricted\"", ignoreCase = true) ||
                trimmed.contains("mode=restricted", ignoreCase = true),
        )
    }

    /** Extracts Telegram FLOOD_WAIT wait duration in seconds, if present. */
    fun parseFloodWaitSeconds(detail: String): Long? {
        val match = Regex("""FLOOD_WAIT[_\s:]*(\d+)""", RegexOption.IGNORE_CASE).find(detail)
        return match?.groupValues?.getOrNull(1)?.toLongOrNull()
    }

    /** Normalizes E.164-style phone input while preserving a leading `+` when present. */
    fun normalizePhoneNumber(raw: String): String {
        val trimmed = raw.trim()
        val hasPlus = trimmed.startsWith('+')
        val digits = trimmed.filter { it in '0'..'9' }
        return when {
            digits.isEmpty() -> ""
            hasPlus -> "+$digits"
            else -> digits
        }
    }
}

