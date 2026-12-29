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
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.mediavault.core.SbAndroidCore
import org.mediavault.core.ServeStatusInfo
import org.mediavault.shared.ffi

/**
 * §K.3: the StreamBridge HTTP server runs as a foreground service while
 * enabled (bind 127.0.0.1 default). Stop when the user stops the server
 * (acceptance L2: no idle FGS).
 *
 * Avoids blocking the main thread in [onStartCommand] (B-6): posts an immediate
 * foreground notification and updates its text asynchronously on Dispatchers.IO.
 */
class ServeService : Service() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)
        val started = runCatching {
            startForeground(NOTIFICATION_ID, buildNotification(this, "Local add-on server active"))
        }.isSuccess
        if (!started) {
            stopSelf()
            return START_NOT_STICKY
        }
        serviceScope.launch {
            runCatching {
                val core = (application as SbApp).core ?: return@runCatching
                val st = ffi { core.serveStatusInfo() }
                if (canPostNotifications(this@ServeService)) {
                    val nm = getSystemService(NotificationManager::class.java)
                    nm.notify(NOTIFICATION_ID, buildNotification(this@ServeService, st.stremioUrl))
                }
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        serviceScope.cancel()
        super.onDestroy()
    }

    companion object {
        private const val CHANNEL = "serve"
        private const val NOTIFICATION_ID = 21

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

        private fun buildNotification(ctx: Context, contentText: String): Notification {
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

        fun start(ctx: Context) {
            runCatching {
                ContextCompat.startForegroundService(ctx, Intent(ctx, ServeService::class.java))
            }
        }

        fun stop(ctx: Context) {
            ctx.stopService(Intent(ctx, ServeService::class.java))
        }

        /**
         * Ensures the local loopback HTTP server and its foreground service are
         * running before minting or playing a `/m/{token}` stream URL (B-11).
         * Must be called off the main thread.
         */
        fun ensureServerRunning(ctx: Context, core: SbAndroidCore): ServeStatusInfo {
            val current = ffi { core.serveStatusInfo() }
            if (current.running) return current
            ffi { core.serveStart(0L) }
            val updated = ffi { core.serveStatusInfo() }
            start(ctx.applicationContext)
            return updated
        }
    }
}
