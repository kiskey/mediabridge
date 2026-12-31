package org.mediavault.consumer.screens

import android.app.Activity
import android.view.WindowManager
import java.io.IOException
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Fullscreen
import androidx.compose.material.icons.filled.FullscreenExit
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.annotation.OptIn
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.LoadEventInfo
import androidx.media3.exoplayer.source.MediaLoadData
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.ui.PlayerView
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.random.Random
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.consumer.PlayerRecoveryAction
import org.mediavault.consumer.R
import org.mediavault.consumer.ServeService
import org.mediavault.consumer.StreamBridgeHelper
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

private const val MAX_REMINT_ATTEMPTS = 3
private const val MAX_RECONNECT_ATTEMPTS = 3
private const val DEFAULT_RETRY_AFTER_SECS = 2L
private const val STABLE_READY_RESET_MS = 3_000L

// 30.8 audit §10.1 (playback-failure RCA): Media3's DEFAULT 8 s HTTP timeouts
// are SHORTER than the local server's legitimate cold-start (15 s) and
// mid-stream idle (20 s) windows — Media3 aborted healthy connections and
// the retry loop restarted from byte 0 every time. These sit above both.
private const val HTTP_CONNECT_TIMEOUT_MS = 30_000
private const val HTTP_READ_TIMEOUT_MS = 30_000

// Media3 load-control durations (patch 5.5: a byte budget alone does not map
// 1:1 to player behavior; durations + targetBufferBytes together do).
private const val MIN_BUFFER_MS = 15_000
private const val MAX_BUFFER_MS = 50_000
private const val BUFFER_FOR_PLAYBACK_MS = 1_500
private const val BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS = 3_000
private const val DEFAULT_TARGET_BUFFER_BYTES = 33_554_432L // 32 MiB (config default)

/**
 * Computes the retry delay honoring the server's minimum `Retry-After` floor
 * plus randomized jitter so multiple clients do not retry in lockstep.
 */
internal fun computeRetryDelayMs(
    retryAfterSecs: Long,
    jitterMs: Long = Random.nextLong(250L, 1_250L),
): Long = retryAfterSecs.coerceAtLeast(1L) * 1_000L + jitterMs.coerceAtLeast(0L)

internal fun clampTargetBufferBytes(targetBufferBytes: Long): Int =
    targetBufferBytes.coerceIn(1L, Int.MAX_VALUE.toLong()).toInt()

/**
 * SB-S7 Player: Media3/ExoPlayer against the local loopback `/m/{token}` server (P1.1, P1.2, P1.11).
 * Mints by exact [releaseId] via [SbAndroidCore.streamUrlForRelease] when available,
 * classifies HTTP 404 (auto re-mint + resume position), 502 (transient reconnect),
 * 416 (range diagnostic link), and copy-unavailable (explicit copy picker modal),
 * adds copy/quality switcher & fullscreen mode, and tucks transport internals under Advanced.
 */
@OptIn(UnstableApi::class)
@Composable
fun PlayerScreen(
    core: SbAndroidCore,
    kind: String,
    id: String,
    releaseId: String = "",
    onOpenStremio: () -> Unit = {},
    onOpenDiagnostics: () -> Unit = {},
    onSwitchRelease: (String) -> Unit = {},
) {
    val context = LocalContext.current
    val view = LocalView.current
    val scope = rememberCoroutineScope()

    var activeReleaseId by remember(releaseId, id) { mutableStateOf(releaseId) }
    var url by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(true) }
    var reconnecting by remember { mutableStateOf(false) }
    // audit §5.2: Retry-After seconds from the last transient failure (1.2s
    // floor; capped backoff up to 30s across repeats; reset on READY)
    var retryAfterSecs by remember { mutableStateOf(DEFAULT_RETRY_AFTER_SECS) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var recoveryAction by remember { mutableStateOf<PlayerRecoveryAction?>(null) }
    var attempt by remember { mutableIntStateOf(0) }
    var remintAttempts by remember { mutableIntStateOf(0) }
    var reconnectAttempts by remember { mutableIntStateOf(0) }
    var resumePositionMs by remember { mutableLongStateOf(0L) }
    var retryJob by remember { mutableStateOf<Job?>(null) }
    var readyResetJob by remember { mutableStateOf<Job?>(null) }

    var titleLabel by remember(id) { mutableStateOf(id.substringBefore(':')) }
    var availableStreams by remember { mutableStateOf<JSONArray?>(null) }
    var showCopyPicker by remember { mutableStateOf(false) }
    var showTransportAdvanced by remember { mutableStateOf(false) }
    var fullscreen by remember { mutableStateOf(false) }

    // Cancel any pending backoff retry if the screen leaves composition
    DisposableEffect(Unit) {
        onDispose {
            retryJob?.cancel()
            readyResetJob?.cancel()
        }
    }

    // Keep screen awake during active playback
    DisposableEffect(context) {
        val window = (context as? Activity)?.window
        window?.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        onDispose { window?.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
    }

    // Fullscreen immersive system bar toggle
    DisposableEffect(fullscreen, view) {
        val window = (context as? Activity)?.window
        val controller = window?.let { WindowCompat.getInsetsController(it, view) }
        if (fullscreen && controller != null) {
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        }
        onDispose {
            controller?.show(WindowInsetsCompat.Type.systemBars())
        }
    }

    // Load title metadata + copy options for switcher
    LaunchedEffect(id) {
        withContext(Dispatchers.IO) {
            val baseId = id.substringBefore(':')
            runCatching { JSONObject(ffi { core.titleDetail(baseId) }) }.onSuccess { detail ->
                withContext(Dispatchers.Main) {
                    titleLabel = detail.optString("primary_title").ifBlank { baseId }
                    availableStreams = detail.optJSONArray("streams")
                    if (activeReleaseId.isBlank()) {
                        activeReleaseId = detail.optJSONArray("streams")?.optJSONObject(0)?.optString("release_id").orEmpty()
                    }
                }
            }
        }
    }

    // Mint a fresh loopback URL for exact activeReleaseId (or legacy kind/id fallback)
    LaunchedEffect(kind, id, activeReleaseId, attempt) {
        loading = true
        error = null
        recoveryAction = null
        url = null
        withContext(Dispatchers.IO) {
            try {
                // Playback-audit P0: the cleartext-policy preflight MUST come
                // before Media3 init — on API 28–36 the platform denies
                // cleartext to 127.0.0.1 unless the app declares the loopback
                // NSC rule, and the failure surfaces as a vague ExoPlayer
                // "Source error" with zero server-side traffic.
                val policyOk = android.security.NetworkSecurityPolicy.getInstance()
                    .isCleartextTrafficPermitted("127.0.0.1")
                if (!policyOk) {
                    throw MvException(
                        JSONObject()
                            .put("domain", "playback")
                            .put("code", "E_NETWORK_POLICY")
                            .put("kind", "config")
                            .put("detail",
                                "Android network policy blocks HTTP to 127.0.0.1 (cleartext). " +
                                    "The app's network_security_config must allow cleartext for the loopback endpoint.")
                            .put("retriable", false)
                            .toString()
                    )
                }
                ServeService.ensureServerRunning(context, core)
                // Playback-audit P1: stored-handle status is not authoritative —
                // probe the real listener before minting the playback URL.
                val status = ffi { core.serveStatusInfo() }
                val probeUrl = "http://127.0.0.1:${status.port}/healthz"
                val healthy = runCatching {
                    val c = java.net.URL(probeUrl).openConnection() as java.net.HttpURLConnection
                    c.connectTimeout = 3000
                    c.readTimeout = 3000
                    val code = c.responseCode
                    c.disconnect()
                    code in 200..299
                }.getOrDefault(false)
                if (!healthy) {
                    throw MvException(
                        JSONObject()
                            .put("domain", "playback")
                            .put("code", "E_SERVER_UNREACHABLE")
                            .put("kind", "runtime")
                            .put("detail", "Local StreamBridge server is not responding on port ${status.port} — restart playback to relaunch it.")
                            .put("retriable", true)
                            .toString()
                    )
                }
                val freshUrl = if (activeReleaseId.isNotBlank()) {
                    ffi { core.streamUrlForRelease(activeReleaseId, true) }
                } else {
                    ffi { core.streamUrl(kind, id) }
                }
                withContext(Dispatchers.Main) {
                    url = freshUrl
                    loading = false
                    reconnecting = false
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) {
                    error = e
                    loading = false
                    reconnecting = false
                }
            }
        }
    }

    Column(Modifier.fillMaxSize()) {
        if (!fullscreen) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Column(Modifier.weight(1f)) {
                    Text(titleLabel, style = MaterialTheme.typography.titleMedium)
                    val activeCopyName = remember(activeReleaseId, availableStreams) {
                        val arr = availableStreams ?: return@remember ""
                        (0 until arr.length())
                            .map { arr.getJSONObject(it) }
                            .firstOrNull { it.optString("release_id") == activeReleaseId }
                            ?.optString("name")
                            .orEmpty()
                    }
                    val subtitle = listOfNotNull(
                        id.substringAfter(':', "").takeIf { it.isNotBlank() }?.let { "Episode $it" },
                        activeCopyName.takeIf { it.isNotBlank() },
                    ).joinToString(" • ")
                    if (subtitle.isNotBlank()) {
                        Text(subtitle, style = MaterialTheme.typography.bodySmall)
                    }
                }
                if (reconnecting) {
                    StatusChip("Reconnecting…", MvColors.StatusWarn)
                }
                if ((availableStreams?.length() ?: 0) > 1) {
                    OutlinedButton(
                        onClick = { showCopyPicker = true },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("player_switch_copy_button"),
                    ) {
                        Icon(Icons.Default.Tune, contentDescription = null)
                        Spacer(Modifier.width(6.dp))
                        Text("Copy")
                    }
                }
            }
        }

        if (loading) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        }

        url?.let { u ->
            val player = remember(u) {
                // 30.8 audit §10.1/§10.2 + playback-failure RCA: the stock
                // ExoPlayer uses Media3's DEFAULT 8-second connect/read
                // timeouts, but the local StreamBridge server legitimately
                // withholds response headers for up to 15 s (cold start:
                // engine build + first Telegram record) and tolerates 20 s
                // gaps between records (mid-stream idle). Media3 aborted
                // connections the server considered healthy, and every retry
                // restarted from byte 0 — producing the reported "bytes
                // downloaded 7 MB / served 34 MB / no playback" signature.
                // Fix: explicit HTTP timeouts ABOVE the server's deadlines.
                val httpFactory = androidx.media3.datasource.DefaultHttpDataSource.Factory()
                    .setConnectTimeoutMs(HTTP_CONNECT_TIMEOUT_MS)
                    .setReadTimeoutMs(HTTP_READ_TIMEOUT_MS)
                    .setAllowCrossProtocolRedirects(true)
                // 30.8 audit §10.2 (patch 5.5): wire `playback.target_buffer_bytes`
                // (previously a dead setting) into Media3's load control.
                val targetBufferBytes = runCatching {
                    JSONObject(ffi { core.playbackConfig() })
                        .optLong("target_buffer_bytes", DEFAULT_TARGET_BUFFER_BYTES)
                }.getOrDefault(DEFAULT_TARGET_BUFFER_BYTES)
                val loadControl = DefaultLoadControl.Builder()
                    .setBufferDurationsMs(
                        MIN_BUFFER_MS,
                        MAX_BUFFER_MS,
                        BUFFER_FOR_PLAYBACK_MS,
                        BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS,
                    )
                    .setTargetBufferBytes(clampTargetBufferBytes(targetBufferBytes))
                    .build()
                ExoPlayer.Builder(context)
                    .setMediaSourceFactory(
                        DefaultMediaSourceFactory(httpFactory)
                            .setLoadErrorHandlingPolicy(
                                DefaultLoadErrorHandlingPolicy()
                            )
                    )
                    .setLoadControl(loadControl)
                    .build()
                    .apply {
                    val activePlayer = this
                    // 30.8 audit §10.4: player-side networking telemetry —
                    // the Rust server cannot know whether Media3 decoded the
                    // bytes; log load errors/buffering so client-side causes
                    // are distinguishable from server-side ones in bug reports.
                    addAnalyticsListener(object : AnalyticsListener {
                        override fun onLoadError(
                            eventTime: AnalyticsListener.EventTime,
                            loadEventInfo: LoadEventInfo,
                            mediaLoadData: MediaLoadData,
                            error: IOException,
                            wasCanceled: Boolean,
                        ) {
                            android.util.Log.w(
                                "MVPlayer",
                                "load error uri=${loadEventInfo.uri} bytes=${loadEventInfo.bytesLoaded} " +
                                    "canceled=$wasCanceled: ${error.message}",
                                error,
                            )
                        }

                        override fun onVideoInputFormatChanged(
                            eventTime: AnalyticsListener.EventTime,
                            format: Format,
                            decoderReuseEvaluation: DecoderReuseEvaluation?,
                        ) {
                            android.util.Log.i("MVPlayer", "video input format: ${format.sampleMimeType} ${format.width}x${format.height}")
                        }
                    })
                    addListener(object : Player.Listener {
                        override fun onPlaybackStateChanged(playbackState: Int) {
                            if (playbackState == Player.STATE_READY && resumePositionMs > 0L) {
                                seekTo(resumePositionMs)
                                resumePositionMs = 0L
                            }
                            // audit §3.6: reset backoff/retry counters only after
                            // playback stays healthy in STATE_READY for a short window.
                            if (playbackState == Player.STATE_READY) {
                                readyResetJob?.cancel()
                                readyResetJob = scope.launch {
                                    delay(STABLE_READY_RESET_MS)
                                    if (activePlayer.playbackState == Player.STATE_READY) {
                                        retryAfterSecs = DEFAULT_RETRY_AFTER_SECS
                                        reconnectAttempts = 0
                                        remintAttempts = 0
                                    }
                                }
                            } else {
                                readyResetJob?.cancel()
                            }
                        }

                        override fun onPlayerError(playbackError: PlaybackException) {
                            readyResetJob?.cancel()
                            retryJob?.cancel()
                            val currentPos = currentPosition.coerceAtLeast(0L)
                            val httpCause = findHttpStatusCause(playbackError)
                            // audit §3.6 / §5.2: honor the server's Retry-After on the
                            // cold-start 503 — never re-hit the server sooner than told;
                            // capped exponential backoff for repeated transients.
                            retryAfterSecs = extractRetryAfterSeconds(playbackError)
                                ?: (retryAfterSecs * 2).coerceAtMost(30)
                            val classified = if (httpCause != null) {
                                StreamBridgeHelper.classifyHttpStatus(httpCause)
                            } else {
                                StreamBridgeHelper.classifyPlaybackMessage(playbackError.message)
                            }

                            when {
                                // audit P1: policy blocks are config faults —
                                // surface the remedy, never retry.
                                classified == PlayerRecoveryAction.NETWORK_POLICY_BLOCKED -> {
                                    reconnecting = false
                                    recoveryAction = classified
                                    error = MvException(
                                        JSONObject()
                                            .put("domain", "playback")
                                            .put("code", "E_NETWORK_POLICY")
                                            .put("kind", "config")
                                            .put("detail",
                                                "Android network security policy blocks the local playback endpoint (cleartext to 127.0.0.1). " +
                                                    "Reinstall/patch the APK with the loopback network_security_config, or contact support.")
                                            .put("retriable", false)
                                            .toString()
                                    )
                                }
                                classified == PlayerRecoveryAction.REMINT_SAME_RELEASE &&
                                    remintAttempts < MAX_REMINT_ATTEMPTS -> {
                                    resumePositionMs = currentPos
                                    remintAttempts += 1
                                    reconnecting = true
                                    // 30.8 audit (playback-failure RCA §2): the remint
                                    // branch previously retried with NO delay at all
                                    // (retryAfterSecs was computed but unused here) —
                                    // an immediate tight loop against the server. Honor
                                    // the same jittered backoff as the reconnect branch.
                                    val waitMs = computeRetryDelayMs(retryAfterSecs)
                                    retryJob = scope.launch {
                                        delay(waitMs)
                                        attempt += 1
                                    }
                                }
                                classified == PlayerRecoveryAction.RECONNECTING_RETRY &&
                                    reconnectAttempts < MAX_RECONNECT_ATTEMPTS -> {
                                    resumePositionMs = currentPos
                                    reconnectAttempts += 1
                                    reconnecting = true
                                    val waitMs = computeRetryDelayMs(retryAfterSecs)
                                    retryJob = scope.launch {
                                        delay(waitMs)
                                        attempt += 1
                                    }
                                }
                                else -> {
                                    reconnecting = false
                                    recoveryAction = classified
                                    // 30.5: when retries are exhausted on a
                                    // transient failure, say WHY in plain words
                                    // instead of a bare "Source error".
                                    val hint = when (classified) {
                                        PlayerRecoveryAction.RECONNECTING_RETRY ->
                                            "Streaming could not start in time — Telegram may be throttling this account " +
                                                "(cooldown after heavy activity such as discovery or integrity scans). " +
                                                "Wait a minute and tap Retry."
                                        else -> playbackError.message ?: "Playback interrupted"
                                    }
                                    error = MvException(
                                        JSONObject()
                                            .put("domain", "playback")
                                            .put(
                                                "code",
                                                if (httpCause != null) "HTTP_$httpCause" else playbackError.errorCodeName,
                                            )
                                            .put("kind", "network")
                                            .put("detail", hint)
                                            .put("retriable", true)
                                            .toString()
                                    )
                                }
                            }
                        }
                    })
                    setMediaItem(MediaItem.fromUri(u))
                    prepare()
                    playWhenReady = true
                }
            }
            DisposableEffect(player) {
                onDispose {
                    readyResetJob?.cancel()
                    player.release()
                }
            }

            Box(
                Modifier
                    .fillMaxWidth()
                    .then(if (fullscreen) Modifier.weight(1f) else Modifier.aspectRatio(16f / 9f)),
            ) {
                AndroidView(
                    factory = { ctx ->
                        PlayerView(ctx).apply {
                            this.player = player
                            // 30.8 audit §10.3: the local server streams the ORIGINAL
                            // container bytes — embedded audio/subtitle tracks are NOT
                            // removed. Media3 exposes them for supported containers,
                            // so the track selector stays available instead of being
                            // hidden globally on an unverified assumption.
                            setShowSubtitleButton(true)
                        }
                    },
                    update = { viewRef ->
                        if (viewRef.player !== player) viewRef.player = player
                    },
                    modifier = Modifier.fillMaxSize().testTag("player_view"),
                )
                IconButton(
                    onClick = { fullscreen = !fullscreen },
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(8.dp)
                        .testTag("player_fullscreen_toggle"),
                ) {
                    Icon(
                        if (fullscreen) Icons.Default.FullscreenExit else Icons.Default.Fullscreen,
                        contentDescription = if (fullscreen) "Exit fullscreen" else "Enter fullscreen",
                    )
                }
            }

            if (!fullscreen) {
                Column(
                    Modifier
                        .weight(1f)
                        .verticalScroll(rememberScrollState())
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text(
                        stringResource(R.string.player_loopback_note),
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedButton(
                            onClick = {
                                retryJob?.cancel()
                                readyResetJob?.cancel()
                                retryAfterSecs = DEFAULT_RETRY_AFTER_SECS
                                remintAttempts = 0
                                reconnectAttempts = 0
                                attempt += 1
                            },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("player_retry_button"),
                        ) {
                            Text("Refresh stream")
                        }
                        TextButton(
                            onClick = onOpenStremio,
                            modifier = Modifier.heightIn(min = 48.dp).testTag("player_open_stremio_button"),
                        ) {
                            Text("Connect Stremio")
                        }
                    }

                    TextButton(
                        onClick = { showTransportAdvanced = !showTransportAdvanced },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("player_advanced_transport_toggle"),
                    ) {
                        Text(if (showTransportAdvanced) "Hide advanced transport info" else "Advanced transport info")
                    }
                    if (showTransportAdvanced) {
                        Card(Modifier.fillMaxWidth()) {
                            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                Text("Local loopback session URL", style = MaterialTheme.typography.labelMedium)
                                Text(u, style = MaterialTheme.typography.bodySmall)
                                OutlinedButton(
                                    onClick = { copyToClipboard(context, "Stream URL", u) },
                                    modifier = Modifier.heightIn(min = 48.dp).testTag("player_copy_url_button"),
                                ) {
                                    Text("Copy URL")
                                }
                            }
                        }
                    }
                }
            }
        }

        error?.let { err ->
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                val actionHint = when (recoveryAction) {
                    PlayerRecoveryAction.RANGE_INTERNAL_ERROR ->
                        "The player received an out-of-range HTTP 416 response from the local engine."
                    PlayerRecoveryAction.COPY_UNAVAILABLE ->
                        "This copy appears unavailable or withdrawn. Choose another copy below."
                    else -> err.headline
                }
                ErrorCard(
                    headline = actionHint,
                    detail = err.detail,
                    retriable = true,
                    onRetry = {
                        retryJob?.cancel()
                        readyResetJob?.cancel()
                        retryAfterSecs = DEFAULT_RETRY_AFTER_SECS
                        remintAttempts = 0
                        reconnectAttempts = 0
                        attempt += 1
                    },
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (recoveryAction == PlayerRecoveryAction.RANGE_INTERNAL_ERROR) {
                        OutlinedButton(
                            onClick = onOpenDiagnostics,
                            modifier = Modifier.heightIn(min = 48.dp).testTag("player_open_diagnostics_button"),
                        ) {
                            Text("Open Diagnostics")
                        }
                    }
                    if ((availableStreams?.length() ?: 0) > 0) {
                        OutlinedButton(
                            onClick = { showCopyPicker = true },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("player_choose_copy_button"),
                        ) {
                            Text("Choose another copy")
                        }
                    }
                }
            }
        }
    }

    if (showCopyPicker) {
        val copies = availableStreams
        AlertDialog(
            onDismissRequest = { showCopyPicker = false },
            title = { Text("Choose copy") },
            text = {
                if (copies == null || copies.length() == 0) {
                    Text("No alternate copies available for this title.")
                } else {
                    LazyColumn(Modifier.heightIn(max = 320.dp)) {
                        items(count = copies.length(), key = { i -> "copy_$i" }) { i ->
                            val c = copies.getJSONObject(i)
                            val rid = c.optString("release_id")
                            val isSelected = rid == activeReleaseId
                            ListRow(
                                title = c.optString("name").ifBlank { rid },
                                subtitle = c.optString("description"),
                                chip = if (isSelected) "Current" else "Play",
                                chipColor = if (isSelected) MvColors.StatusOk else MvColors.StreamBridgeAccent,
                                onClick = {
                                    showCopyPicker = false
                                    if (rid.isNotBlank() && rid != activeReleaseId) {
                                        retryJob?.cancel()
                                        readyResetJob?.cancel()
                                        retryAfterSecs = DEFAULT_RETRY_AFTER_SECS
                                        activeReleaseId = rid
                                        remintAttempts = 0
                                        reconnectAttempts = 0
                                        onSwitchRelease(rid)
                                    }
                                },
                            )
                            HorizontalDivider()
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(
                    onClick = { showCopyPicker = false },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) {
                    Text("Close")
                }
            },
        )
    }
}

/** audit §3.6 / §5.2: extract Retry-After (seconds) case-insensitively from Media3 headerFields. */
internal fun parseRetryAfterHeaderSeconds(headerFields: Map<*, List<*>?>?): Long? {
    val raw = headerFields
        ?.entries
        ?.firstOrNull { (key, _) -> (key as? String)?.equals("Retry-After", ignoreCase = true) == true }
        ?.value
        ?.firstOrNull()
        ?.toString()
        ?.trim()
        ?: return null
    return raw.toLongOrNull()?.coerceIn(1L, 60L)
}

/** audit §5.2: read Retry-After (seconds) from Media3's InvalidResponseCodeException. */
private fun extractRetryAfterSeconds(error: Throwable?): Long? {
    var cur: Throwable? = error
    var depth = 0
    while (cur != null && depth < 12) {
        if (cur is HttpDataSource.InvalidResponseCodeException) {
            parseRetryAfterHeaderSeconds(cur.headerFields)?.let { return it }
        }
        cur = cur.cause
        depth++
    }
    return null
}

private fun findHttpStatusCause(error: Throwable?): Int? {
    var cur: Throwable? = error
    var depth = 0
    while (cur != null && depth < 12) {
        if (cur is HttpDataSource.InvalidResponseCodeException) {
            return cur.responseCode
        }
        cur = cur.cause
        depth++
    }
    return null
}
