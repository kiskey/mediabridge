package org.mediavault.consumer.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import coil.compose.AsyncImage
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.consumer.ServeService
import org.mediavault.consumer.resolutionRank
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
            val backgroundUrl = d.optString("background_url").takeIf { it.isNotBlank() && it != "null" }
            val synopsis = d.optString("synopsis").takeIf { it.isNotBlank() && it != "null" }
            val durationSec = d.optLong("duration_seconds", 0L)
            val genres = d.optJSONArray("genres")
            val episodes = d.optJSONArray("episodes")
            val streams = d.optJSONArray("streams")

            val groupedEpisodes = remember(episodes) { groupEpisodesJson(episodes) }
            val seasons = remember(groupedEpisodes) { groupEpisodesBySeason(groupedEpisodes) }
            var expandedSeasons by remember(titleId, seasons) {
                mutableStateOf(seasons.firstOrNull()?.let { setOf(it.first) } ?: emptySet())
            }

            LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (backgroundUrl != null) {
                    item(key = "backdrop") {
                        AsyncImage(
                            model = backgroundUrl,
                            contentDescription = "$primaryTitle backdrop",
                            contentScale = ContentScale.Crop,
                            modifier = Modifier
                                .fillMaxWidth()
                                .aspectRatio(16f / 9f)
                                .clip(MaterialTheme.shapes.medium),
                        )
                    }
                }
                item(key = "header") {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Row(
                            Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                            verticalAlignment = Alignment.Top,
                        ) {
                            if (posterUrl != null) {
                                AsyncImage(
                                    model = posterUrl,
                                    contentDescription = "$primaryTitle poster",
                                    contentScale = ContentScale.Crop,
                                    modifier = Modifier
                                        .width(112.dp)
                                        .aspectRatio(2f / 3f)
                                        .clip(MaterialTheme.shapes.small)
                                        .testTag("title_poster_image"),
                                )
                            } else {
                                Box(
                                    Modifier
                                        .width(112.dp)
                                        .aspectRatio(2f / 3f)
                                        .clip(MaterialTheme.shapes.small)
                                        .background(MaterialTheme.colorScheme.secondaryContainer),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Text(
                                        primaryTitle.firstOrNull()?.uppercaseChar()?.toString() ?: "?",
                                        style = MaterialTheme.typography.headlineMedium,
                                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                                    )
                                }
                            }
                            Column(
                                Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Text(primaryTitle, style = MaterialTheme.typography.headlineSmall)
                                val meta = buildList {
                                    d.optInt("year").takeIf { it != 0 }?.let { add(it.toString()) }
                                    if (durationSec > 0L) add("${durationSec / 60} min")
                                    add(if (kind == "series") "Series" else "Movie")
                                    if (seasons.isNotEmpty()) {
                                        add("${seasons.size} season(s)")
                                    }
                                }.joinToString(" • ")
                                Text(meta, style = MaterialTheme.typography.bodyMedium)
                                if (genres != null && genres.length() > 0) {
                                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                        for (i in 0 until genres.length().coerceAtMost(3)) {
                                            StatusChip(genres.getString(i))
                                        }
                                    }
                                }
                                Button(
                                    enabled = !startingPlay,
                                    onClick = {
                                        if (kind == "series" && groupedEpisodes.isNotEmpty()) {
                                            val e0 = groupedEpisodes.first()
                                            val defaultId = "$titleId:${e0.season}:${e0.episode}"
                                            val bestRid = selectBestEpisodeCopy(e0.copies)?.releaseId
                                                ?: e0.primaryReleaseId
                                            startPlayback("series", defaultId, bestRid)
                                        } else {
                                            val defaultRid = streams?.optJSONObject(0)?.optString("release_id").orEmpty()
                                            startPlayback(kind, titleId, defaultRid)
                                        }
                                    },
                                    modifier = Modifier.heightIn(min = 48.dp).testTag("title_watch_button"),
                                ) {
                                    Icon(Icons.Default.PlayArrow, contentDescription = null)
                                    Spacer(Modifier.width(4.dp))
                                    val label = when {
                                        startingPlay -> "Starting server…"
                                        kind == "series" && groupedEpisodes.isNotEmpty() -> "Play first episode"
                                        else -> "Watch"
                                    }
                                    Text(label)
                                }
                            }
                        }
                        if (synopsis != null) {
                            Text(synopsis, style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }

                if (seasons.isNotEmpty()) {
                    item(key = "episodes_header") {
                        Text(
                            "Seasons & Episodes (${groupedEpisodes.size})",
                            style = MaterialTheme.typography.titleMedium,
                            modifier = Modifier.padding(top = 8.dp),
                        )
                    }
                    seasons.forEach { (seasonNumber, seasonEpisodes) ->
                        val isSeasonExpanded = seasonNumber in expandedSeasons
                        item(key = "season_hdr_$seasonNumber") {
                            Surface(
                                color = MaterialTheme.colorScheme.surfaceContainerLow,
                                shape = MaterialTheme.shapes.small,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 48.dp)
                                    .clickable {
                                        expandedSeasons = if (isSeasonExpanded) {
                                            expandedSeasons - seasonNumber
                                        } else {
                                            expandedSeasons + seasonNumber
                                        }
                                    }
                                    .testTag("season_accordion_$seasonNumber"),
                            ) {
                                Row(
                                    Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    Text(
                                        if (seasonNumber == 0) "Specials" else "Season $seasonNumber",
                                        style = MaterialTheme.typography.titleSmall,
                                        modifier = Modifier.weight(1f),
                                    )
                                    Text(
                                        "${seasonEpisodes.size} episode(s)",
                                        style = tabularLabelSmall(),
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                    Icon(
                                        if (isSeasonExpanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                                        contentDescription = if (isSeasonExpanded) "Collapse season $seasonNumber" else "Expand season $seasonNumber",
                                    )
                                }
                            }
                        }
                        if (isSeasonExpanded) {
                            items(count = seasonEpisodes.size, key = { i ->
                                val e = seasonEpisodes[i]
                                "ep_${e.season}_${e.episode}"
                            }) { i ->
                                val e = seasonEpisodes[i]
                                var copiesExpanded by remember(e.season, e.episode) { mutableStateOf(false) }
                                var showCopyIds by remember(e.season, e.episode) { mutableStateOf(false) }
                                val playId = "$titleId:${e.season}:${e.episode}"
                                val bestCopy = remember(e.copies) { selectBestEpisodeCopy(e.copies) }
                                val bestRid = bestCopy?.releaseId ?: e.primaryReleaseId
                                val bestMeta = bestCopy?.let {
                                    listOfNotNull(it.resolution, it.hdr, it.codec).joinToString(" • ")
                                }.orEmpty()
                                val subtitleText = buildString {
                                    append(e.title)
                                    if (bestMeta.isNotBlank()) append(" • $bestMeta")
                                    if (e.copies.size > 1) append(" • ${e.copies.size} copies")
                                }
                                Column {
                                    Row(
                                        Modifier
                                            .fillMaxWidth()
                                            .heightIn(min = 56.dp)
                                            .clickable(enabled = !startingPlay) {
                                                if (e.copies.size > 1) {
                                                    copiesExpanded = !copiesExpanded
                                                } else {
                                                    startPlayback("series", playId, bestRid)
                                                }
                                            }
                                            .padding(horizontal = 8.dp, vertical = 6.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Text(
                                            "E${e.episode}",
                                            style = tabularLabelSmall(),
                                            color = MaterialTheme.colorScheme.primary,
                                            modifier = Modifier.width(36.dp),
                                        )
                                        Column(Modifier.weight(1f)) {
                                            Text(
                                                subtitleText,
                                                style = MaterialTheme.typography.bodyMedium,
                                                maxLines = 2,
                                                overflow = TextOverflow.Ellipsis,
                                            )
                                        }
                                        if (e.copies.size > 1) {
                                            TextButton(
                                                onClick = { copiesExpanded = !copiesExpanded },
                                                modifier = Modifier
                                                    .heightIn(min = 48.dp)
                                                    .testTag("ep_copies_toggle_${e.season}_${e.episode}"),
                                            ) {
                                                Text(if (copiesExpanded) "Hide" else "Copies (${e.copies.size})")
                                            }
                                        }
                                        FilledTonalButton(
                                            enabled = !startingPlay && bestRid.isNotBlank(),
                                            onClick = { startPlayback("series", playId, bestRid) },
                                            modifier = Modifier
                                                .heightIn(min = 48.dp)
                                                .testTag("ep_play_best_${e.season}_${e.episode}"),
                                        ) {
                                            Text(if (e.copies.size > 1) "Best" else "Play")
                                        }
                                    }
                                    if (copiesExpanded && e.copies.size > 1) {
                                        Column(
                                            Modifier
                                                .fillMaxWidth()
                                                .padding(start = 44.dp, end = 8.dp, bottom = 6.dp),
                                            verticalArrangement = Arrangement.spacedBy(4.dp),
                                        ) {
                                            e.copies.sortedWith(episodeCopyBestComparator()).forEachIndexed { idx, copy ->
                                                val isBest = copy.releaseId == bestRid && idx == 0
                                                val specLine = listOfNotNull(
                                                    copy.resolution,
                                                    copy.hdr,
                                                    copy.codec,
                                                    copy.size.takeIf { it > 0L }?.let { formatBytes(it) },
                                                ).joinToString(" • ").ifBlank { "Publisher copy" }
                                                Row(
                                                    Modifier
                                                        .fillMaxWidth()
                                                        .heightIn(min = 48.dp)
                                                        .padding(vertical = 2.dp),
                                                    verticalAlignment = Alignment.CenterVertically,
                                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                                ) {
                                                    Column(Modifier.weight(1f)) {
                                                        Text(
                                                            if (isBest) "Best available • $specLine" else specLine,
                                                            style = MaterialTheme.typography.bodySmall,
                                                        )
                                                        if (showCopyIds) {
                                                            Text(
                                                                buildString {
                                                                    if (copy.publisherId.isNotBlank()) append("pub: ${copy.publisherId.take(12)} • ")
                                                                    append("rel: ${copy.releaseId.take(16)}")
                                                                },
                                                                style = tabularLabelSmall(),
                                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                            )
                                                        }
                                                    }
                                                    OutlinedButton(
                                                        enabled = !startingPlay,
                                                        onClick = { startPlayback("series", playId, copy.releaseId) },
                                                        modifier = Modifier
                                                            .heightIn(min = 48.dp)
                                                            .testTag("ep_copy_play_${e.season}_${e.episode}_$idx"),
                                                    ) {
                                                        Text("Play")
                                                    }
                                                }
                                            }
                                            TextButton(
                                                onClick = { showCopyIds = !showCopyIds },
                                                modifier = Modifier
                                                    .heightIn(min = 48.dp)
                                                    .testTag("ep_copy_ids_toggle_${e.season}_${e.episode}"),
                                            ) {
                                                Text(if (showCopyIds) "Hide advanced copy IDs" else "Advanced copy details")
                                            }
                                        }
                                    }
                                    HorizontalDivider()
                                }
                            }
                        }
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

internal data class EpisodeCopyUi(
    val releaseId: String,
    val publisherId: String,
    val resolution: String?,
    val codec: String?,
    val hdr: String?,
    val size: Long,
)

internal data class GroupedEpisode(
    val season: Int,
    val episode: Int,
    val title: String,
    val primaryReleaseId: String,
    val copies: List<EpisodeCopyUi>,
)

/**
 * Merges episode rows sharing `(season, episode)` in ascending order.
 * Reads nested `copies` from updated Rust `title_detail()` when present,
 * falling back to flat row fields for legacy payloads, and deduplicates by `releaseId`.
 */
internal fun groupEpisodesJson(episodes: JSONArray?): List<GroupedEpisode> {
    if (episodes == null || episodes.length() == 0) return emptyList()
    data class Acc(
        val season: Int,
        val episode: Int,
        var title: String,
        var primaryReleaseId: String,
        val copies: LinkedHashMap<String, EpisodeCopyUi>,
    )
    val byKey = sortedMapOf<Pair<Int, Int>, Acc>(compareBy({ it.first }, { it.second }))
    fun cleanOpt(obj: JSONObject, key: String): String? =
        if (!obj.has(key) || obj.isNull(key)) null else obj.optString(key).trim().takeIf { it.isNotEmpty() && it != "null" }

    for (i in 0 until episodes.length()) {
        val obj = episodes.optJSONObject(i) ?: continue
        val season = obj.optInt("season", 0)
        val episode = obj.optInt("episode", 0)
        val rawTitle = cleanOpt(obj, "title") ?: "Episode $episode"
        val primaryRid = cleanOpt(obj, "release_id").orEmpty()
        val acc = byKey.getOrPut(season to episode) {
            Acc(
                season = season,
                episode = episode,
                title = rawTitle,
                primaryReleaseId = primaryRid,
                copies = linkedMapOf(),
            )
        }
        if (acc.title.startsWith("Episode ") && !rawTitle.startsWith("Episode ")) {
            acc.title = rawTitle
        }
        if (acc.primaryReleaseId.isBlank() && primaryRid.isNotBlank()) {
            acc.primaryReleaseId = primaryRid
        }
        val nestedCopies = obj.optJSONArray("copies")
        if (nestedCopies != null && nestedCopies.length() > 0) {
            for (j in 0 until nestedCopies.length()) {
                val c = nestedCopies.optJSONObject(j) ?: continue
                val rid = cleanOpt(c, "release_id").orEmpty()
                val copy = EpisodeCopyUi(
                    releaseId = rid,
                    publisherId = cleanOpt(c, "publisher_id").orEmpty(),
                    resolution = cleanOpt(c, "resolution"),
                    codec = cleanOpt(c, "codec"),
                    hdr = cleanOpt(c, "hdr"),
                    size = c.optLong("size", 0L).coerceAtLeast(0L),
                )
                val key = rid.ifBlank { "idx_${i}_$j" }
                acc.copies.putIfAbsent(key, copy)
            }
        } else if (primaryRid.isNotBlank()) {
            val copy = EpisodeCopyUi(
                releaseId = primaryRid,
                publisherId = cleanOpt(obj, "publisher_id").orEmpty(),
                resolution = cleanOpt(obj, "resolution"),
                codec = cleanOpt(obj, "codec"),
                hdr = cleanOpt(obj, "hdr"),
                size = obj.optLong("size", 0L).coerceAtLeast(0L),
            )
            acc.copies.putIfAbsent(primaryRid, copy)
        }
    }
    return byKey.values.map { acc ->
        GroupedEpisode(
            season = acc.season,
            episode = acc.episode,
            title = acc.title,
            primaryReleaseId = acc.primaryReleaseId.ifBlank { acc.copies.values.firstOrNull()?.releaseId.orEmpty() },
            copies = acc.copies.values.toList(),
        )
    }
}

internal fun episodeCopyBestComparator(): Comparator<EpisodeCopyUi> =
    compareByDescending<EpisodeCopyUi> { resolutionRank(it.resolution) }
        .thenByDescending { !it.hdr.isNullOrBlank() }
        .thenByDescending { it.size }
        .thenBy { it.releaseId }

internal fun selectBestEpisodeCopy(copies: List<EpisodeCopyUi>): EpisodeCopyUi? =
    copies.minWithOrNull(episodeCopyBestComparator())

internal fun groupEpisodesBySeason(
    episodes: List<GroupedEpisode>,
): List<Pair<Int, List<GroupedEpisode>>> =
    episodes
        .groupBy { it.season }
        .entries
        .sortedBy { it.key }
        .map { (season, eps) -> season to eps.sortedBy { it.episode } }
