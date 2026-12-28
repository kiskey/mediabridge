package org.mediavault.core

import android.os.ParcelFileDescriptor
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.shared.MvException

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

    init {
        nativeInit(dataDir)
    }

    private external fun nativeInit(dataDir: String): String
    external fun nativeDrop()

    // config (A2)
    external fun nativeConfigGet(): String
    external fun nativeConfigValidate(toml: String): String
    external fun nativeConfigSave(toml: String): String

    // identity (A3)
    external fun nativeIdentityExists(): String
    external fun nativeIdentityCreate(): String
    external fun nativeIdentityShow(): String
    external fun nativeIdentityRotate(): String
    external fun nativeIdentityBackup(passphrase: String): ByteArray
    external fun nativeIdentityRestore(bytes: ByteArray, passphrase: String): String

    // telegram (A4/A5 — staged login L1)
    external fun nativeTgStatus(): String
    external fun nativeTgSetup(apiId: Long, apiHash: String): String
    external fun nativeTgRequestCode(phone: String): String
    external fun nativeTgSignIn(code: String): String
    external fun nativeTgCheckPassword(password: String): String
    external fun nativeTgLogout(): String
    external fun nativeTgFetchLimits(): String

    // channels (A6)
    external fun nativeChannelAdd(kind: String, reference: String, byId: Long, label: String): String
    external fun nativeChannelList(): String
    external fun nativeChannelVerify(label: String): String
    external fun nativeChannelRemove(label: String): String
    external fun nativeChannelSetPolicy(policy: String, replicas: Long): String
    external fun nativeRegistryUpdate(): String

    // metadata (A7/A8)
    external fun nativeMetaParse(filename: String): String
    external fun nativeAiExtract(filename: String, folder: String, hints: String): String

    // SAF ingest (A9) + staging (A10)
    external fun nativeSafCopy(name: String, readFd: Int): String
    external fun nativeStageAdd(path: String, metadataJson: String): String

    // publish + jobs (A11)
    external fun nativePublishStart(releaseId: String): String
    external fun nativeJobCancel(releaseId: String): String
    external fun nativeJobRetry(releaseId: String): String
    external fun nativeJobList(): String
    external fun nativeJobShow(releaseId: String): String
    external fun nativeJobClean(): String

    // staging (A12) + library (A13) + withdraw (A14) + nostr (A15) + directory (A16) + doctor (A17) + governor (A26)
    external fun nativeStagingClean(days: Long, dryRun: Boolean): String
    external fun nativeLibraryList(): String
    external fun nativeReleaseShow(releaseId: String): String
    external fun nativeCatalogStatus(): String
    external fun nativeCatalogSnapshot(): String
    external fun nativeWithdraw(releaseId: String): String
    external fun nativeNostrPublish(): String
    external fun nativeNostrStatus(): String
    external fun nativeNostrStatusDetail(): String
    external fun nativeDirectoryPublish(): String
    external fun nativeDirectoryStatus(): String
    external fun nativeGovernorDiagnostics(): String
    external fun nativeDoctor(): String

    // ---------- Typed Kotlin facade (fixes B-1) ----------

    fun configGet(): String = decodeJsonString(nativeConfigGet())
    fun configValidate(toml: String): Boolean = nativeConfigValidate(toml).trim() == "true"
    fun configSave(toml: String): Boolean = nativeConfigSave(toml).trim() == "true"

    fun identityExists(): Boolean = nativeIdentityExists().trim() == "true"
    fun identityCreate(): String = nativeIdentityCreate()
    fun identityShow(): String = nativeIdentityShow()
    fun identityRotate(): String = nativeIdentityRotate()
    fun identityBackup(passphrase: String): ByteArray = nativeIdentityBackup(passphrase)
    fun identityRestore(bytes: ByteArray, passphrase: String): String =
        nativeIdentityRestore(bytes, passphrase)

    fun tgStatus(): String = nativeTgStatus()
    fun tgSetup(apiId: Long, apiHash: String): Boolean = nativeTgSetup(apiId, apiHash).trim() == "true"
    fun tgRequestCode(phone: String): Boolean = nativeTgRequestCode(phone).trim() == "true"
    /** Returns "Authenticated" or "PasswordRequired" (decoded from JSON string). */
    fun tgSignIn(code: String): String = decodeJsonString(nativeTgSignIn(code))
    fun tgCheckPassword(password: String): Boolean = nativeTgCheckPassword(password).trim() == "true"
    fun tgLogout(): Boolean = nativeTgLogout().trim() == "true"
    fun tgFetchLimits(): String = nativeTgFetchLimits()

    fun channelAdd(
        kind: String,
        reference: String,
        byId: Long? = null,
        label: String? = null,
    ): String = nativeChannelAdd(kind, reference, byId ?: 0L, label.orEmpty())

    fun channelList(): String = nativeChannelList()
    fun channelVerify(label: String): Boolean = nativeChannelVerify(label).trim() == "true"
    fun channelRemove(label: String): Boolean = nativeChannelRemove(label).trim() == "true"
    fun channelSetPolicy(policy: String, replicas: Long): Boolean =
        nativeChannelSetPolicy(policy, replicas).trim() == "true"

    fun registryUpdate(): String = nativeRegistryUpdate()

    fun metaParse(filename: String): String = decodeJsonString(nativeMetaParse(filename))
    fun aiExtract(filename: String, folder: String = "", hints: String = ""): String =
        decodeJsonString(nativeAiExtract(filename, folder, hints))

    /**
     * Copies a SAF document via [ParcelFileDescriptor.detachFd]. Ownership of
     * the fd transfers to Rust (`File::from_raw_fd`), so the caller must NOT
     * close [pfd] after calling this method.
     */
    fun safCopy(name: String, pfd: ParcelFileDescriptor): SafCopyResult {
        val raw = nativeSafCopy(name, pfd.detachFd())
        val obj = JSONObject(raw)
        return SafCopyResult(
            path = obj.getString("path"),
            size = obj.getLong("size"),
            sha256 = obj.getString("sha256"),
        )
    }

    fun stageAdd(path: String, metadataJson: String? = null): String =
        nativeStageAdd(path, metadataJson.orEmpty())

    fun publishStart(releaseId: String? = null): String =
        nativePublishStart(releaseId.orEmpty())

    fun jobCancel(releaseId: String): Boolean = nativeJobCancel(releaseId).trim() == "true"
    fun jobRetry(releaseId: String): Boolean = nativeJobRetry(releaseId).trim() == "true"
    fun jobList(): String = nativeJobList()
    fun jobShow(releaseId: String): String = nativeJobShow(releaseId)
    fun jobClean(): Int = nativeJobClean().trim().toIntOrNull() ?: 0

    fun stagingClean(days: Long, dryRun: Boolean): String = nativeStagingClean(days, dryRun)
    fun libraryList(): String = nativeLibraryList()
    fun releaseShow(releaseId: String): String = nativeReleaseShow(releaseId)
    fun catalogStatus(): String = nativeCatalogStatus()
    fun catalogSnapshot(): String = decodeJsonString(nativeCatalogSnapshot())
    fun withdraw(releaseId: String): Boolean = nativeWithdraw(releaseId).trim() == "true"
    fun nostrPublish(): String = nativeNostrPublish()
    fun nostrStatus(): String = nativeNostrStatus()
    fun nostrStatusDetail(): String = nativeNostrStatusDetail()
    fun directoryPublish(): String = decodeJsonString(nativeDirectoryPublish())
    fun directoryStatus(): String = nativeDirectoryStatus()
    fun governorDiagnostics(): String = nativeGovernorDiagnostics()
    fun doctor(): String = nativeDoctor()

    companion object {
        init {
            System.loadLibrary("mv_android")
        }
    }
}

/** Consumer core (StreamBridge). Same JSON/JNI contract as [MvAndroidCore]. */
class SbAndroidCore(dataDir: String) {
    private var nativePtr: Long = 0

    init {
        nativeInit(dataDir)
    }

    private external fun nativeInit(dataDir: String): String
    external fun nativeDrop()

    external fun nativeConfigGet(): String
    external fun nativeConfigValidate(toml: String): String
    external fun nativeConfigSave(toml: String): String
    external fun nativeTgStatus(): String
    external fun nativeTgSetup(apiId: Long, apiHash: String): String
    external fun nativeTgRequestCode(phone: String): String
    external fun nativeTgSignIn(code: String): String
    external fun nativeTgCheckPassword(password: String): String
    external fun nativeTgLogout(): String

    // publishers (A18) + discovery/sync (A19)
    external fun nativePublisherImport(envelope: ByteArray): String
    external fun nativePublisherList(): String
    external fun nativePublisherVerify(publisherId: String): String
    external fun nativePublisherRemove(publisherId: String): String
    external fun nativeDiscoverNow(): String

    // serve (A20) + catalog (A21) + integrity (A22) + cache (A23) + telemetry (A24) + doctor (A25)
    external fun nativeServeStart(port: Long): String
    external fun nativeServeStop(): String
    external fun nativeServeStatus(): String
    external fun nativeStremioTest(): String
    external fun nativeCatalogList(kind: String, skip: Long): String
    external fun nativeCatalogSearch(q: String): String
    external fun nativeTitleDetail(titleId: String): String
    external fun nativeStreamUrl(kind: String, id: String): String
    external fun nativeVerifyRelease(releaseId: String): String
    external fun nativeCacheStatus(): String
    external fun nativeCacheClear(): String
    external fun nativeCacheReindex(): String
    external fun nativeTelemetry(): String
    external fun nativeDoctor(): String

    // ---------- Typed Kotlin facade (fixes B-1) ----------

    fun configGet(): String = decodeJsonString(nativeConfigGet())
    fun configValidate(toml: String): Boolean = nativeConfigValidate(toml).trim() == "true"
    fun configSave(toml: String): Boolean = nativeConfigSave(toml).trim() == "true"

    fun tgStatus(): String = nativeTgStatus()
    fun tgSetup(apiId: Long, apiHash: String): Boolean = nativeTgSetup(apiId, apiHash).trim() == "true"
    fun tgRequestCode(phone: String): Boolean = nativeTgRequestCode(phone).trim() == "true"
    /** Returns "Authenticated" or "PasswordRequired" (decoded from JSON string). */
    fun tgSignIn(code: String): String = decodeJsonString(nativeTgSignIn(code))
    fun tgCheckPassword(password: String): Boolean = nativeTgCheckPassword(password).trim() == "true"
    fun tgLogout(): Boolean = nativeTgLogout().trim() == "true"

    fun publisherImport(envelope: ByteArray): String = nativePublisherImport(envelope)
    fun publisherList(): String = nativePublisherList()
    fun publisherVerify(publisherId: String): String = nativePublisherVerify(publisherId)
    fun publisherRemove(publisherId: String): Boolean = nativePublisherRemove(publisherId).trim() == "true"
    fun discoverNow(): String = nativeDiscoverNow()

    fun serveStart(port: Long = 0L): String = nativeServeStart(port)
    fun serveStop(): Boolean = nativeServeStop().trim() == "true"
    fun serveStatus(): String = nativeServeStatus()
    fun serveStatusInfo(): ServeStatusInfo {
        val o = JSONObject(nativeServeStatus())
        return ServeStatusInfo(
            running = o.optBoolean("running", false),
            bind = o.optString("bind", "127.0.0.1"),
            port = o.optInt("port", 9750),
            stremioUrl = o.optString("stremio_url", "http://127.0.0.1:9750/stremio/manifest.json"),
            lan = o.optBoolean("lan", false),
        )
    }

    fun stremioTest(): String = nativeStremioTest()
    fun catalogList(kind: String, skip: Long = 0L): String = nativeCatalogList(kind, skip)
    fun catalogSearch(q: String): String = nativeCatalogSearch(q)
    fun titleDetail(titleId: String): String = nativeTitleDetail(titleId)
    fun streamUrl(kind: String, id: String): String = decodeJsonString(nativeStreamUrl(kind, id))
    fun verifyRelease(releaseId: String): String = nativeVerifyRelease(releaseId)
    fun cacheStatus(): String = nativeCacheStatus()
    fun cacheClear(): Boolean = nativeCacheClear().trim() == "true"
    fun cacheReindex(): Boolean = nativeCacheReindex().trim() == "true"
    fun telemetry(): String = nativeTelemetry()
    fun doctor(): String = nativeDoctor()

    companion object {
        init {
            System.loadLibrary("mv_android")
        }
    }
}
