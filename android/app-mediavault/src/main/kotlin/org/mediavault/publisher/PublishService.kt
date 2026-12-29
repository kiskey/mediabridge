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

/**
 * §K.3: MediaVault runs a foreground service ONLY while a publish job is active
 * (acceptance L2: no idle FGS). Supports live progress updates and completion
 * notification deep-linking to `mediavault://job/{releaseId}` (B-24, B-25).
 * Denial of POST_NOTIFICATIONS degrades silently to in-app progress (X2).
 */
class PublishService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannel(this)
        val release = intent?.getStringExtra(EXTRA_RELEASE) ?: "release"
        val done = intent?.getLongExtra(EXTRA_BYTES_DONE, -1L) ?: -1L
        val total = intent?.getLongExtra(EXTRA_BYTES_TOTAL, -1L) ?: -1L
        val statusText = intent?.getStringExtra(EXTRA_STATUS) ?: "Encrypting and uploading…"
        val notification = buildNotification(this, release, statusText, done, total, ongoing = true)
        val started = runCatching {
            startForeground(NOTIFICATION_ID, notification)
        }.isSuccess
        if (!started) {
            stopSelf()
        }
        return START_NOT_STICKY
    }

    companion object {
        private const val CHANNEL = "publish"
        private const val NOTIFICATION_ID = 11
        private const val COMPLETION_ID = 12
        const val EXTRA_RELEASE = "release_id"
        const val EXTRA_STATUS = "status_text"
        const val EXTRA_BYTES_DONE = "bytes_done"
        const val EXTRA_BYTES_TOTAL = "bytes_total"

        private fun ensureChannel(ctx: Context) {
            val channel = NotificationChannel(
                CHANNEL,
                "Publish progress",
                NotificationManager.IMPORTANCE_LOW,
            )
            ctx.getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        }

        private fun canNotify(ctx: Context): Boolean {
            return Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED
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
                .setContentTitle(if (ongoing) "Publishing $releaseId" else "Publish finished: $releaseId")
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

        fun start(ctx: Context, releaseId: String) {
            val i = Intent(ctx, PublishService::class.java).putExtra(EXTRA_RELEASE, releaseId)
            runCatching {
                ContextCompat.startForegroundService(ctx, i)
            }
        }

        fun updateProgress(ctx: Context, releaseId: String, text: String, done: Long, total: Long) {
            if (!canNotify(ctx)) return
            ensureChannel(ctx)
            val nm = ctx.getSystemService(NotificationManager::class.java)
            nm.notify(NOTIFICATION_ID, buildNotification(ctx, releaseId, text, done, total, ongoing = true))
        }

        fun postComplete(ctx: Context, releaseId: String, text: String) {
            stop(ctx)
            if (!canNotify(ctx)) return
            ensureChannel(ctx)
            val nm = ctx.getSystemService(NotificationManager::class.java)
            nm.notify(COMPLETION_ID, buildNotification(ctx, releaseId, text, 0, 0, ongoing = false))
        }

        fun stop(ctx: Context) {
            ctx.stopService(Intent(ctx, PublishService::class.java))
        }
    }
}
