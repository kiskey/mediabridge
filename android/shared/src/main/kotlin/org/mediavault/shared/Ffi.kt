package org.mediavault.core

import android.os.ParcelFileDescriptor
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.shared.MvException
import org.mediavault.shared.MvJobGroupSummary
import org.mediavault.shared.MvLibraryPage
import org.mediavault.shared.MvTitleEditionPage
import org.mediavault.shared.MvTitleGroupPage
import org.mediavault.shared.NostrRelayOptions
import org.mediavault.shared.SbCatalogTitle
import org.mediavault.shared.SbCatalogTitlePage
import org.mediavault.shared.escapeJsonString
import org.mediavault.shared.serializeRelayListJson

/**
 * Result of copying a SAF document into the app inbox via detached fd (A9/L3).
 */
data class SafCopyResult(
    val path: String,
    val size: Long,
    val sha256: String,
)

/**
 * Parsed local server status (A20).
 */
data class ServeStatusInfo(
    val running: Boolean,
    val bind: String,
    val port: Int,
    val stremioUrl: String,
    val lan: Boolean,
)

/**
 * Review 3.0 §5.4: safe Telegram credential/session snapshot. Carries the
 * saved api_id and whether the hash is configured — NEVER the hash value.
 */
data class TgSettingsSnapshot(
    val apiId: Long,
    val apiHashConfigured: Boolean,
    val sessionFile: String,
    /** not_configured | saved_no_session | session_file_present */
    val sessionState: String,
) {
    companion object {
        fun parse(json: String): TgSettingsSnapshot {
            val o = JSONObject(json)
            return TgSettingsSnapshot(
                apiId = o.optLong("api_id", 0L),
                apiHashConfigured = o.optBoolean("api_hash_configured", false),
                sessionFile = o.optString("session_file"),
                sessionState = o.optString("session_state", "not_configured"),
            )
        }
    }
}

/**
 * Review 3.0 §6.3: a Telegram channel discovered from the connected account's
 * dialogs. No access hash is ever returned by the native core.
 */
data class TgChannelInfo(
    val tgChannelId: Long,
    val title: String,
    val username: String?,
    /** broadcast | supergroup | group */
    val peerType: String,
    val canPostHint: Boolean,
)

/**
 * Review 3.0 §6.4: outcome of the real server-side rights check.
 */
data class ChannelAccessInfo(
    val label: String,
    val accessible: Boolean,
    val canPost: Boolean,
    val checkedAt: String,
)

/** Review 3.0 §7.3: AI provider connection test result. */
data class AiTestResult(val ok: Boolean, val detail: String)

/** Review 3.0 §7.2: Publisher Details (Publisher Show parity). */
data class PublisherDetail(
    val publisherId: String,
    val displayName: String?,
    val mode: String,
    val status: String,
    val trust: Boolean,
    val lastSeq: Long?,
    val catalogTitles: Long,
    val lastSyncAt: String?,
    val allowlisted: Boolean,
)

/**
 * Follow-up audit §6.1: revisioned typed settings snapshot. Secret keys map
 * to `{"configured": bool}` — never a value; set/clear goes through the
 * dedicated credential APIs.
 */
data class SettingsSnapshot(val revision: Long, val values: JSONObject) {
    companion object {
        fun parse(json: String): SettingsSnapshot {
            val o = JSONObject(json)
            return SettingsSnapshot(
                revision = o.optLong("revision", 0L),
                values = o.optJSONObject("values") ?: JSONObject(),
            )
        }
    }
}

/** Follow-up audit §2: start handle for the incremental discovery operation. */
data class DiscoverStart(val operationId: Long, val started: Boolean)

/**
 * Follow-up audit §2: typed progress snapshot of the long-running discovery
 * operation — updated by Rust after every committed publisher batch.
 */
data class DiscoveryProgress(
    val operationId: Long,
    val phase: String,
    val totalPublishers: Int,
    val completedPublishers: Int,
    val currentPublisher: String,
    val recordsSeen: Int,
    val accepted: Int,
    val appliedUpdates: Int,
    val publishersFailed: Int,
    val stale: Int,
    val lastError: String?,
    val finished: Boolean,
    /** Follow-up2 audit P1.6: new publishers accepted this run. */
    val publishersChanged: Boolean,
    /** Follow-up2 audit P1.5: cancel requested, still draining. */
    val cancelling: Boolean,
    val finalReport: JSONObject?,
)

/** Review 3.0 §10.4: aggregate StreamBridge summary (one FFI round-trip). */
data class SbHomeSnapshot(
    val publisherCount: Int,
    val trustedPublishers: Int,
    val catalogTitles: Long,
    val serveRunning: Boolean,
    val stremioUrl: String,
) {
    companion object {
        fun parse(json: String): SbHomeSnapshot {
            val o = JSONObject(json)
            return SbHomeSnapshot(
                publisherCount = o.optInt("publisher_count", 0),
                trustedPublishers = o.optInt("trusted_publishers", 0),
                catalogTitles = o.optLong("catalog_titles", 0L),
                serveRunning = o.optBoolean("serve_running", false),
                stremioUrl = o.optString("stremio_url"),
            )
        }
    }
}

private fun jniNullException(op: String): MvException {
    val msg = escapeJsonString("$op returned null from native core")
    return MvException("""{"domain":"mv","code":"E_JNI_NULL","kind":"runtime","detail":$msg,"retriable":false}""")
}

private fun initException(detail: String): MvException {
    val msg = escapeJsonString(detail)
    return MvException("""{"domain":"mv","code":"E_INIT","kind":"runtime","detail":$msg,"retriable":true}""")
}

private fun reqStr(op: String, raw: String?): String = raw ?: throw jniNullException(op)

private fun reqBytes(op: String, raw: ByteArray?): ByteArray = raw ?: throw jniNullException(op)

/**
 * Unwrap a JSON-serialized string returned by Rust `to_json(&String)`.
 * Handles both quoted JSON strings (`"hello\nworld"`) and raw strings.
 */
internal fun decodeJsonString(raw: String): String {
    val trimmed = raw.trim()
    if (trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"')) {
        return runCatching {
            JSONArray("[$trimmed]").getString(0)
        }.getOrElse { trimmed.substring(1, trimmed.length - 1) }
    }
    return trimmed
}

/**
 * JNI bridge + typed Kotlin facade to the MediaVault Rust core (`mv_android`).
 *
 * Package/class names MUST match the `#[no_mangle]` exports in
 * `crates/mv-android/src/jni.rs`: `Java_org_mediavault_core_MvAndroidCore_*`.
 * Failures throw [MvException] carrying `{domain, code, kind, detail, retriable}`.
 */
class MvAndroidCore(dataDir: String) {
    private var nativePtr: Long = 0 // opaque Rust sidecar (Option<Arc<MediaVaultCore>>)

    val isInitialized: Boolean
        get() = nativePtr != 0L

    init {
        if (dataDir.isBlank()) {
            throw initException("data directory path is blank")
        }
        val raw = nativeInit(dataDir)
        if (raw == null || nativePtr == 0L) {
            throw initException(
                "MediaVaultCore failed to initialize (result=${raw ?: "null"}, nativePtr=$nativePtr)"
            )
        }
    }

    private external fun nativeInit(dataDir: String): String?
    external fun nativeDrop()

    // config (A2)
    external fun nativeConfigGet(): String?
    external fun nativeConfigValidate(toml: String): String?
    external fun nativeConfigSave(toml: String): String?

    // identity (A3)
    external fun nativeIdentityExists(): String?
    external fun nativeIdentityCreate(): String?
    external fun nativeIdentityShow(): String?
    external fun nativeIdentityRotate(): String?
    external fun nativeIdentityRotationStatement(index: Long): String?
    external fun nativeIdentityBackup(passphrase: String): ByteArray?
    external fun nativeIdentityRestore(bytes: ByteArray, passphrase: String, confirmOverwrite: Boolean): String?

    // telegram (A4/A5 — staged login L1)
    external fun nativeTgStatus(): String?
    external fun nativeTgSetup(apiId: Long, apiHash: String): String?
    external fun nativeTgRequestCode(phone: String): String?
    external fun nativeTgSignIn(code: String): String?
    external fun nativeTgCheckPassword(password: String): String?
    external fun nativeTgLogout(): String?
    external fun nativeTgFetchLimits(): String?

    // telegram credential management + destination discovery (review 3.0 §5/§6)
    external fun nativeTelegramSettingsSnapshot(): String?
    external fun nativeTgUpdateCredentials(apiId: Long, apiHash: String): String?
    external fun nativeTgClearCredentials(): String?
    external fun nativeTgListChannels(): String?
    external fun nativeChannelAddDiscovered(kind: String, tgChannelId: Long, title: String, label: String): String?
    external fun nativeChannelCheckAccess(label: String): String?
    external fun nativeAiConfigTest(): String?
    external fun nativeAiSetKey(key: String): String?
    external fun nativeSettingsSnapshot(): String?
    external fun nativeSettingsUpdate(patchJson: String): String?

    // channels (A6)
    external fun nativeChannelAdd(kind: String, reference: String, byId: Long, label: String): String?
    external fun nativeChannelList(): String?
    external fun nativeChannelVerify(label: String): String?
    external fun nativeChannelRemove(label: String): String?
    external fun nativeChannelSetPolicy(policy: String, replicas: Long): String?
    external fun nativeRegistryUpdate(): String?

    // metadata (A7/A8)
    external fun nativeMetaParse(filename: String): String?
    external fun nativeAiExtract(filename: String, folder: String, hints: String): String?

    // SAF ingest (A9) + staging (A10)
    external fun nativeSafCopy(name: String, readFd: Int): String?
    external fun nativeStageAdd(path: String, metadataJson: String, reviewedAiMetaJson: String): String?

    // publish + jobs (A11)
    external fun nativePublishStart(releaseId: String): String?
    external fun nativeJobCancel(releaseId: String): String?
    external fun nativeJobRetry(releaseId: String): String?
    external fun nativeJobList(): String?
    external fun nativeJobGroupsSummary(): String?
    external fun nativeJobShow(releaseId: String): String?
    external fun nativeJobClean(): String?

    // staging (A12) + library (A13) + withdraw (A14) + nostr (A15) + directory (A16) + doctor (A17) + governor (A26)
    external fun nativeStagingClean(days: Long, dryRun: Boolean): String?
    external fun nativeLibraryList(): String?
    external fun nativeLibraryListPage(query: String, statusFilter: String, skip: Long, limit: Long): String?
    external fun nativeLibraryTitleGroupsPage(query: String, statusFilter: String, skip: Long, limit: Long): String?
    external fun nativeLibraryTitleEditions(titleId: String, statusFilter: String, skip: Long, limit: Long): String?
    external fun nativeReleaseShow(releaseId: String): String?
    external fun nativeCatalogStatus(): String?
    external fun nativeCatalogSnapshot(): String?
    external fun nativeWithdraw(releaseId: String): String?
    external fun nativeNostrPublish(): String?
    external fun nativeNostrStatus(): String?
    external fun nativeNostrStatusDetail(): String?
    external fun nativeNostrRelayOptions(): String?
    external fun nativeNostrRelayUpdate(mode: String, enabled: Boolean, rootRelays: String, relayPool: String, replacePool: Boolean): String?
    external fun nativeDirectoryPublish(): String?
    external fun nativeDirectoryStatus(): String?
    external fun nativeGovernorDiagnostics(): String?
    external fun nativeDoctor(): String?

    // ---------- Typed Kotlin facade (null-safe at JNI boundary) ----------

    fun configGet(): String = decodeJsonString(reqStr("nativeConfigGet", nativeConfigGet()))
    fun configValidate(toml: String): Boolean =
        reqStr("nativeConfigValidate", nativeConfigValidate(toml)).trim() == "true"
    fun configSave(toml: String): Boolean =
        reqStr("nativeConfigSave", nativeConfigSave(toml)).trim() == "true"

    fun identityExists(): Boolean =
        reqStr("nativeIdentityExists", nativeIdentityExists()).trim() == "true"
    fun identityCreate(): String = reqStr("nativeIdentityCreate", nativeIdentityCreate())
    fun identityShow(): String = reqStr("nativeIdentityShow", nativeIdentityShow())
    fun identityRotate(): String = reqStr("nativeIdentityRotate", nativeIdentityRotate())
    fun identityRotationStatement(index: Long): String =
        decodeJsonString(reqStr("nativeIdentityRotationStatement", nativeIdentityRotationStatement(index)))
    fun identityBackup(passphrase: String): ByteArray =
        reqBytes("nativeIdentityBackup", nativeIdentityBackup(passphrase))
    fun identityRestore(bytes: ByteArray, passphrase: String, confirmOverwrite: Boolean = false): String =
        reqStr("nativeIdentityRestore", nativeIdentityRestore(bytes, passphrase, confirmOverwrite))

    fun tgStatus(): String = reqStr("nativeTgStatus", nativeTgStatus())
    fun tgSetup(apiId: Long, apiHash: String): Boolean =
        reqStr("nativeTgSetup", nativeTgSetup(apiId, apiHash)).trim() == "true"
    fun tgRequestCode(phone: String): Boolean =
        reqStr("nativeTgRequestCode", nativeTgRequestCode(phone)).trim() == "true"
    /** Returns "Authenticated" or "PasswordRequired" (decoded from JSON string). */
    fun tgSignIn(code: String): String = decodeJsonString(reqStr("nativeTgSignIn", nativeTgSignIn(code)))
    fun tgCheckPassword(password: String): Boolean =
        reqStr("nativeTgCheckPassword", nativeTgCheckPassword(password)).trim() == "true"
    fun tgLogout(): Boolean = reqStr("nativeTgLogout", nativeTgLogout()).trim() == "true"
    fun tgFetchLimits(): String = reqStr("nativeTgFetchLimits", nativeTgFetchLimits())

    /** Review 3.0 §5.4: safe credential/session state (no network, no secrets). */
    fun telegramSettingsSnapshot(): TgSettingsSnapshot =
        TgSettingsSnapshot.parse(reqStr("nativeTelegramSettingsSnapshot", nativeTelegramSettingsSnapshot()))

    /** §5.4: replace credentials; blank [apiHash] preserves the stored secret. */
    fun tgUpdateCredentials(apiId: Long, apiHash: String): Boolean =
        reqStr("nativeTgUpdateCredentials", nativeTgUpdateCredentials(apiId, apiHash)).trim() == "true"

    /** §5.4: explicit credential removal (distinct from [tgLogout]). */
    fun tgClearCredentials(): Boolean =
        reqStr("nativeTgClearCredentials", nativeTgClearCredentials()).trim() == "true"

    /** §6.3: enumerate the account's Telegram channels for destination discovery. */
    fun tgListChannels(): List<TgChannelInfo> {
        val arr = JSONArray(reqStr("nativeTgListChannels", nativeTgListChannels()))
        return (0 until arr.length()).map { i ->
            val o = arr.getJSONObject(i)
            TgChannelInfo(
                tgChannelId = o.optLong("tg_channel_id", 0L),
                title = o.optString("title"),
                username = o.optString("username").takeIf { o.has("username") && !o.isNull("username") },
                peerType = o.optString("peer_type", "broadcast"),
                canPostHint = o.optBoolean("can_post_hint", false),
            )
        }
    }

    /** §6.3: save a discovered channel by internal Telegram id. */
    fun channelAddDiscovered(kind: String, tgChannelId: Long, title: String? = null, label: String? = null): String =
        reqStr(
            "nativeChannelAddDiscovered",
            nativeChannelAddDiscovered(kind, tgChannelId, title.orEmpty(), label.orEmpty()),
        )

    /** §6.4: real server-side write-permission check for a destination. */
    fun channelCheckAccess(label: String): ChannelAccessInfo {
        val o = JSONObject(reqStr("nativeChannelCheckAccess", nativeChannelCheckAccess(label)))
        return ChannelAccessInfo(
            label = o.optString("label"),
            accessible = o.optBoolean("accessible", false),
            canPost = o.optBoolean("can_post", false),
            checkedAt = o.optString("checked_at"),
        )
    }

    /** Follow-up audit §6.1: revisioned typed settings snapshot. */
    fun settingsSnapshot(): SettingsSnapshot =
        SettingsSnapshot.parse(reqStr("nativeSettingsSnapshot", nativeSettingsSnapshot()))

    /**
     * Follow-up2 audit §4 P1.1: the revision is REQUIRED in every patch —
     * Rust rejects stale/missing revisions (no silent lost updates).
     */
    fun settingsUpdate(patch: JSONObject, revision: Long): SettingsSnapshot {
        val payload = JSONObject().put("values", patch).put("revision", revision)
        return SettingsSnapshot.parse(
            reqStr("nativeSettingsUpdate", nativeSettingsUpdate(payload.toString())),
        )
    }

    /**
     * Follow-up2 audit §4 P1.3: ONE logical save — the secret and the patch
     * are applied, validated and written atomically in Rust. [secretKind] is
     * "ai_key" (MediaVault) or "lan_token" (StreamBridge); a blank value
     * CLEARS the secret (explicit Remove action).
     */
    fun settingsUpdateWithSecrets(
        patch: JSONObject,
        revision: Long,
        secretKind: String? = null,
        secretValue: String? = null,
    ): SettingsSnapshot {
        val payload = JSONObject().put("values", patch).put("revision", revision)
        if (secretKind != null && secretValue != null) {
            payload.put(
                "secret",
                JSONObject().put("kind", secretKind).put("value", secretValue),
            )
        }
        return SettingsSnapshot.parse(
            reqStr("nativeSettingsUpdate", nativeSettingsUpdate(payload.toString())),
        )
    }

    /** Follow-up audit §6.1: EXPLICIT secret action — blank clears the key. */
    fun aiSetKey(key: String): Boolean =
        reqStr("nativeAiSetKey", nativeAiSetKey(key)).trim() == "true"

    /** Follow-up2 30.3: Nostr relay topology options (app vs user). */
    fun nostrRelayOptions(): NostrRelayOptions =
        NostrRelayOptions.parse(reqStr("nativeNostrRelayOptions", nativeNostrRelayOptions()))

    /** 30.4 §3.1/§3.3: set topology — "app" restores built-ins; "user" persists [rootRelays] (+ optional shard pool).
     *  When [replacePool] is true, [relayPool] replaces the stored shard pool even when empty (explicit clear). */
    fun nostrRelayUpdate(
        mode: String,
        enabled: Boolean,
        rootRelays: List<String>,
        relayPool: List<String> = emptyList(),
        replacePool: Boolean = false,
    ): NostrRelayOptions {
        val rootsJson = serializeRelayListJson(rootRelays)
        val poolJson = serializeRelayListJson(relayPool)
        return NostrRelayOptions.parse(
            reqStr(
                "nativeNostrRelayUpdate",
                nativeNostrRelayUpdate(mode, enabled, rootsJson, poolJson, replacePool),
            ),
        )
    }

    /** §7.3: AI provider connection test (Settings → Metadata). */
    fun aiConfigTest(): AiTestResult {
        val o = JSONObject(reqStr("nativeAiConfigTest", nativeAiConfigTest()))
        return AiTestResult(ok = o.optBoolean("ok", false), detail = o.optString("detail"))
    }

    fun channelAdd(
        kind: String,
        reference: String,
        byId: Long? = null,
        label: String? = null,
    ): String = reqStr(
        "nativeChannelAdd",
        nativeChannelAdd(kind, reference, byId ?: 0L, label.orEmpty()),
    )

    fun channelList(): String = reqStr("nativeChannelList", nativeChannelList())
    fun channelVerify(label: String): Boolean =
        reqStr("nativeChannelVerify", nativeChannelVerify(label)).trim() == "true"
    fun channelRemove(label: String): Boolean =
        reqStr("nativeChannelRemove", nativeChannelRemove(label)).trim() == "true"
    fun channelSetPolicy(policy: String, replicas: Long): Boolean =
        reqStr("nativeChannelSetPolicy", nativeChannelSetPolicy(policy, replicas)).trim() == "true"

    fun registryUpdate(): String = reqStr("nativeRegistryUpdate", nativeRegistryUpdate())

    fun metaParse(filename: String): String =
        decodeJsonString(reqStr("nativeMetaParse", nativeMetaParse(filename)))
    fun aiExtract(filename: String, folder: String = "", hints: String = ""): String =
        decodeJsonString(reqStr("nativeAiExtract", nativeAiExtract(filename, folder, hints)))

    /**
     * Copies a SAF document via [ParcelFileDescriptor.detachFd]. Ownership of
     * the fd transfers to Rust (`File::from_raw_fd`), so the caller must NOT
     * close [pfd] after calling this method.
     */
    fun safCopy(name: String, pfd: ParcelFileDescriptor): SafCopyResult {
        val raw = reqStr("nativeSafCopy", nativeSafCopy(name, pfd.detachFd()))
        val obj = JSONObject(raw)
        return SafCopyResult(
            path = obj.getString("path"),
            size = obj.getLong("size"),
            sha256 = obj.getString("sha256"),
        )
    }

    fun stageAdd(path: String, metadataJson: String? = null, reviewedAiMetaJson: String? = null): String =
        reqStr("nativeStageAdd", nativeStageAdd(path, metadataJson.orEmpty(), reviewedAiMetaJson.orEmpty()))

    fun publishStart(releaseId: String? = null): String =
        reqStr("nativePublishStart", nativePublishStart(releaseId.orEmpty()))

    fun jobCancel(releaseId: String): Boolean =
        reqStr("nativeJobCancel", nativeJobCancel(releaseId)).trim() == "true"
    fun jobRetry(releaseId: String): Boolean =
        reqStr("nativeJobRetry", nativeJobRetry(releaseId)).trim() == "true"
    fun jobList(): String = reqStr("nativeJobList", nativeJobList())
    /** 30.4 §5.4: SQL-joined job groups with release title/status only for active job release IDs. */
    fun jobGroupsSummary(): List<MvJobGroupSummary> =
        MvJobGroupSummary.parseList(reqStr("nativeJobGroupsSummary", nativeJobGroupsSummary()))
    fun jobShow(releaseId: String): String = reqStr("nativeJobShow", nativeJobShow(releaseId))
    fun jobClean(): Int = reqStr("nativeJobClean", nativeJobClean()).trim().toIntOrNull() ?: 0

    fun stagingClean(days: Long, dryRun: Boolean): String =
        reqStr("nativeStagingClean", nativeStagingClean(days, dryRun))
    fun libraryList(): String = reqStr("nativeLibraryList", nativeLibraryList())

    /** Follow-up2 audit §6 P1.1: paged + filtered MediaVault Library query. */
    fun libraryListPage(
        query: String = "",
        statusFilter: String = "",
        skip: Long = 0L,
        limit: Long = 100L,
    ): MvLibraryPage =
        MvLibraryPage.parse(reqStr("nativeLibraryListPage", nativeLibraryListPage(query, statusFilter, skip, limit)))

    /** 30.8 audit: title-group paginated MediaVault Library query. */
    fun libraryTitleGroupsPage(
        query: String = "",
        statusFilter: String = "",
        skip: Long = 0L,
        limit: Long = 50L,
    ): MvTitleGroupPage =
        MvTitleGroupPage.parse(
            reqStr("nativeLibraryTitleGroupsPage", nativeLibraryTitleGroupsPage(query, statusFilter, skip, limit)),
        )

    /** 30.8 audit: lazy-loaded paginated editions for one title group. */
    fun libraryTitleEditions(
        titleId: String,
        statusFilter: String = "",
        skip: Long = 0L,
        limit: Long = 50L,
    ): MvTitleEditionPage =
        MvTitleEditionPage.parse(
            reqStr("nativeLibraryTitleEditions", nativeLibraryTitleEditions(titleId, statusFilter, skip, limit)),
        )
    fun releaseShow(releaseId: String): String = reqStr("nativeReleaseShow", nativeReleaseShow(releaseId))
    fun catalogStatus(): String = reqStr("nativeCatalogStatus", nativeCatalogStatus())
    fun catalogSnapshot(): String = decodeJsonString(reqStr("nativeCatalogSnapshot", nativeCatalogSnapshot()))
    fun withdraw(releaseId: String): Boolean =
        reqStr("nativeWithdraw", nativeWithdraw(releaseId)).trim() == "true"
    fun nostrPublish(): String = reqStr("nativeNostrPublish", nativeNostrPublish())
    fun nostrStatus(): String = reqStr("nativeNostrStatus", nativeNostrStatus())
    fun nostrStatusDetail(): String = reqStr("nativeNostrStatusDetail", nativeNostrStatusDetail())
    fun directoryPublish(): String =
        decodeJsonString(reqStr("nativeDirectoryPublish", nativeDirectoryPublish()))
    fun directoryStatus(): String = reqStr("nativeDirectoryStatus", nativeDirectoryStatus())
    fun governorDiagnostics(): String =
        reqStr("nativeGovernorDiagnostics", nativeGovernorDiagnostics())
    fun doctor(): String = reqStr("nativeDoctor", nativeDoctor())

    companion object {
        init {
            System.loadLibrary("mv_android")
        }
    }
}

/** Consumer core (StreamBridge). Same JSON/JNI contract as [MvAndroidCore]. */
class SbAndroidCore(dataDir: String) {
    private var nativePtr: Long = 0

    val isInitialized: Boolean
        get() = nativePtr != 0L

    init {
        if (dataDir.isBlank()) {
            throw initException("data directory path is blank")
        }
        val raw = nativeInit(dataDir)
        if (raw == null || nativePtr == 0L) {
            throw initException(
                "StreamBridgeCore failed to initialize (result=${raw ?: "null"}, nativePtr=$nativePtr)"
            )
        }
    }

    private external fun nativeInit(dataDir: String): String?
    external fun nativeDrop()

    external fun nativeConfigGet(): String?
    external fun nativeConfigValidate(toml: String): String?
    external fun nativeConfigSave(toml: String): String?
    external fun nativeTgStatus(): String?
    external fun nativeTgSetup(apiId: Long, apiHash: String): String?
    external fun nativeTgRequestCode(phone: String): String?
    external fun nativeTgSignIn(code: String): String?
    external fun nativeTgCheckPassword(password: String): String?
    external fun nativeTgLogout(): String?
    external fun nativeTelegramSettingsSnapshot(): String?
    external fun nativeTgUpdateCredentials(apiId: Long, apiHash: String): String?
    external fun nativeTgClearCredentials(): String?

    // publishers (A18) + discovery/sync (A19)
    external fun nativePublisherImport(envelope: ByteArray): String?
    external fun nativePublisherShow(publisherId: String): String?
    external fun nativeSyncPublisher(publisherId: String): String?
    external fun nativePublisherList(): String?
    external fun nativePublisherVerify(publisherId: String): String?
    external fun nativePublisherRemove(publisherId: String): String?
    external fun nativeDiscoverNow(): String?
    external fun nativeDiscoverStart(): String?
    external fun nativeDiscoverStatus(operationId: Long): String?
    external fun nativeDiscoverCancel(operationId: Long): String?

    // serve (A20) + catalog (A21) + integrity (A22) + cache (A23) + telemetry (A24) + doctor (A25)
    external fun nativeServeStart(port: Long): String?
    external fun nativeServeStop(): String?
    external fun nativeServeStatus(): String?
    external fun nativeStremioTest(): String?
    external fun nativeCatalogList(kind: String, skip: Long): String?
    external fun nativeCatalogTitles(kind: String, skip: Long, sort: String): String?
    external fun nativeCatalogTitlesPage(kind: String, skip: Long, query: String, sort: String): String?
    external fun nativeCatalogSearch(q: String): String?
    external fun nativeTitleDetail(titleId: String): String?
    external fun nativeStreamUrl(kind: String, id: String): String?
    external fun nativeStreamUrlForRelease(releaseId: String, loopbackOnly: Boolean): String?
    external fun nativeVerifyRelease(releaseId: String): String?
    external fun nativeCacheStatus(): String?
    external fun nativeCacheClear(): String?
    external fun nativeCacheReindex(): String?
    external fun nativeTelemetry(): String?
    external fun nativeDoctor(): String?
    external fun nativePlaybackConfig(): String?
    external fun nativeNostrStatusDetail(): String?
    external fun nativeLanSetToken(token: String): String?
    external fun nativeSettingsSnapshot(): String?
    external fun nativeSettingsUpdate(patchJson: String): String?
    external fun nativeNostrRelayOptions(): String?
    external fun nativeNostrRelayUpdate(mode: String, enabled: Boolean, rootRelays: String, relayPool: String, replacePool: Boolean): String?
    external fun nativeDirectoryStatus(): String?
    external fun nativeHomeSnapshot(): String?

    // ---------- Typed Kotlin facade (null-safe at JNI boundary) ----------

    fun configGet(): String = decodeJsonString(reqStr("nativeConfigGet", nativeConfigGet()))
    fun configValidate(toml: String): Boolean =
        reqStr("nativeConfigValidate", nativeConfigValidate(toml)).trim() == "true"
    fun configSave(toml: String): Boolean =
        reqStr("nativeConfigSave", nativeConfigSave(toml)).trim() == "true"

    fun tgStatus(): String = reqStr("nativeTgStatus", nativeTgStatus())
    fun tgSetup(apiId: Long, apiHash: String): Boolean =
        reqStr("nativeTgSetup", nativeTgSetup(apiId, apiHash)).trim() == "true"
    fun tgRequestCode(phone: String): Boolean =
        reqStr("nativeTgRequestCode", nativeTgRequestCode(phone)).trim() == "true"
    /** Returns "Authenticated" or "PasswordRequired" (decoded from JSON string). */
    fun tgSignIn(code: String): String = decodeJsonString(reqStr("nativeTgSignIn", nativeTgSignIn(code)))
    fun tgCheckPassword(password: String): Boolean =
        reqStr("nativeTgCheckPassword", nativeTgCheckPassword(password)).trim() == "true"
    fun tgLogout(): Boolean = reqStr("nativeTgLogout", nativeTgLogout()).trim() == "true"

    /** Review 3.0 §5.4: safe credential/session state (no network, no secrets). */
    fun telegramSettingsSnapshot(): TgSettingsSnapshot =
        TgSettingsSnapshot.parse(reqStr("nativeTelegramSettingsSnapshot", nativeTelegramSettingsSnapshot()))

    /** §5.4: replace credentials; blank [apiHash] preserves the stored secret. */
    fun tgUpdateCredentials(apiId: Long, apiHash: String): Boolean =
        reqStr("nativeTgUpdateCredentials", nativeTgUpdateCredentials(apiId, apiHash)).trim() == "true"

    /** §5.4: explicit credential removal (distinct from [tgLogout]). */
    fun tgClearCredentials(): Boolean =
        reqStr("nativeTgClearCredentials", nativeTgClearCredentials()).trim() == "true"

    fun publisherImport(envelope: ByteArray): String =
        reqStr("nativePublisherImport", nativePublisherImport(envelope))
    fun publisherList(): String = reqStr("nativePublisherList", nativePublisherList())
    fun publisherVerify(publisherId: String): String =
        reqStr("nativePublisherVerify", nativePublisherVerify(publisherId))
    fun publisherRemove(publisherId: String): Boolean =
        reqStr("nativePublisherRemove", nativePublisherRemove(publisherId)).trim() == "true"
    fun discoverNow(): String = reqStr("nativeDiscoverNow", nativeDiscoverNow())

    /** Follow-up audit §2: start (or focus) the incremental discovery operation. */
    fun discoverStart(): DiscoverStart {
        val o = JSONObject(reqStr("nativeDiscoverStart", nativeDiscoverStart()))
        return DiscoverStart(
            operationId = o.optLong("operation_id", 0L),
            started = o.optBoolean("started", false),
        )
    }

    /** §2: typed progress snapshot; [operationId] = 0 reads the latest operation. */
    fun discoverStatus(operationId: Long = 0L): DiscoveryProgress {
        val o = JSONObject(reqStr("nativeDiscoverStatus", nativeDiscoverStatus(operationId)))
        return DiscoveryProgress(
            operationId = o.optLong("operation_id", 0L),
            phase = o.optString("phase", "idle"),
            totalPublishers = o.optInt("total_publishers", 0),
            completedPublishers = o.optInt("completed_publishers", 0),
            currentPublisher = o.optString("current_publisher"),
            recordsSeen = o.optInt("records_seen", 0),
            accepted = o.optInt("accepted", 0),
            appliedUpdates = o.optInt("applied_updates", 0),
            publishersFailed = o.optInt("publishers_failed", 0),
            stale = o.optInt("stale", 0),
            lastError = o.optString("last_error").takeIf { !o.isNull("last_error") },
            finished = o.optBoolean("finished", false),
            publishersChanged = o.optBoolean("publishers_changed", false),
            cancelling = o.optBoolean("cancelling", false),
            finalReport = o.optJSONObject("final_report"),
        )
    }

    /** §2: request cancellation of the active discovery operation. */
    fun discoverCancel(operationId: Long): Boolean =
        reqStr("nativeDiscoverCancel", nativeDiscoverCancel(operationId)).trim() == "true"

    /** §7.2: Publisher Details (`Publisher Show` parity). */
    fun publisherShow(publisherId: String): PublisherDetail {
        val o = JSONObject(reqStr("nativePublisherShow", nativePublisherShow(publisherId)))
        return PublisherDetail(
            publisherId = o.optString("publisher_id"),
            displayName = o.optString("display_name").takeIf { !o.isNull("display_name") },
            mode = o.optString("mode"),
            status = o.optString("status"),
            trust = o.optBoolean("trust", false),
            lastSeq = o.optLong("last_seq", -1L).takeIf { !o.isNull("last_seq") && o.optLong("last_seq", -1L) >= 0 },
            catalogTitles = o.optLong("catalog_titles", 0L),
            lastSyncAt = o.optString("last_sync_at").takeIf { !o.isNull("last_sync_at") },
            allowlisted = o.optBoolean("allowlisted", true),
        )
    }

    /** §7.2: sync one publisher (`sync --publisher` parity). */
    fun syncPublisher(publisherId: String): String =
        reqStr("nativeSyncPublisher", nativeSyncPublisher(publisherId))

    /** Follow-up audit §6.1: revisioned typed settings snapshot (StreamBridge). */
    fun settingsSnapshot(): SettingsSnapshot =
        SettingsSnapshot.parse(reqStr("nativeSettingsSnapshot", nativeSettingsSnapshot()))

    /** Follow-up2 audit §4 P1.1: revision REQUIRED in every typed patch. */
    fun settingsUpdate(patch: JSONObject, revision: Long): SettingsSnapshot {
        val payload = JSONObject().put("values", patch).put("revision", revision)
        return SettingsSnapshot.parse(
            reqStr("nativeSettingsUpdate", nativeSettingsUpdate(payload.toString())),
        )
    }

    /** §4 P1.3: single logical save incl. an optional secret ("lan_token"). */
    fun settingsUpdateWithSecrets(
        patch: JSONObject,
        revision: Long,
        secretKind: String? = null,
        secretValue: String? = null,
    ): SettingsSnapshot {
        val payload = JSONObject().put("values", patch).put("revision", revision)
        if (secretKind != null && secretValue != null) {
            payload.put(
                "secret",
                JSONObject().put("kind", secretKind).put("value", secretValue),
            )
        }
        return SettingsSnapshot.parse(
            reqStr("nativeSettingsUpdate", nativeSettingsUpdate(payload.toString())),
        )
    }

    /** Follow-up audit §6.1: EXPLICIT secret action — blank clears the token. */
    fun lanSetToken(token: String): Boolean =
        reqStr("nativeLanSetToken", nativeLanSetToken(token)).trim() == "true"

    /** Follow-up2 30.3: Nostr relay topology options (app vs user). */
    fun nostrRelayOptions(): NostrRelayOptions =
        NostrRelayOptions.parse(reqStr("nativeNostrRelayOptions", nativeNostrRelayOptions()))

    /** 30.4 §3.1: set topology — "app" restores built-ins; "user" persists [rootRelays]. */
    fun nostrRelayUpdate(
        mode: String,
        enabled: Boolean,
        rootRelays: List<String>,
        relayPool: List<String> = emptyList(),
        replacePool: Boolean = false,
    ): NostrRelayOptions {
        val rootsJson = serializeRelayListJson(rootRelays)
        val poolJson = serializeRelayListJson(relayPool)
        return NostrRelayOptions.parse(
            reqStr(
                "nativeNostrRelayUpdate",
                nativeNostrRelayUpdate(mode, enabled, rootsJson, poolJson, replacePool),
            ),
        )
    }

    /** §7.2: Nostr discovery status for StreamBridge. */
    fun nostrStatusDetail(): String = reqStr("nativeNostrStatusDetail", nativeNostrStatusDetail())

    /** §7.2: directory status for StreamBridge. */
    fun directoryStatus(): String = reqStr("nativeDirectoryStatus", nativeDirectoryStatus())

    /** §10.4: aggregate snapshot for home/settings summaries (one FFI call). */
    fun homeSnapshot(): SbHomeSnapshot =
        SbHomeSnapshot.parse(reqStr("nativeHomeSnapshot", nativeHomeSnapshot()))

    fun serveStart(port: Long = 0L): String = reqStr("nativeServeStart", nativeServeStart(port))
    fun serveStop(): Boolean = reqStr("nativeServeStop", nativeServeStop()).trim() == "true"
    fun serveStatus(): String = reqStr("nativeServeStatus", nativeServeStatus())
    fun serveStatusInfo(): ServeStatusInfo {
        val o = JSONObject(serveStatus())
        return ServeStatusInfo(
            running = o.optBoolean("running", false),
            bind = o.optString("bind", "127.0.0.1"),
            port = o.optInt("port", 9750),
            stremioUrl = o.optString("stremio_url", "http://127.0.0.1:9750/stremio/manifest.json"),
            lan = o.optBoolean("lan", false),
        )
    }

    fun stremioTest(): String = reqStr("nativeStremioTest", nativeStremioTest())
    fun catalogList(kind: String, skip: Long = 0L): String =
        reqStr("nativeCatalogList", nativeCatalogList(kind, skip))

    /** Follow-up2 audit §5 P1.1: one row per logical TITLE (Library cards). */
    /** audit §4.2: sort applied SERVER-SIDE (title|year|quality|size|publisher). */
    fun catalogTitles(kind: String, skip: Long = 0L, sort: String = "title"): List<SbCatalogTitle> =
        SbCatalogTitle.parseList(reqStr("nativeCatalogTitles", nativeCatalogTitles(kind, skip, sort)))

    /** 30.4 §6.3/§6.4: paged, kind-aware title browse & search with real aggregates. */
    fun catalogTitlesPage(kind: String, skip: Long = 0L, query: String = "", sort: String = "title"): SbCatalogTitlePage =
        SbCatalogTitlePage.parse(
            reqStr("nativeCatalogTitlesPage", nativeCatalogTitlesPage(kind, skip, query, sort)),
        )
    fun catalogSearch(q: String): String = reqStr("nativeCatalogSearch", nativeCatalogSearch(q))
    fun titleDetail(titleId: String): String = reqStr("nativeTitleDetail", nativeTitleDetail(titleId))
    fun streamUrl(kind: String, id: String): String =
        decodeJsonString(reqStr("nativeStreamUrl", nativeStreamUrl(kind, id)))
    fun streamUrlForRelease(releaseId: String, loopbackOnly: Boolean = true): String =
        decodeJsonString(reqStr("nativeStreamUrlForRelease", nativeStreamUrlForRelease(releaseId, loopbackOnly)))
    fun verifyRelease(releaseId: String): String =
        reqStr("nativeVerifyRelease", nativeVerifyRelease(releaseId))
    fun cacheStatus(): String = reqStr("nativeCacheStatus", nativeCacheStatus())
    fun cacheClear(): Boolean = reqStr("nativeCacheClear", nativeCacheClear()).trim() == "true"
    fun cacheReindex(): Boolean = reqStr("nativeCacheReindex", nativeCacheReindex()).trim() == "true"
    fun telemetry(): String = reqStr("nativeTelemetry", nativeTelemetry())
    fun doctor(): String = reqStr("nativeDoctor", nativeDoctor())
    fun playbackConfig(): String = reqStr("nativePlaybackConfig", nativePlaybackConfig())

    companion object {
        init {
            System.loadLibrary("mv_android")
        }
    }
}
