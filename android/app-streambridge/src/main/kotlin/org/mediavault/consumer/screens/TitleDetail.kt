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
 * SB-S6 Title detail: hero, selectable episodes (each passing its exact release_id),
 * per-copy stream selection for movies (P1.1), expandable Advanced integrity check,
 * and single-mint handoff to PlayerScreen.
 */
@Composable
fun TitleDetailScreen(
    core: SbAndroidCore,
    titleId: String,
    onPlay: (kind: String, id: String, releaseId: String) -> Unit,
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
    var showAdvancedIntegrity by remember { mutableStateOf(false) }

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

    fun startPlayback(kind: String, playId: String, releaseId: String) {
        startingPlay = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                ServeService.ensureServerRunning(context, core)
                withContext(Dispatchers.Main) {
                    startingPlay = false
                    onPlay(kind, playId, releaseId)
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
                                if (kind == "series" && episodes != null && episodes.length() > 0) {
                                    val e0 = episodes.getJSONObject(0)
                                    val defaultId = "$titleId:${e0.optInt("season")}:${e0.optInt("episode")}"
                                    val defaultRid = e0.optString("release_id")
                                    startPlayback("series", defaultId, defaultRid)
                                } else {
                                    val defaultRid = streams?.optJSONObject(0)?.optString("release_id").orEmpty()
                                    startPlayback(kind, titleId, defaultRid)
                                }
                            },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("title_watch_button"),
                        ) {
                            val label = when {
                                startingPlay -> "Starting server…"
                                kind == "series" && episodes != null && episodes.length() > 0 -> "Play first episode"
                                else -> "Watch"
                            }
                            Text(label)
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
                        "ep_${e.optInt("season")}_${e.optInt("episode")}_${e.optString("release_id")}_$i"
                    }) { i ->
                        val e = episodes.getJSONObject(i)
                        val season = e.optInt("season")
                        val epNum = e.optInt("episode")
                        val epTitle = e.optString("episode_title")
                            .ifBlank { e.optString("title", "Episode $epNum") }
                        val epReleaseId = e.optString("release_id")
                        val playId = "$titleId:$season:$epNum"
                        ListRow(
                            title = "S${season}:E${epNum}",
                            subtitle = epTitle,
                            chip = "Play",
                            chipColor = MvColors.StreamBridgeAccent,
                            onClick = if (!startingPlay) {
                                { startPlayback("series", playId, epReleaseId) }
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
                        ListRow(
                            title = s.optString("name").ifBlank { "Stream" },
                            subtitle = s.optString("description"),
                            chip = if (kind == "movie" || rid.isNotBlank()) "Play" else null,
                            chipColor = MvColors.StreamBridgeAccent,
                            onClick = if (!startingPlay) {
                                { startPlayback(kind, titleId, rid) }
                            } else null,
                        )
                        HorizontalDivider()
                    }

                    item(key = "advanced_integrity_toggle") {
                        TextButton(
                            onClick = { showAdvancedIntegrity = !showAdvancedIntegrity },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("title_advanced_integrity_toggle"),
                        ) {
                            Text(
                                if (showAdvancedIntegrity) {
                                    "Hide advanced integrity verification"
                                } else {
                                    "Advanced integrity verification"
                                }
                            )
                        }
                        if (showAdvancedIntegrity) {
                            Card(Modifier.fillMaxWidth()) {
                                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                    Text(
                                        "Verifies encrypted record chunks on disk against each release manifest's Merkle root.",
                                        style = MaterialTheme.typography.bodySmall,
                                    )
                                    for (i in 0 until streams.length()) {
                                        val s = streams.getJSONObject(i)
                                        val rid = s.optString("release_id")
                                        val name = s.optString("name").ifBlank { rid }
                                        if (rid.isNotBlank()) {
                                            OutlinedButton(
                                                enabled = !checkingIntegrity,
                                                onClick = { runIntegrity(rid) },
                                                modifier = Modifier
                                                    .fillMaxWidth()
                                                    .heightIn(min = 48.dp)
                                                    .testTag("check_integrity_$rid"),
                                            ) {
                                                Text(
                                                    if (checkingIntegrity) {
                                                        "Checking ciphertext integrity…"
                                                    } else {
                                                        "Verify ciphertext integrity: $name"
                                                    }
                                                )
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showIntegrity) {
        integrity?.let { rep ->
            // Follow-up2 analysis: THREE distinct outcomes, never conflated:
            //  1. root_present=false  → the manifest predates the Merkle-root
            //     field — integrity is UNVERIFIABLE, not failed. Every record
            //     still decrypted cleanly, which is why playback is fine.
            //  2. root_matches        → intact end to end.
            //  3. mismatch            → real digest divergence and/or records
            //     that failed to FETCH during the scan (a network blip is NOT
            //     corruption evidence; re-run the check before concluding).
            val rootPresent = rep.optBoolean("root_present", rep.has("expected_root") && !rep.isNull("expected_root"))
            val ok = rep.optBoolean("root_matches")
            val unfetchable = rep.optJSONArray("unfetchable_records")
            val unfetchableCount = unfetchable?.length() ?: 0
            val title = when {
                !rootPresent -> "Ciphertext integrity: NOT VERIFIABLE"
                ok -> "Ciphertext integrity: MATCH"
                else -> "Ciphertext integrity: MISMATCH"
            }
            AlertDialog(
                onDismissRequest = { showIntegrity = false },
                title = { Text(title) },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text("records verified: ${rep.optLong("record_count")}", style = tabularBodySmall())
                        Text("computed root: ${rep.optString("computed_root")}", style = MaterialTheme.typography.bodySmall)
                        rep.optString("expected_root").takeIf { rootPresent }?.let {
                            Text("manifest root: $it", style = MaterialTheme.typography.bodySmall)
                        }
                        when {
                            !rootPresent -> Text(
                                "This release's manifest predates the integrity-root feature, so a Merkle comparison is not possible. " +
                                    "Every record that was read decrypted cleanly — if playback works, the ciphertext you are streaming is authentic.",
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            ok -> {}
                            else -> {
                                if (unfetchableCount > 0) {
                                    Text(
                                        "$unfetchableCount record(s) could not be FETCHED during the scan (network/Telegram) — this is NOT evidence of corruption. Re-run the verification on a stable connection before concluding anything is damaged.",
                                        color = MaterialTheme.colorScheme.error,
                                    )
                                }
                                val corruptArr = rep.optJSONArray("corrupt_records")
                                val corruptCount = corruptArr?.length() ?: 0
                                if (corruptCount > 0) {
                                    Text(
                                        "corrupt records (failed decryption): ${corruptArr?.join(", ")}",
                                        color = MaterialTheme.colorScheme.error,
                                    )
                                } else if (unfetchableCount > 0) {
                                    Text("corrupt records: none confirmed — every fetched record decrypted cleanly.", style = tabularBodySmall())
                                }
                            }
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
}
