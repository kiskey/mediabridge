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
import androidx.compose.runtime.saveable.rememberSaveable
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
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Tracks
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.PlayerView
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.flow.first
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

// 30.8 audit §10.1 (playback-failure RCA) + 30.10: Media3's DEFAULT 8 s
// HTTP timeouts are SHORTER than the local server's legitimate cold-start
// and mid-stream idle windows — Media3 aborted healthy connections and the
// retry loop restarted from byte 0 every time. 30.10 raises the SERVER
// deadlines to 60 s (aligned with record_deadline_seconds = 60, so a cold
// record under cooldown no longer 503s at 15 s); the client timeouts sit
// above them with margin.
private const val HTTP_CONNECT_TIMEOUT_MS = 90_000
private const val HTTP_READ_TIMEOUT_MS = 90_000

// Media3 load-control durations (patch 5.5: a byte budget alone does not map
// 1:1 to player behavior; durations + targetBufferBytes together do).
private const val MIN_BUFFER_MS = 15_000
private const val MAX_BUFFER_MS = 50_000
private const val BUFFER_FOR_PLAYBACK_MS = 1_500
private const val BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS = 3_000
private const val DEFAULT_TARGET_BUFFER_BYTES = 33_554_432L // 32 MiB (config default)

/**
 * 30.10: Media3 load-error policy for the local StreamBridge endpoint.
 *
 * The stock `DefaultLoadErrorHandlingPolicy` ignores the server's
 * `Retry-After` (5 s on cold-start timeout, 2 s on admission queue) and
 * gives up after 3 tight attempts (0/1/3 s) — which both hammers the server
 * during a Telegram flood-wait cooldown AND surfaces a PlaybackException
 * that the old onPlayerError handler answered by tearing the whole player
 * down and restarting from byte 0.
 *
 * This policy:
 *  - honors `Retry-After` verbatim when the server sends it (503 responses
 *    from the local server always do);
 *  - otherwise uses the stock backoff schedule;
 *  - allows up to MAX_LOAD_RETRIES in-place retries so multi-minute
 *    Telegram cooldowns are waited out WITHOUT destroying the player or
 *    its buffered container metadata.
 */
private const val MAX_LOAD_RETRIES = 12

internal fun resolveHttpRetryDelayMs(
    errorCount: Int,
    responseCode: Int?,
    headerFields: Map<String, List<String>>?,
): Long? {
    if (errorCount > MAX_LOAD_RETRIES) {
        return androidx.media3.common.C.TIME_UNSET
    }
    if (responseCode == 404 || responseCode == 410 || responseCode == 416) {
        return androidx.media3.common.C.TIME_UNSET
    }
    val retryAfter = headerFields?.entries
        ?.firstOrNull { it.key?.equals("Retry-After", ignoreCase = true) == true }
        ?.value?.firstOrNull()
        ?.trim()?.toLongOrNull()
    if (retryAfter != null && retryAfter in 1..600) {
        return retryAfter * 1_000L
    }
    return null
}

internal class CooldownAwareLoadErrorPolicy :
    androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy() {

    override fun getRetryDelayMsFor(
        loadErrorInfo: androidx.media3.exoplayer.upstream.LoadErrorHandlingPolicy.LoadErrorInfo,
    ): Long {
        val http = loadErrorInfo.exception as? HttpDataSource.InvalidResponseCodeException
        resolveHttpRetryDelayMs(
            errorCount = loadErrorInfo.errorCount,
            responseCode = http?.responseCode,
            headerFields = http?.headerFields,
        )?.let { return it }
        return super.getRetryDelayMsFor(loadErrorInfo)
    }

    override fun getMinimumLoadableRetryCount(dataType: Int): Int = MAX_LOAD_RETRIES
}

/**
 * Computes the retry delay honoring the server's minimum `Retry-After` floor
 * plus randomized jitter so multiple clients do not retry in lockstep.
 */
internal fun computeRetryDelayMs(
    retryAfterSecs: Long,
    jitterMs: Long = Random.nextLong(250L, 1_250L),
): Long = retryAfterSecs.coerceAtLeast(1L) * 1_000L + jitterMs.coerceAtLeast(0L)

/**
 * SB-S7 Player: Media3/ExoPlayer against the local loopback `/m/{token}` server (P1.1, P1.2, P1.11).
 * Mints by exact [releaseId] via [SbAndroidCore.streamUrlForRelease] when available,
 * classifies HTTP 404 (auto re-mint + resume position), 502 (transient reconnect),
 * 416 (range diagnostic link), and copy-unavailable (explicit copy picker modal),
 * adds copy/quality switcher & fullscreen mode, and tucks transport internals under Advanced.
 */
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
    val lifecycleOwner = LocalLifecycleOwner.current
    val scope = rememberCoroutineScope()

    var activeReleaseId by remember(releaseId, id) { mutableStateOf(releaseId) }
    var url by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(true) }
    var connecting by remember { mutableStateOf(false) }
    var reconnecting by remember { mutableStateOf(false) }
    // audit §5.2: Retry-After seconds from the last transient failure (1.2s
    // floor; capped backoff up to 30s across repeats; reset on READY)
    var retryAfterSecs by remember { mutableStateOf(DEFAULT_RETRY_AFTER_SECS) }
    var targetBufferBytes by remember { mutableLongStateOf(DEFAULT_TARGET_BUFFER_BYTES) }
    var trackWarning by remember { mutableStateOf<String?>(null) }
    var activePlayerRef by remember { mutableStateOf<ExoPlayer?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var recoveryAction by remember { mutableStateOf<PlayerRecoveryAction?>(null) }
    var attempt by remember { mutableIntStateOf(0) }
    var remintAttempts by remember { mutableIntStateOf(0) }
    var reconnectAttempts by remember { mutableIntStateOf(0) }
    var resumePositionMs by rememberSaveable(activeReleaseId) { mutableLongStateOf(0L) }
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

    // Mint a fresh loopback URL for the exact activeReleaseId.
    // 30.10: when the screen was opened WITHOUT a preselected copy
    // (activeReleaseId blank), WAIT for titleDetail to resolve the default
    // copy before minting — the old code raced ahead into the legacy
    // `streamUrl(kind, id)` fallback, which mints against
    // `network.advertise_host` (non-loopback in LAN mode → cleartext
    // blocked by the network security config) and then immediately reminted
    // when activeReleaseId landed, discarding the first token.
    LaunchedEffect(kind, id, activeReleaseId, attempt) {
        val haveRelease = activeReleaseId.isNotBlank()
        if (!haveRelease) {
            // give titleDetail a bounded window to pick the default copy
            val picked = withTimeoutOrNull(10_000L) {
                snapshotFlow { activeReleaseId }.first { it.isNotBlank() }
            }
            if (picked.isNullOrBlank() && availableStreams == null) {
                // no copy info at all — fall back to the legacy mint below
            } else if (picked.isNullOrBlank()) {
                error = MvException(
                    JSONObject()
                        .put("domain", "playback")
                        .put("code", "E_NO_COPY")
                        .put("kind", "usage")
                        .put("detail", "No playable copy for this title.")
                        .put("retriable", false)
                        .toString()
                )
                loading = false
                return@LaunchedEffect
            }
        }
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
                val fetchedBufferBytes = runCatching {
                    JSONObject(ffi { core.playbackConfig() })
                        .optLong("target_buffer_bytes", DEFAULT_TARGET_BUFFER_BYTES)
                }.getOrDefault(DEFAULT_TARGET_BUFFER_BYTES)
                val freshUrl = if (activeReleaseId.isNotBlank()) {
                    // loopback-only mint (127.0.0.1) — never advertise_host
                    ffi { core.streamUrlForRelease(activeReleaseId, true) }
                } else {
                    ffi { core.streamUrl(kind, id) }
                }
                withContext(Dispatchers.Main) {
                    targetBufferBytes = fetchedBufferBytes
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
                } else if (connecting) {
                    StatusChip("Connecting via Telegram…", MvColors.StatusWarn)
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
                // 30.8 audit §10.1/§10.2 + 30.10 RCA: the stock ExoPlayer
                // uses Media3's DEFAULT 8-second connect/read timeouts, but
                // the local StreamBridge server legitimately withholds
                // response headers for up to the cold-start deadline (engine
                // build + first Telegram record + flood-wait cooldown) and
                // tolerates long gaps between records mid-stream. Media3
                // aborted healthy connections, and every retry restarted
                // from byte 0. Fix: HTTP timeouts ABOVE the server's
                // deadlines (60 s each) — 90 s here.
                val httpFactory = androidx.media3.datasource.DefaultHttpDataSource.Factory()
                    .setConnectTimeoutMs(HTTP_CONNECT_TIMEOUT_MS)
                    .setReadTimeoutMs(HTTP_READ_TIMEOUT_MS)
                    .setAllowCrossProtocolRedirects(true)
                val loadControl = androidx.media3.exoplayer.DefaultLoadControl.Builder()
                    .setBufferDurationsMs(
                        MIN_BUFFER_MS,
                        MAX_BUFFER_MS,
                        BUFFER_FOR_PLAYBACK_MS,
                        BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS,
                    )
                    .setTargetBufferBytes(targetBufferBytes.coerceIn(1L, Int.MAX_VALUE.toLong()).toInt())
                    .build()
                ExoPlayer.Builder(context)
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(C.USAGE_MEDIA)
                            .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
                            .build(),
                        true,
                    )
                    .setHandleAudioBecomingNoisy(true)
                    .setWakeMode(C.WAKE_MODE_NETWORK)
                    .setMediaSourceFactory(
                        androidx.media3.exoplayer.source.DefaultMediaSourceFactory(httpFactory)
                            // 30.10: Retry-After-aware load-error policy. The
                            // stock policy retries 503/IOException with tight
                            // 0/1/3 s delays and only 3 attempts, exhausting
                            // the server's Telegram cooldown window and then
                            // tearing the player down via onPlayerError. This
                            // policy honors the server's Retry-After header
                            // (5 s cold-start, 2 s admission) and carries a
                            // larger budget so cooldown waits are retried
                            // IN PLACE — no teardown, no byte-0 restart.
                            .setLoadErrorHandlingPolicy(CooldownAwareLoadErrorPolicy())
                    )
                    .setLoadControl(loadControl)
                    .build()
                    .apply {
                    val activePlayer = this
                    // 30.8 audit §10.4 / 30.10: player-side networking
                    // telemetry — log load errors with the URI and loaded
                    // byte count so client-side causes are distinguishable
                    // from server-side ones in bug reports (logcat: MVPlayer).
                    addAnalyticsListener(object : androidx.media3.exoplayer.analytics.AnalyticsListener {
                        override fun onLoadError(
                            eventTime: androidx.media3.exoplayer.analytics.AnalyticsListener.EventTime,
                            loadEventInfo: androidx.media3.exoplayer.source.LoadEventInfo,
                            mediaLoadData: androidx.media3.exoplayer.source.MediaLoadData,
                            error: IOException,
                            wasCanceled: Boolean,
                        ) {
                            android.util.Log.w(
                                "MVPlayer",
                                "load error token=${loadEventInfo.uri.lastPathSegment?.let { "<token:${it.length}>" } ?: "<none>"} " +
                                    "loaded=${loadEventInfo.bytesLoaded}B canceled=$wasCanceled: ${error.message}",
                                error,
                            )
                        }

                        override fun onVideoInputFormatChanged(
                            eventTime: androidx.media3.exoplayer.analytics.AnalyticsListener.EventTime,
                            format: androidx.media3.common.Format,
                            decoderReuseEvaluation: androidx.media3.exoplayer.DecoderReuseEvaluation?,
                        ) {
                            android.util.Log.i("MVPlayer", "video input format: ${format.sampleMimeType} ${format.width}x${format.height}")
                        }
                    })
                    addListener(object : Player.Listener {
                        override fun onPlaybackStateChanged(playbackState: Int) {
                            connecting = playbackState == Player.STATE_BUFFERING && activePlayer.isLoading
                            if (playbackState == Player.STATE_READY) {
                                connecting = false
                                reconnecting = false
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

                        override fun onIsLoadingChanged(isLoading: Boolean) {
                            connecting = isLoading && activePlayer.playbackState != Player.STATE_READY
                        }

                        override fun onTracksChanged(tracks: Tracks) {
                            val unsupportedAudio = tracks.groups.firstOrNull { group ->
                                group.type == C.TRACK_TYPE_AUDIO &&
                                    (0 until group.length).any { i -> !group.isTrackSupported(i) }
                            }
                            trackWarning = unsupportedAudio?.let { group ->
                                val mime = (0 until group.length)
                                    .firstOrNull { i -> !group.isTrackSupported(i) }
                                    ?.let { i -> group.getTrackFormat(i).sampleMimeType }
                                    ?: "audio"
                                "This copy includes an unsupported audio track ($mime) that may play silently without a decoder."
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
                                // 30.10: REMINT (token re-issue) is ONLY correct for
                                // a dead session token (404/410). For 502/503/transient
                                // transport failures the CooldownAwareLoadErrorPolicy
                                // has already retried IN PLACE 12 times; tearing the
                                // player down here destroys buffered container
                                // metadata and restarts from byte 0 — the exact
                                // loop that made playback never start. Final
                                // fallback: keep the SAME player and re-prepare
                                // after the server's Retry-After window.
                                classified == PlayerRecoveryAction.REMINT_SAME_RELEASE &&
                                    httpCause == 404 &&
                                    remintAttempts < MAX_REMINT_ATTEMPTS -> {
                                    resumePositionMs = currentPos
                                    remintAttempts += 1
                                    reconnecting = true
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
                                        try {
                                            delay(waitMs)
                                            // 30.10: re-prepare the SAME player instance
                                            // (keeps buffered metadata + position) instead
                                            // of reminting a token and rebuilding from 0.
                                            activePlayer.prepare()
                                        } finally {
                                            reconnecting = false
                                        }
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
                    if (resumePositionMs > 0L) {
                        setMediaItem(MediaItem.fromUri(u), resumePositionMs)
                    } else {
                        setMediaItem(MediaItem.fromUri(u))
                    }
                    prepare()
                    playWhenReady = true
                }
            }
            DisposableEffect(lifecycleOwner, player) {
                activePlayerRef = player
                val observer = LifecycleEventObserver { _, event ->
                    if (event == Lifecycle.Event.ON_STOP) {
                        resumePositionMs = player.currentPosition.coerceAtLeast(0L)
                        player.pause()
                    }
                }
                lifecycleOwner.lifecycle.addObserver(observer)
                onDispose {
                    lifecycleOwner.lifecycle.removeObserver(observer)
                    activePlayerRef = null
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
                            setShowBuffering(PlayerView.SHOW_BUFFERING_WHEN_PLAYING)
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
                    trackWarning?.let { warning ->
                        Surface(
                            color = MaterialTheme.colorScheme.secondaryContainer,
                            shape = MaterialTheme.shapes.small,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                warning,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                                modifier = Modifier.padding(10.dp),
                            )
                        }
                    }
                    Text(
                        stringResource(R.string.player_loopback_note),
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedButton(
                            onClick = {
                                resumePositionMs = activePlayerRef?.currentPosition?.coerceAtLeast(0L) ?: resumePositionMs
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
