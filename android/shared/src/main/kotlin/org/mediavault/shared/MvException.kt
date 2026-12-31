package org.mediavault.shared

import org.json.JSONObject

/**
 * FFI error crossing (K.7): the Rust `FfiError` JSON is the exception message.
 * UI copy mapping per Section H of ANDROID_UI_REQUIREMENTS.md — the app shows
 * `detail` in the expandable "Technical details" area, never invents remedies.
 *
 * Package `org.mediavault.shared` matches `jni.rs`'s `find_class` lookup (B-4).
 */
class MvException(val json: String) : RuntimeException(json) {
    val domain: String get() = runCatching { JSONObject(json).optString("domain") }.getOrDefault("")
    val code: String get() = runCatching { JSONObject(json).optString("code") }.getOrDefault("")
    val kind: String get() = runCatching { JSONObject(json).optString("kind") }.getOrDefault("")
    val detail: String get() = runCatching { JSONObject(json).optString("detail") }.getOrDefault(json)
    val retriable: Boolean get() = runCatching { JSONObject(json).optBoolean("retriable") }.getOrDefault(false)

    /** User-facing headline per the Section H mapping (no invented remedies). */
    val headline: String
        get() = when {
            code == "FLOOD_WAIT" -> "Telegram is rate-limiting this account — try again shortly"
            code == "FLOOD_PREMIUM_WAIT" -> "Download speed capped (non-premium account)"
            code == "FILE_REFERENCE_EXPIRED" -> "File reference expired — retrying"
            code == "FILE_MIGRATE_X" -> "Media lives on another Telegram datacenter — retrying"
            code == "FILE_PART_X_MISSING" -> "A media part is missing — retrying"
            code == "CHANNEL_PRIVATE" -> "This channel is not accessible with this account"
            code == "CHANNEL_JOIN_LIMIT" -> "Telegram channel join limit reached"
            code == "NOT_LOGGED_IN" -> "No Telegram connection — sign in first"
            code == "AUTH_FAILED" -> detail.ifBlank { "Authentication failed (wrong passphrase?)" }
            code == "BAD_SIGNATURE" -> "Signature invalid — the code is damaged or not from this publisher"
            code == "SIZE_MISMATCH" -> "Uploaded file size mismatch — integrity check failed"
            code == "E_TOO_LARGE" -> "File exceeds the configured size cap"
            code == "E_PASSPHRASE" -> "A passphrase is required"
            code == "E_NO_STREAM" -> "No playable copies available for this title"
            code == "E_NO_COPY" -> detail.ifBlank { "No playable copies available" }
            code == "E_SERVER_UNREACHABLE" -> detail.ifBlank { "Local server is unreachable" }
            code == "E_BUSY" -> detail.ifBlank { "Operation already running" }
            code == "E_NO_OPERATION" -> detail.ifBlank { "No active operation found" }
            code == "CANCELLED" -> detail.ifBlank { "Operation cancelled" }
            code == "E_NO_TITLE" -> "Title not found in the local catalog"
            code == "E_NO_RELEASE" -> "Release not found"
            code == "E_BIND" -> "Local server port is unavailable"
            code == "E_NOT_CONFIGURED" -> "Telegram API credentials are not configured yet"
            code == "E_FEATURE" -> "This build does not include live Telegram transport"
            code == "E_LINK" -> "Native engine library could not be loaded"
            code == "E_INIT" -> "Core engine failed to initialize"
            code == "E_DB" -> "Local database failed to open or migrate"
            code == "E_JNI_NULL" -> "Native engine returned an empty response"
            code == "E_JNI" -> "Native bridge error"
            code == "E_PANIC" -> "Native engine encountered an internal panic"
            code == "TIMEOUT" -> "Request timed out — check connectivity"
            kind == "config" -> "Invalid setting — ${detail.take(160)}"
            kind == "verification" -> "Verification failed"
            kind == "network" -> "Network problem — check connectivity"
            kind == "usage" -> detail.ifBlank { "Invalid request" }
            else -> "Something went wrong"
        }
}

fun escapeJsonString(raw: String): String = JSONObject.quote(raw)

/** Run an FFI call on the caller thread, mapping throwables to [MvException]. */
inline fun <T> ffi(block: () -> T): T = try {
    block()
} catch (e: MvException) {
    throw e
} catch (e: UnsatisfiedLinkError) {
    val msg = escapeJsonString(e.message ?: "native library not loaded")
    throw MvException("""{"domain":"mv","code":"E_LINK","kind":"runtime","detail":$msg,"retriable":false}""")
} catch (e: Throwable) {
    val msg = escapeJsonString(e.message ?: e.toString())
    throw MvException("""{"domain":"mv","code":"E_RUNTIME","kind":"runtime","detail":$msg,"retriable":false}""")
}
