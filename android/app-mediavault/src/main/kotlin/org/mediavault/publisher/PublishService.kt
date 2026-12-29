package org.mediavault.publisher

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi
import org.mediavault.shared.formatBytes

enum class PublishPhase(val label: String) {
    IDLE("Idle"),
    PREPARING("Preparing upload"),
    UPLOADING("Uploading"),
    VERIFYING("Verifying & publishing catalog"),
    DONE("Published"),
    PAUSED_TIMEOUT("Paused by Android background time limit"),
    CANCELLED("Cancelled"),
    FAILED("Needs attention"),
}

data class PublishRuntimeState(
    val activeReleaseId: String? = null,
    val phase: PublishPhase = PublishPhase.IDLE,
    val queuedReleaseIds: List<String> = emptyList(),
    val pausedByTimeout: Boolean = false,
    val lastCompletedReleaseId: String? = null,
    val lastCompletedSummary: String? = null,
    val lastError: MvException? = null,
    val liveJobSnapshot: JSONObject? = null,
    val bytesDone: Long = 0L,
    val bytesTotal: Long = 0L,
    val partsDone: Long = 0L,
    val partsTotal: Long = 0L,
    val replicas: Int = 1,
)

/**
 * Process-scoped coordinator tracking the service-owned publish job (P0.2 / P0.4).
 * Screen composables and ViewModels observe [state] instead of launching uploads
 * in transient UI scopes.
 */
object PublishCoordinator {
    private val _state = MutableStateFlow(PublishRuntimeState())
    val state: StateFlow<PublishRuntimeState> = _state.asStateFlow()

    internal fun onStarting(releaseId: String) {
        _state.update {
            it.copy(
                activeReleaseId = releaseId,
                phase = PublishPhase.PREPARING,
                pausedByTimeout = false,
                lastError = null,
                liveJobSnapshot = null,
                bytesDone = 0L,
                bytesTotal = 0L,
                partsDone = 0L,
                partsTotal = 0L,
                replicas = 1,
            )
        }
    }

    internal fun onQueued(releaseId: String) {
        _state.update { st ->
            if (st.activeReleaseId == releaseId || releaseId in st.queuedReleaseIds) st
            else st.copy(queuedReleaseIds = st.queuedReleaseIds + releaseId)
        }
    }

    internal fun onSnapshot(snapshot: JSONObject) {
        val rid = snapshot.optString("release_id")
        val stats = snapshot.optJSONObject("stats")
        val totalBytes = snapshot.optLong("live_bytes_total", 0L)
            .takeIf { it > 0L } ?: snapshot.optLong("encrypted_size", 0L)
        val doneBytes = if (snapshot.has("live_bytes_done")) {
            snapshot.optLong("live_bytes_done", 0L)
        } else {
            stats?.optLong("bytes_uploaded", 0L) ?: 0L
        }
        val totalParts = snapshot.optLong("live_parts_total", 0L)
            .takeIf { it > 0L } ?: snapshot.optLong("total_parts", 0L)
        val doneParts = if (snapshot.has("live_parts_done")) {
            snapshot.optLong("live_parts_done", 0L)
        } else {
            stats?.optLong("parts_sent", 0L) ?: 0L
        }
        val replicaCount = snapshot.optInt("replica_count", 1).coerceAtLeast(1)
        val relStatus = snapshot.optString("release_status", "")
        val jobs = snapshot.optJSONArray("jobs")
        var allVerified = (jobs != null && jobs.length() > 0) ||
            relStatus == "active" || relStatus == "published"
        var anyActive = false
        if (jobs != null) {
            for (i in 0 until jobs.length()) {
                val st = jobs.getJSONObject(i).optString("state")
                if (st != "verified") allVerified = false
                if (st == "uploading_parts" || st == "uploading") anyActive = true
            }
        }
        val nextPhase = when {
            allVerified -> PublishPhase.VERIFYING
            anyActive || doneBytes > 0L || doneParts > 0L -> PublishPhase.UPLOADING
            else -> PublishPhase.PREPARING
        }
        _state.update { st ->
            if (st.activeReleaseId != rid) st
            else st.copy(
                phase = nextPhase,
                liveJobSnapshot = snapshot,
                bytesDone = doneBytes,
                bytesTotal = totalBytes,
                partsDone = doneParts,
                partsTotal = totalParts,
                replicas = replicaCount,
            )
        }
    }

    internal fun onDone(releaseId: String, summary: String, snapshot: JSONObject?) {
        _state.update { st ->
            val snap = snapshot ?: st.liveJobSnapshot
            val totalBytes = snap?.optLong("live_bytes_total", 0L)
                ?.takeIf { it > 0L } ?: snap?.optLong("encrypted_size", 0L) ?: st.bytesTotal
            val doneBytes = snap?.optLong("live_bytes_done", 0L)
                ?.takeIf { it > 0L } ?: totalBytes
            val totalParts = snap?.optLong("live_parts_total", 0L)
                ?.takeIf { it > 0L } ?: snap?.optLong("total_parts", 0L) ?: st.partsTotal
            st.copy(
                activeReleaseId = null,
                phase = PublishPhase.DONE,
                lastCompletedReleaseId = releaseId,
                lastCompletedSummary = summary,
                liveJobSnapshot = snap,
                bytesDone = doneBytes.coerceAtLeast(totalBytes),
                bytesTotal = totalBytes,
                partsDone = totalParts,
                partsTotal = totalParts,
                lastError = null,
                pausedByTimeout = false,
            )
        }
    }

    internal fun onCancelled(releaseId: String, snapshot: JSONObject?) {
        _state.update { st ->
            st.copy(
                activeReleaseId = null,
                phase = PublishPhase.CANCELLED,
                queuedReleaseIds = st.queuedReleaseIds.filterNot { it == releaseId },
                liveJobSnapshot = snapshot ?: st.liveJobSnapshot,
            )
        }
    }

    internal fun onTimeout(releaseId: String?) {
        _state.update { st ->
            st.copy(
                activeReleaseId = null,
                phase = PublishPhase.PAUSED_TIMEOUT,
                pausedByTimeout = true,
                lastCompletedSummary = releaseId?.let { "Paused by Android background time limit — open MediaVault to resume." },
            )
        }
    }

    /**
     * Review 3.0 §11.1: records whether the native cancellation reached the
     * core before teardown. If it did not, the banner must tell the user the
     * job still needs attention instead of implying a clean pause.
     */
    internal fun noteTimeoutCancellation(releaseId: String, delivered: Boolean) {
        _state.update { st ->
            if (!delivered) {
                st.copy(
                    lastCompletedSummary =
                        "Paused by Android background time limit — the upload pause request may still be pending. Open the job to confirm or retry.",
                )
            } else {
                st
            }
        }
    }

    internal fun onError(e: MvException) {
        _state.update { st ->
            st.copy(
                activeReleaseId = null,
                phase = PublishPhase.FAILED,
                lastError = e,
            )
        }
    }

    internal fun popNextQueued(): String? {
        val next = _state.value.queuedReleaseIds.firstOrNull() ?: return null
        _state.update { it.copy(queuedReleaseIds = it.queuedReleaseIds.drop(1)) }
        return next
    }

    fun clearBanner() {
        _state.update {
            it.copy(
                lastError = null,
                lastCompletedSummary = null,
                pausedByTimeout = false,
            )
        }
    }
}

/**
 * Foreground service owning MediaVault publish execution (P0.2) and Android 15+
 * `dataSync` timeout handling (P0.4). Runs strictly on demand when triggered by
 * explicit user action (no idle FGS).
 */
class PublishService : Service() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var activeUploadJob: Job? = null
    private var currentReleaseId: String? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)
        val action = intent?.action ?: ACTION_RECONCILE
        val releaseId = intent?.getStringExtra(EXTRA_RELEASE)?.takeIf { it.isNotBlank() }

        when (action) {
            ACTION_START -> {
                val rid = releaseId ?: run {
                    stopSelf(startId)
                    return START_NOT_STICKY
                }
                val notif = buildNotification(this, rid, "Preparing encrypted upload…", -1L, -1L, ongoing = true)
                if (!runCatching { startForeground(NOTIFICATION_ID, notif) }.isSuccess) {
                    stopSelf(startId)
                    return START_NOT_STICKY
                }
                if (activeUploadJob?.isActive == true) {
                    if (currentReleaseId != rid) {
                        PublishCoordinator.onQueued(rid)
                    }
                    return START_NOT_STICKY
                }
                launchUpload(rid, startId)
            }

            ACTION_CANCEL -> {
                val target = releaseId ?: currentReleaseId ?: PublishCoordinator.state.value.activeReleaseId
                serviceScope.launch {
                    val core = (application as MvApp).awaitCore()
                    if (core != null && !target.isNullOrBlank()) {
                        runCatching { ffi { core.jobCancel(target) } }
                        val snap = runCatching { JSONObject(ffi { core.jobShow(target) }) }.getOrNull()
                        PublishCoordinator.onCancelled(target, snap)
                    }
                    activeUploadJob?.cancel()
                    stopForegroundCompat()
                    stopSelf(startId)
                }
            }

            ACTION_STOP_IF_IDLE -> {
                if (activeUploadJob?.isActive != true) {
                    stopForegroundCompat()
                    stopSelf(startId)
                }
            }

            else -> {
                // Reconcile state with core if started cleanly without action
                if (activeUploadJob?.isActive != true) {
                    stopForegroundCompat()
                    stopSelf(startId)
                }
            }
        }
        return START_NOT_STICKY
    }

    private fun launchUpload(rid: String, startId: Int) {
        currentReleaseId = rid
        PublishCoordinator.onStarting(rid)
        activeUploadJob = serviceScope.launch {
            val core = (application as MvApp).awaitCore()
            if (core == null) {
                PublishCoordinator.onError(
                    (application as MvApp).initError ?: MvException(
                        """{"domain":"mv","code":"E_INIT","kind":"runtime","detail":"Core engine not ready for publish.","retriable":true}"""
                    )
                )
                stopForegroundCompat()
                stopSelf(startId)
                return@launch
            }

            val poller = launch {
                while (isActive) {
                    runCatching { JSONObject(core.jobShow(rid)) }.onSuccess { dto ->
                        PublishCoordinator.onSnapshot(dto)
                        val stats = dto.optJSONObject("stats")
                        val totalBytes = dto.optLong("live_bytes_total", 0L)
                            .takeIf { it > 0L } ?: dto.optLong("encrypted_size", 0L)
                        val doneBytes = if (dto.has("live_bytes_done")) {
                            dto.optLong("live_bytes_done", 0L)
                        } else {
                            stats?.optLong("bytes_uploaded", 0L) ?: 0L
                        }
                        val doneParts = dto.optLong("live_parts_done", 0L)
                        val totalParts = dto.optLong("live_parts_total", 0L)
                        val label = when {
                            totalBytes > 0L && totalParts > 0L ->
                                "${formatBytes(doneBytes)} / ${formatBytes(totalBytes)} • $doneParts / $totalParts parts"
                            totalBytes > 0L ->
                                "${formatBytes(doneBytes)} / ${formatBytes(totalBytes)}"
                            else -> "Uploading encrypted records…"
                        }
                        notifyProgress(this@PublishService, rid, label, doneBytes, totalBytes)
                    }
                    delay(1000L)
                }
            }

            try {
                ffi { core.publishStart(rid) }
                poller.cancel()
                val finalSnap = runCatching { JSONObject(ffi { core.jobShow(rid) }) }.getOrNull()
                val summary = buildCompletionSummary(finalSnap)
                PublishCoordinator.onDone(rid, summary, finalSnap)
                postCompleteNotification(this@PublishService, rid, summary)
            } catch (e: MvException) {
                poller.cancel()
                val latest = runCatching { JSONObject(ffi { core.jobShow(rid) }) }.getOrNull()
                if (e.code == "CANCELLED" || PublishCoordinator.state.value.phase == PublishPhase.CANCELLED) {
                    PublishCoordinator.onCancelled(rid, latest)
                } else {
                    PublishCoordinator.onError(e)
                }
            } finally {
                val nextRid = PublishCoordinator.popNextQueued()
                if (nextRid != null && PublishCoordinator.state.value.phase != PublishPhase.PAUSED_TIMEOUT) {
                    launchUpload(nextRid, startId)
                } else {
                    currentReleaseId = null
                    stopForegroundCompat()
                    stopSelf(startId)
                }
            }
        }
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        val rid = currentReleaseId
        PublishCoordinator.onTimeout(rid)
        activeUploadJob?.cancel()
        if (!rid.isNullOrBlank()) {
            // Review 3.0 §11.1: the native cancellation request must REACH the
            // Rust core and the durable journal before service teardown. The
            // previous best-effort coroutine could be cancelled by onDestroy()
            // before it ever ran. Block briefly here (onTimeout runs on a
            // binder thread, not the main thread) so the cancellation is
            // guaranteed to have been delivered before stopSelf().
            val delivered = kotlinx.coroutines.runBlocking(Dispatchers.IO) {
                val core = (application as MvApp).awaitCore() ?: (application as MvApp).core
                if (core == null) {
                    false
                } else {
                    runCatching { ffi { core.jobCancel(rid) } }.isSuccess
                }
            }
            PublishCoordinator.noteTimeoutCancellation(rid, delivered)
            postCompleteNotification(
                this,
                rid,
                "Paused by Android background time limit — open MediaVault to resume.",
            )
        }
        stopForegroundCompat()
        stopSelf(startId)
    }

    override fun onDestroy() {
        activeUploadJob?.cancel()
        serviceScope.cancel()
        super.onDestroy()
    }

    private fun stopForegroundCompat() {
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                stopForeground(STOP_FOREGROUND_REMOVE)
            } else {
                @Suppress("DEPRECATION")
                stopForeground(true)
            }
        }
    }

    private fun buildCompletionSummary(snap: JSONObject?): String {
        val stats = snap?.optJSONObject("stats")
        val doneBytes = stats?.optLong("bytes_uploaded", 0L)?.takeIf { it > 0L }
            ?: snap?.optLong("live_bytes_total", 0L)?.takeIf { it > 0L }
            ?: snap?.optLong("encrypted_size", 0L)
            ?: 0L
        return if (doneBytes > 0L) {
            "Upload completed (${formatBytes(doneBytes)}); catalog snapshot and discovery updated."
        } else {
            "Upload completed, verified, and catalog snapshot updated."
        }
    }

    companion object {
        private const val CHANNEL = "publish"
        private const val NOTIFICATION_ID = 11
        private const val COMPLETION_ID = 12
        const val ACTION_START = "org.mediavault.publisher.action.START_PUBLISH"
        const val ACTION_CANCEL = "org.mediavault.publisher.action.CANCEL_PUBLISH"
        const val ACTION_RECONCILE = "org.mediavault.publisher.action.RECONCILE"
        const val ACTION_STOP_IF_IDLE = "org.mediavault.publisher.action.STOP_IF_IDLE"
        const val EXTRA_RELEASE = "release_id"

        fun canNotify(ctx: Context): Boolean =
            Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED

        private fun ensureChannel(ctx: Context) {
            val channel = NotificationChannel(
                CHANNEL,
                "Publish progress",
                NotificationManager.IMPORTANCE_LOW,
            )
            ctx.getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        }

        private fun jobPendingIntent(ctx: Context, releaseId: String): PendingIntent {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse("mediavault://job/${Uri.encode(releaseId)}")).apply {
                setPackage(ctx.packageName)
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            return PendingIntent.getActivity(
                ctx,
                releaseId.hashCode(),
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }

        private fun buildNotification(
            ctx: Context,
            releaseId: String,
            text: String,
            done: Long,
            total: Long,
            ongoing: Boolean,
        ): Notification {
            val b = NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(if (ongoing) android.R.drawable.stat_sys_upload else android.R.drawable.stat_sys_upload_done)
                .setContentTitle(if (ongoing) "Publishing release" else "MediaVault publish update")
                .setContentText(text)
                .setContentIntent(jobPendingIntent(ctx, releaseId))
                .setOngoing(ongoing)
                .setAutoCancel(!ongoing)
            if (ongoing) {
                if (total > 0 && done >= 0) {
                    val pct = ((done.toDouble() / total) * 100.0).toInt().coerceIn(0, 100)
                    b.setProgress(100, pct, false)
                } else {
                    b.setProgress(0, 0, true)
                }
            }
            return b.build()
        }

        private fun notifyProgress(ctx: Context, releaseId: String, text: String, done: Long, total: Long) {
            if (!canNotify(ctx)) return
            ensureChannel(ctx)
            ctx.getSystemService(NotificationManager::class.java)
                .notify(NOTIFICATION_ID, buildNotification(ctx, releaseId, text, done, total, ongoing = true))
        }

        private fun postCompleteNotification(ctx: Context, releaseId: String, text: String) {
            if (!canNotify(ctx)) return
            ensureChannel(ctx)
            ctx.getSystemService(NotificationManager::class.java)
                .notify(COMPLETION_ID, buildNotification(ctx, releaseId, text, 0, 0, ongoing = false))
        }

        fun startPublish(ctx: Context, releaseId: String) {
            val i = Intent(ctx, PublishService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_RELEASE, releaseId)
            runCatching {
                ContextCompat.startForegroundService(ctx, i)
            }
        }

        fun cancelPublish(ctx: Context, releaseId: String) {
            val i = Intent(ctx, PublishService::class.java)
                .setAction(ACTION_CANCEL)
                .putExtra(EXTRA_RELEASE, releaseId)
            runCatching {
                ctx.startService(i)
            }
        }

        fun stopIfIdle(ctx: Context) {
            val i = Intent(ctx, PublishService::class.java).setAction(ACTION_STOP_IF_IDLE)
            runCatching { ctx.startService(i) }
        }
    }
}

