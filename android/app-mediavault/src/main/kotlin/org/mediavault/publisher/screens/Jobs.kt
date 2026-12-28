package org.mediavault.publisher.screens

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.publisher.PublishService
import org.mediavault.shared.*

/**
 * MV-S10 Jobs list with "Retry all pending", "Clean finished" (A11), and
 * governor flood-wait banner (A26/L10).
 */
@Composable
fun JobsScreen(core: MvAndroidCore, onOpen: (String) -> Unit) {
    val scope = rememberCoroutineScope()
    var jobs by remember { mutableStateOf(listOf<JSONObject>()) }
    var floodBanner by remember { mutableStateOf<String?>(null) }
    var infoLine by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val arr = JSONArray(ffi { core.jobList() })
            val list = (0 until arr.length()).map { arr.getJSONObject(it) }
            val gov = runCatching { JSONObject(core.governorDiagnostics()) }.getOrNull()
            val banner = gov?.let {
                val recent = it.optLong("recent_flood_events", 0L)
                val budget = it.optLong("flood_event_budget", 64L)
                if (recent > 0) "Flood-wait events recorded: $recent / $budget budget" else null
            }
            withContext(Dispatchers.Main) {
                jobs = list
                floodBanner = banner
            }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    LaunchedEffect(Unit) { refresh() }

    Column(Modifier.fillMaxSize()) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Jobs", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
            TextButton(
                onClick = { refresh() },
                modifier = Modifier.heightIn(min = 48.dp).testTag("jobs_refresh_button"),
            ) { Text("Refresh") }
        }
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                onClick = {
                    scope.launch(Dispatchers.IO) {
                        try {
                            ffi { core.jobRetry("") }
                            withContext(Dispatchers.Main) { infoLine = "Failed/paused jobs reset to pending." }
                            refresh()
                        } catch (e: MvException) {
                            withContext(Dispatchers.Main) { error = e }
                        }
                    }
                },
                modifier = Modifier.heightIn(min = 48.dp).testTag("jobs_retry_all_button"),
            ) { Text("Retry all pending") }
            OutlinedButton(
                onClick = {
                    scope.launch(Dispatchers.IO) {
                        try {
                            val removed = ffi { core.jobClean() }
                            withContext(Dispatchers.Main) { infoLine = "Cleaned $removed verified job row(s)." }
                            refresh()
                        } catch (e: MvException) {
                            withContext(Dispatchers.Main) { error = e }
                        }
                    }
                },
                modifier = Modifier.heightIn(min = 48.dp).testTag("jobs_clean_button"),
            ) { Text("Clean finished") }
        }
        floodBanner?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) { InfoBanner(it, BannerTone.Warn) } }
        infoLine?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) { InfoBanner(it, BannerTone.Ok) } }
        error?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { refresh() }) } }

        LazyColumn(Modifier.weight(1f)) {
            items(jobs) { j ->
                ListRow(
                    title = "#${j.optLong("id")} ${j.optString("release_id")} — ${j.optString("object_id")}/r${j.optInt("replica_index")}",
                    subtitle = "${j.optString("channel_label")} • next part ${j.optLong("next_part")}",
                    chip = j.optString("state"),
                    chipColor = when (j.optString("state")) {
                        "verified" -> MvColors.StatusOk
                        "uploading_parts" -> MvColors.StatusBusy
                        "pending" -> MvColors.StatusNeutral
                        else -> MvColors.StatusFail
                    },
                    onClick = { onOpen(j.optString("release_id")) },
                )
                HorizontalDivider()
            }
            if (jobs.isEmpty()) item { EmptyState("No upload jobs.", null) }
        }
    }
}

/**
 * MV-S9 Publish job detail (B-6, B-17, B-25):
 * - Polls `jobShow(releaseId)` every 1.5s while running (non-blocking after B-6).
 * - Renders real byte/part determinate progress from `UploadStatsSnapshot` +
 *   `encrypted_size` / `total_parts` (F.1).
 * - Keeps `jobCancel` genuinely responsive during active uploads.
 */
@Composable
fun JobDetailScreen(core: MvAndroidCore, releaseId: String, autoStart: Boolean = false) {
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    var showDto by remember { mutableStateOf<JSONObject?>(null) }
    var running by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var doneLine by remember { mutableStateOf<String?>(null) }
    var didAutoStart by remember { mutableStateOf(false) }

    val notifPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { /* degrade gracefully if denied (X2) */ }

    fun ensureNotifPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    fun applySnapshot(dto: JSONObject) {
        showDto = dto
        val stats = dto.optJSONObject("stats")
        val totalBytes = dto.optLong("encrypted_size", 0L)
        if (running && stats != null) {
            val doneBytes = stats.optLong("bytes_uploaded", 0L)
            PublishService.updateProgress(
                ctx,
                releaseId,
                "${formatBytes(doneBytes)} / ${formatBytes(totalBytes)}",
                doneBytes,
                totalBytes,
            )
        }
    }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val dto = JSONObject(ffi { core.jobShow(releaseId) })
            withContext(Dispatchers.Main) { applySnapshot(dto) }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    fun startPublish() {
        if (running) return
        ensureNotifPermission()
        running = true
        error = null
        doneLine = null
        PublishService.start(ctx, releaseId)
        scope.launch(Dispatchers.IO) {
            try {
                ffi { core.publishStart(releaseId) }
                withContext(Dispatchers.Main) {
                    running = false
                    PublishService.postComplete(ctx, releaseId, "Published and verified.")
                    doneLine = "Published — catalog snapshot and discovery run automatically after the last object is verified."
                }
                refresh()
            } catch (e: MvException) {
                withContext(Dispatchers.Main) {
                    running = false
                    PublishService.stop(ctx)
                    error = e
                }
            }
        }
    }

    LaunchedEffect(releaseId) {
        refresh()
        if (autoStart && !didAutoStart) {
            didAutoStart = true
            startPublish()
        }
    }

    // Live polling loop while running (non-blocking thanks to Arc fix B-6)
    LaunchedEffect(running, releaseId) {
        while (running) {
            delay(1500L)
            withContext(Dispatchers.IO) {
                runCatching { JSONObject(core.jobShow(releaseId)) }.onSuccess { dto ->
                    withContext(Dispatchers.Main) { applySnapshot(dto) }
                }
            }
        }
    }

    val jobsArray = showDto?.optJSONArray("jobs") ?: JSONArray()
    val jobs = remember(showDto) {
        (0 until jobsArray.length()).map { jobsArray.getJSONObject(it) }
    }
    val stats = showDto?.optJSONObject("stats")
    val encryptedSize = showDto?.optLong("encrypted_size", 0L) ?: 0L
    val totalParts = showDto?.optLong("total_parts", 0L) ?: 0L

    Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Publish job", style = MaterialTheme.typography.headlineSmall)
        Text(releaseId, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
        doneLine?.let { InfoBanner(it, BannerTone.Ok) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }

        // F.1 / B-17: real determinate progress + stats accounting
        if (stats != null) {
            val doneBytes = stats.optLong("bytes_uploaded", 0L)
            val partsSent = stats.optLong("parts_sent", 0L)
            val resumed = stats.optLong("resumed_parts_sent", 0L)
            val retries = stats.optLong("part_retries", 0L)
            val floods = stats.optLong("flood_events", 0L)
            val floodBudget = stats.optLong("flood_event_budget", 64L)
            if (floods > 0) {
                InfoBanner("Flood waits: $floods / $floodBudget budget", BannerTone.Warn)
            }
            DeterminateProgress(
                done = doneBytes,
                total = encryptedSize,
                label = "${formatBytes(doneBytes)} / ${formatBytes(encryptedSize)} • $partsSent / $totalParts parts • retries $retries",
            )
            if (resumed > 0) {
                Text("Resuming — $resumed part(s) re-sent on resume", style = MaterialTheme.typography.bodySmall)
            }
        } else if (running || jobs.any { it.optString("state") == "uploading_parts" }) {
            val maxPart = jobs.maxOfOrNull { it.optLong("next_part", 0L) } ?: 0L
            DeterminateProgress(
                done = maxPart,
                total = totalParts,
                label = if (totalParts > 0) "Part $maxPart / $totalParts" else "Uploading (next part $maxPart)…",
            )
        }

        LazyColumn(Modifier.weight(1f)) {
            items(jobs) { j ->
                ListRow(
                    title = "${j.optString("object_id")} / replica ${j.optInt("replica_index")}",
                    subtitle = "${j.optString("channel_label")} • next part ${j.optLong("next_part")} • file_id ${if (j.isNull("file_id")) "—" else j.optLong("file_id")}",
                    chip = j.optString("state"),
                    chipColor = when (j.optString("state")) {
                        "verified" -> MvColors.StatusOk
                        "uploading_parts" -> MvColors.StatusBusy
                        "pending" -> MvColors.StatusNeutral
                        else -> MvColors.StatusFail
                    },
                )
                j.optString("error").takeIf { it.isNotBlank() }?.let {
                    Text(
                        it,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.padding(horizontal = 16.dp),
                    )
                }
                HorizontalDivider()
            }
        }

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(
                enabled = !running,
                modifier = Modifier.heightIn(min = 48.dp).testTag("job_publish_button"),
                onClick = { startPublish() },
            ) { Text(if (running) "Publishing…" else "Publish") }
            OutlinedButton(
                modifier = Modifier.heightIn(min = 48.dp).testTag("job_cancel_retry_button"),
                onClick = {
                    scope.launch(Dispatchers.IO) {
                        if (running) {
                            runCatching { ffi { core.jobCancel(releaseId) } }
                        } else {
                            runCatching { ffi { core.jobRetry(releaseId) } }
                        }
                        refresh()
                    }
                },
            ) { Text(if (running) "Cancel" else "Retry") }
        }
    }
}
