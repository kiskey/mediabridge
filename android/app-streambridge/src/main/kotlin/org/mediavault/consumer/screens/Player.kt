package org.mediavault.consumer.screens

import android.app.Activity
import android.view.WindowManager
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.PlayerView
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.R
import org.mediavault.consumer.ServeService
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.ErrorCard
import org.mediavault.shared.MvException
import org.mediavault.shared.copyToClipboard
import org.mediavault.shared.ffi

/**
 * SB-S7 Player: Media3/ExoPlayer against `http://127.0.0.1:{port}/m/{token}`
 * (§K.1: the engine's loopback range server — the exact Stremio path).
 * Ensures the local server is running before minting (B-11), mints once per
 * playback attempt (B-20), keeps the screen on, and re-mints seamlessly on retry.
 */
@Composable
fun PlayerScreen(
    core: SbAndroidCore,
    kind: String,
    id: String,
    onOpenStremio: () -> Unit = {},
) {
    val context = LocalContext.current
    var url by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(true) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var attempt by remember { mutableIntStateOf(0) }

    // Keep screen awake during active playback
    DisposableEffect(context) {
        val window = (context as? Activity)?.window
        window?.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        onDispose { window?.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
    }

    // Mint a fresh loopback URL on entry or explicit retry (handles expired tokens / restarts)
    LaunchedEffect(kind, id, attempt) {
        loading = true
        error = null
        url = null
        withContext(Dispatchers.IO) {
            try {
                ServeService.ensureServerRunning(context, core)
                val freshUrl = ffi { core.streamUrl(kind, id) }
                withContext(Dispatchers.Main) {
                    url = freshUrl
                    loading = false
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) {
                    error = e
                    loading = false
                }
            }
        }
    }

    Column(Modifier.fillMaxSize()) {
        if (loading) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        }
        url?.let { u ->
            val player = remember(u) {
                ExoPlayer.Builder(context).build().apply {
                    addListener(object : Player.Listener {
                        override fun onPlayerError(playbackError: PlaybackException) {
                            error = MvException(
                                JSONObject()
                                    .put("domain", "playback")
                                    .put("code", playbackError.errorCodeName)
                                    .put("kind", "network")
                                    .put("detail", playbackError.message ?: "Playback interrupted")
                                    .put("retriable", true)
                                    .toString()
                            )
                        }
                    })
                    setMediaItem(MediaItem.fromUri(u))
                    prepare()
                    playWhenReady = true
                }
            }
            DisposableEffect(player) {
                onDispose { player.release() }
            }
            AndroidView(
                factory = { ctx ->
                    PlayerView(ctx).apply {
                        this.player = player
                        setShowSubtitleButton(false) // unsupported in engine
                    }
                },
                update = { view ->
                    if (view.player !== player) view.player = player
                },
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(16f / 9f)
                    .testTag("player_view"),
            )
            Column(
                Modifier.padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    stringResource(R.string.player_loopback_note),
                    style = MaterialTheme.typography.bodySmall,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = { attempt += 1 },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("player_retry_button"),
                    ) {
                        Text("Refresh stream")
                    }
                    OutlinedButton(
                        onClick = { copyToClipboard(context, "Stream URL", u) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("player_copy_url_button"),
                    ) {
                        Text("Copy URL")
                    }
                    TextButton(
                        onClick = onOpenStremio,
                        modifier = Modifier.heightIn(min = 48.dp).testTag("player_open_stremio_button"),
                    ) {
                        Text("Stremio")
                    }
                }
            }
        }
        error?.let {
            Box(Modifier.padding(16.dp)) {
                ErrorCard(
                    headline = it.headline,
                    detail = it.detail,
                    retriable = true,
                    onRetry = { attempt += 1 },
                )
            }
        }
    }
}
