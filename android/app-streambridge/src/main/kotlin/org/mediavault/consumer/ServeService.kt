package org.mediavault.consumer

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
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
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.mediavault.core.SbAndroidCore
import org.mediavault.core.ServeStatusInfo
import org.mediavault.shared.MvException
import org.mediavault.shared.ffi

data class ServeRuntimeState(
    val running: Boolean = false,
    val starting: Boolean = false,
    val statusInfo: ServeStatusInfo? = null,
    val error: String? = null,
    val timedOut: Boolean = false,
)

/**
 * Single source of truth for the local add-on / playback server lifecycle (P0.2, P0.5).
 */
object ServeCoordinator {
    private val _state = MutableStateFlow(ServeRuntimeState())
    val state: StateFlow<ServeRuntimeState> = _state.asStateFlow()

    internal fun onStarting() {
        _state.update { it.copy(starting = true, error = null, timedOut = false) }
    }

    internal fun onUpdated(info: ServeStatusInfo) {
        _state.update {
            it.copy(
                running = info.running,
                starting = false,
                statusInfo = info,
                error = if (info.running) null else it.error,
                timedOut = if (info.running) false else it.timedOut,
            )
        }
    }

    internal fun onStopped(error: String? = null, timedOut: Boolean = false) {
        _state.update {
            it.copy(
                running = false,
                starting = false,
                statusInfo = it.statusInfo?.copy(running = false),
                error = error,
                timedOut = timedOut,
            )
        }
    }
}

/**
 * §K.3 / P0.2 / P0.5: Local loopback HTTP server foreground service.
 * Only reports "running" when [SbAndroidCore.serveStatusInfo] confirms `running == true`,
 * handles FGS `onTimeout` cleanly, and reconciles against `desired_server_enabled`.
 */
class ServeService : Service() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var idleStopJob: Job? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)
        if (intent?.action == ACTION_STOP) {
            setDesiredEnabled(this, false)
            idleStopJob?.cancel()
            releaseLocks()
            serviceScope.launch {
                val core = (application as SbApp).awaitCore()
                if (core != null) {
                    runCatching { ffi { core.serveStop() } }
                }
                ServeCoordinator.onStopped("Local add-on server stopped")
                stopForegroundCompat()
                stopSelf(startId)
            }
            return START_NOT_STICKY
        }

        val started = runCatching {
            val notification = buildOngoingNotification(this, "Starting local playback server…")
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK,
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        }.isSuccess
        if (!started) {
            releaseLocks()
            ServeCoordinator.onStopped("Foreground service blocked by system")
            stopSelf(startId)
            return START_NOT_STICKY
        }

        acquireLocks()
        ServeCoordinator.onStarting()
        val explicitStart = intent?.action == ACTION_START
        serviceScope.launch {
            try {
                val app = application as SbApp
                val core = app.awaitCore()
                if (core == null) {
                    val errText = app.initError?.headline ?: "StreamBridge engine unavailable"
                    ServeCoordinator.onStopped(errText)
                    postErrorNotification(errText)
                    releaseLocks()
                    stopForegroundCompat()
                    stopSelf(startId)
                    return@launch
                }

                var st = ffi { core.serveStatusInfo() }
                if (!st.running && (explicitStart || isDesiredEnabled(this@ServeService))) {
                    ffi { core.serveStart(0L) }
                    st = ffi { core.serveStatusInfo() }
                }

                if (!st.running) {
                    ServeCoordinator.onUpdated(st)
                    releaseLocks()
                    stopForegroundCompat()
                    stopSelf(startId)
                    return@launch
                }

                ServeCoordinator.onUpdated(st)
                scheduleIdleStop(core, startId)
                if (canPostNotifications(this@ServeService)) {
                    val nm = getSystemService(NotificationManager::class.java)
                    nm.notify(NOTIFICATION_ID, buildOngoingNotification(this@ServeService, st.stremioUrl))
                }
            } catch (e: MvException) {
                val msg = if (e.code == "E_BIND") "Local port is already in use (${e.detail})" else e.headline
                ServeCoordinator.onStopped(msg)
                postErrorNotification(msg)
                releaseLocks()
                stopForegroundCompat()
                stopSelf(startId)
            } catch (e: Throwable) {
                val msg = e.message ?: "Local server failed to start"
                ServeCoordinator.onStopped(msg)
                postErrorNotification(msg)
                releaseLocks()
                stopForegroundCompat()
                stopSelf(startId)
            }
        }
        return START_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        idleStopJob?.cancel()
        setDesiredEnabled(this, false)
        val core = (application as? SbApp)?.core
        if (core != null) {
            runCatching { ffi { core.serveStop() } }
        }
        ServeCoordinator.onStopped("Local add-on server stopped")
        releaseLocks()
        stopForegroundCompat()
        stopSelf()
        super.onTaskRemoved(rootIntent)
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        super.onTimeout(startId, fgsType)
        idleStopJob?.cancel()
        val core = (application as? SbApp)?.core
        if (core != null) {
            runCatching { ffi { core.serveStop() } }
        }
        ServeCoordinator.onStopped("Local server paused — system time limit reached", timedOut = true)
        postErrorNotification("Local server stopped due to Android background limit")
        releaseLocks()
        stopForegroundCompat()
        stopSelf(startId)
    }

    override fun onDestroy() {
        idleStopJob?.cancel()
        releaseLocks()
        if (ServeCoordinator.state.value.running) {
            ServeCoordinator.onStopped("Local add-on server stopped")
        }
        serviceScope.cancel()
        super.onDestroy()
    }

    private fun acquireLocks() {
        if (wakeLock?.isHeld != true) {
            val pm = getSystemService(PowerManager::class.java)
            wakeLock = pm?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "StreamBridge:ServeWakeLock")?.apply {
                setReferenceCounted(false)
                acquire(MAX_LOCK_MS)
            }
        }
        if (wifiLock?.isHeld != true) {
            val wm = applicationContext.getSystemService(WifiManager::class.java)
            @Suppress("DEPRECATION")
            wifiLock = wm?.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "StreamBridge:ServeWifiLock")?.apply {
                setReferenceCounted(false)
                acquire()
            }
        }
    }

    private fun releaseLocks() {
        runCatching { wakeLock?.let { if (it.isHeld) it.release() } }
        wakeLock = null
        runCatching { wifiLock?.let { if (it.isHeld) it.release() } }
        wifiLock = null
    }

    private fun scheduleIdleStop(core: SbAndroidCore, startId: Int) {
        idleStopJob?.cancel()
        val idleSecs = runCatching {
            JSONObject(ffi { core.playbackConfig() }).optLong("session_idle_timeout_seconds", 0L)
        }.getOrDefault(0L)
        if (idleSecs <= 0L) return
        idleStopJob = serviceScope.launch {
            delay(idleSecs * 1_000L)
            val appCore = (application as? SbApp)?.core
            if (appCore != null) {
                runCatching { ffi { appCore.serveStop() } }
            }
            ServeCoordinator.onStopped("Local add-on server paused after inactivity")
            releaseLocks()
            stopForegroundCompat()
            stopSelf(startId)
        }
    }

    private fun stopForegroundCompat() {
        runCatching { stopForeground(STOP_FOREGROUND_REMOVE) }
    }

    private fun postErrorNotification(message: String) {
        if (!canPostNotifications(this)) return
        val nm = getSystemService(NotificationManager::class.java)
        nm.notify(ERROR_NOTIFICATION_ID, buildAlertNotification(this, "StreamBridge server stopped", message))
    }

    companion object {
        private const val PREFS_NAME = "sb_ui"
        private const val KEY_DESIRED_ENABLED = "desired_server_enabled"
        private const val ACTION_START = "org.mediavault.consumer.SERVE_START"
        private const val ACTION_STOP = "org.mediavault.consumer.SERVE_STOP"
        private const val CHANNEL = "serve"
        private const val NOTIFICATION_ID = 21
        private const val ERROR_NOTIFICATION_ID = 22
        private const val MAX_LOCK_MS = 4 * 60 * 60 * 1_000L

        fun isDesiredEnabled(ctx: Context): Boolean =
            ctx.getSharedPreferences(PREFS_NAME, MODE_PRIVATE).getBoolean(KEY_DESIRED_ENABLED, false)

        fun setDesiredEnabled(ctx: Context, enabled: Boolean) {
            ctx.getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
                .edit()
                .putBoolean(KEY_DESIRED_ENABLED, enabled)
                .apply()
        }

        fun canPostNotifications(ctx: Context): Boolean =
            Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED

        private fun ensureChannel(ctx: Context) {
            val channel = NotificationChannel(
                CHANNEL,
                ctx.getString(R.string.server_channel_name),
                NotificationManager.IMPORTANCE_LOW,
            )
            ctx.getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        }

        private fun buildOngoingNotification(ctx: Context, contentText: String): Notification {
            val launchIntent = Intent(ctx, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            val pi = PendingIntent.getActivity(
                ctx,
                0,
                launchIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            return NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle(ctx.getString(R.string.server_running_title))
                .setContentText(contentText)
                .setContentIntent(pi)
                .setOngoing(true)
                .build()
        }

        private fun buildAlertNotification(ctx: Context, title: String, contentText: String): Notification {
            val launchIntent = Intent(ctx, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            val pi = PendingIntent.getActivity(
                ctx,
                1,
                launchIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            return NotificationCompat.Builder(ctx, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_notify_error)
                .setContentTitle(title)
                .setContentText(contentText)
                .setContentIntent(pi)
                .setAutoCancel(true)
                .build()
        }

        fun start(ctx: Context) {
            setDesiredEnabled(ctx, true)
            runCatching {
                ContextCompat.startForegroundService(
                    ctx,
                    Intent(ctx, ServeService::class.java).setAction(ACTION_START),
                )
            }
        }

        fun stop(ctx: Context) {
            setDesiredEnabled(ctx, false)
            runCatching { ctx.stopService(Intent(ctx, ServeService::class.java)) }
            ServeCoordinator.onStopped("Local add-on server stopped")
        }

        /**
         * Ensures the local loopback HTTP server and its foreground service are
         * running before minting or playing a `/m/{token}` stream URL (B-11).
         * Must be called off the main thread.
         */
        fun ensureServerRunning(ctx: Context, core: SbAndroidCore): ServeStatusInfo {
            setDesiredEnabled(ctx, true)
            val current = ffi { core.serveStatusInfo() }
            if (current.running) {
                ServeCoordinator.onUpdated(current)
                start(ctx.applicationContext)
                return current
            }
            ServeCoordinator.onStarting()
            try {
                ffi { core.serveStart(0L) }
                val updated = ffi { core.serveStatusInfo() }
                ServeCoordinator.onUpdated(updated)
                if (updated.running) {
                    start(ctx.applicationContext)
                }
                return updated
            } catch (e: MvException) {
                ServeCoordinator.onStopped(e.headline)
                throw e
            }
        }

        /**
         * Reconciles persisted server desire against actual core status on app startup (P0.5).
         */
        fun reconcileOnStartup(ctx: Context, core: SbAndroidCore) {
            val current = runCatching { ffi { core.serveStatusInfo() } }.getOrNull() ?: return
            ServeCoordinator.onUpdated(current)
            if (isDesiredEnabled(ctx) && !current.running) {
                start(ctx.applicationContext)
            } else if (current.running) {
                start(ctx.applicationContext)
            }
        }
    }
}
