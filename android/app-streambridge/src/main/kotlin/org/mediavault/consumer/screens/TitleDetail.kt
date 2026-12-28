package org.mediavault.consumer.screens

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import coil.compose.AsyncImage
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.ServeService
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

/**
 * SB-S6 Title detail: hero (artwork-or-initial, never-invented runtime),
 * selectable episode list for series (B-13) / quality ladder for movies,
 * Watch auto-starts the local server if stopped (B-11) without double-minting
 * tokens (B-20), plus per-stream integrity check.
 */
@Composable
fun TitleDetailScreen(
    core: SbAndroidCore,
    titleId: String,
    onPlay: (kind: String, id: String) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var detail by remember { mutableStateOf<JSONObject?>(null) }
    var loading by remember { mutableStateOf(true) }
    var startingPlay by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var integrity by remember { mutableStateOf<JSONObject?>(null) }
    var showIntegrity by remember { mutableStateOf(false) }
    var checkingIntegrity by remember { mutableStateOf(false) }

    fun load() {
        loading = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val obj = JSONObject(ffi { core.titleDetail(titleId) })
                withContext(Dispatchers.Main) { detail = obj; loading = false }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { error = e; loading = false }
            }
        }
    }

    fun startPlayback(kind: String, playId: String) {
        startingPlay = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                // B-11: ensure local loopback server & FGS are active BEFORE Player mints /m/{token}
                // B-20: do NOT mint a discarded token here; Player mints once.
                ServeService.ensureServerRunning(context, core)
                withContext(Dispatchers.Main) {
                    startingPlay = false
                    onPlay(kind, playId)
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { startingPlay = false; error = e }
            }
        }
    }

    fun runIntegrity(releaseId: String) {
        checkingIntegrity = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val rep = JSONObject(ffi { core.verifyRelease(releaseId) })
                withContext(Dispatchers.Main) {
                    checkingIntegrity = false
                    integrity = rep
                    showIntegrity = true
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { checkingIntegrity = false; error = e }
            }
        }
    }

    LaunchedEffect(titleId) { load() }

    Column(Modifier.fillMaxSize().padding(16.dp)) {
        if (loading && detail == null) {
            Box(Modifier.fillMaxWidth().padding(32.dp)) {
                CircularProgressIndicator()
            }
        }

        error?.let {
            ErrorCard(
                it.headline,
                it.detail,
                it.retriable,
                onRetry = { if (detail == null) load() else error = null },
            )
            Spacer(Modifier.height(8.dp))
        }

        detail?.let { d ->
            val kind = d.optString("kind", "movie")
            val primaryTitle = d.optString("primary_title").ifBlank { titleId }
            val posterUrl = d.optString("poster_url").takeIf { it.isNotBlank() && it != "null" }
            val synopsis = d.optString("synopsis").takeIf { it.isNotBlank() && it != "null" }
            val durationSec = d.optLong("duration_seconds", 0L)
            val genres = d.optJSONArray("genres")
            val episodes = d.optJSONArray("episodes")
            val streams = d.optJSONArray("streams")

            LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (posterUrl != null) {
                    item(key = "poster") {
                        AsyncImage(
                            model = posterUrl,
                            contentDescription = "$primaryTitle artwork",
                            contentScale = ContentScale.Crop,
                            modifier = Modifier.fillMaxWidth().height(200.dp),
                        )
                    }
                }
                item(key = "header") {
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(primaryTitle, style = MaterialTheme.typography.headlineSmall)
                        val meta = buildList {
                            d.optInt("year").takeIf { it != 0 }?.let { add(it.toString()) }
                            if (durationSec > 0L) add("${durationSec / 60} min")
                            add(if (kind == "series") "Series" else "Movie")
                        }.joinToString(" • ")
                        Text(meta, style = MaterialTheme.typography.bodyMedium)
                        if (genres != null && genres.length() > 0) {
                            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                for (i in 0 until genres.length().coerceAtMost(4)) {
                                    StatusChip(genres.getString(i))
                                }
                            }
                        }
                        if (synopsis != null) {
                            Text(synopsis, style = MaterialTheme.typography.bodySmall)
                        }
                        Spacer(Modifier.height(4.dp))
                        Button(
                            enabled = !startingPlay,
                            onClick = {
                                val defaultId = if (kind == "series" && episodes != null && episodes.length() > 0) {
                                    val e0 = episodes.getJSONObject(0)
                                    "$titleId:${e0.optInt("season")}:${e0.optInt("episode")}"
                                } else {
                                    titleId
                                }
                                startPlayback(kind, defaultId)
                            },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("title_watch_button"),
                        ) {
                            Text(if (startingPlay) "Starting server…" else "Watch")
                        }
                    }
                }

                if (episodes != null && episodes.length() > 0) {
                    item(key = "episodes_header") {
                        Text(
                            "Episodes",
                            style = MaterialTheme.typography.titleMedium,
                            modifier = Modifier.padding(top = 8.dp),
                        )
                    }
                    items(count = episodes.length(), key = { i ->
                        val e = episodes.getJSONObject(i)
                        "ep_${e.optInt("season")}_${e.optInt("episode")}_$i"
                    }) { i ->
                        val e = episodes.getJSONObject(i)
                        val season = e.optInt("season")
                        val epNum = e.optInt("episode")
                        val epTitle = e.optString("episode_title")
                            .ifBlank { e.optString("title", "Episode $epNum") }
                        val playId = "$titleId:$season:$epNum"
                        ListRow(
                            title = "S${season}:E${epNum}",
                            subtitle = epTitle,
                            chip = "Play",
                            chipColor = MvColors.StreamBridgeAccent,
                            onClick = if (!startingPlay) {
                                { startPlayback("series", playId) }
                            } else null,
                        )
                        HorizontalDivider()
                    }
                }

                if (streams != null && streams.length() > 0) {
                    item(key = "streams_header") {
                        Text(
                            "Available copies",
                            style = MaterialTheme.typography.titleMedium,
                            modifier = Modifier.padding(top = 8.dp),
                        )
                    }
                    items(count = streams.length(), key = { i ->
                        val s = streams.getJSONObject(i)
                        "stream_${s.optString("release_id")}_$i"
                    }) { i ->
                        val s = streams.getJSONObject(i)
                        val rid = s.optString("release_id")
                        Column {
                            ListRow(
                                title = s.optString("name").ifBlank { "Stream" },
                                subtitle = s.optString("description"),
                                chip = if (kind == "movie") "Play" else null,
                                chipColor = MvColors.StreamBridgeAccent,
                                onClick = if (kind == "movie" && !startingPlay) {
                                    { startPlayback("movie", titleId) }
                                } else null,
                            )
                            if (rid.isNotBlank()) {
                                TextButton(
                                    enabled = !checkingIntegrity,
                                    onClick = { runIntegrity(rid) },
                                    modifier = Modifier
                                        .padding(horizontal = 12.dp)
                                        .heightIn(min = 48.dp)
                                        .testTag("check_integrity_$rid"),
                                ) {
                                    Text(if (checkingIntegrity) "Checking integrity…" else "Check integrity")
                                }
                            }
                            HorizontalDivider()
                        }
                    }
                }
            }
        }
    }

    if (showIntegrity && integrity != null) {
        val rep = integrity!!
        val ok = rep.optBoolean("root_matches")
        AlertDialog(
            onDismissRequest = { showIntegrity = false },
            title = { Text(if (ok) "Integrity: MATCH" else "Integrity: MISMATCH") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("records: ${rep.optLong("record_count")}")
                    Text("computed root: ${rep.optString("computed_root")}")
                    if (!ok) {
                        Text(
                            "corrupt records: ${rep.optJSONArray("corrupt_records")?.join(", ") ?: "—"}",
                            color = MaterialTheme.colorScheme.error,
                        )
                    }
                }
            },
            confirmButton = {
                TextButton(
                    onClick = { showIntegrity = false },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("integrity_close_button"),
                ) {
                    Text("Close")
                }
            },
        )
    }
}
