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
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.publisher.*
import org.mediavault.shared.*

/**
 * MV-S10 Jobs list & MV-S9 Publish detail (P0.2, P0.4, P1.7):
 * - Groups upload rows by release with novice status timeline.
 * - Drives uploads via PublishService + PublishCoordinator (service owns lifetime).
 * - Reports interrupted/resumable state truthfully when coordinator is idle.
 */
@Composable
fun JobsScreen(core: MvAndroidCore, onOpen: (String) -> Unit) {
    val vm: JobsViewModel = viewModel(factory = JobsViewModel.Factory(core))
    val state by vm.state.collectAsStateWithLifecycle()
    val runtime by PublishCoordinator.state.collectAsStateWithLifecycle()

    LaunchedEffect(runtime.activeReleaseId, runtime.phase) {
        vm.refresh()
    }

    Column(Modifier.fillMaxSize()) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Publish jobs", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
            TextButton(
                onClick = { vm.refresh() },
                modifier = Modifier.heightIn(min = 48.dp).testTag("jobs_refresh_button"),
            ) { Text("Refresh") }
        }
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                onClick = { vm.retryAllPending() },
                modifier = Modifier.heightIn(min = 48.dp).testTag("jobs_retry_all_button"),
            ) { Text("Retry paused") }
            OutlinedButton(
                onClick = { vm.cleanFinished() },
                modifier = Modifier.heightIn(min = 48.dp).testTag("jobs_clean_button"),
            ) { Text("Clean finished") }
        }
        if (runtime.pausedByTimeout) {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                InfoBanner("Paused by Android background time limit — open a job to resume.", BannerTone.Warn)
            }
        }
        state.floodBanner?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) { InfoBanner(it, BannerTone.Warn) } }
        state.infoLine?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) { InfoBanner(it, BannerTone.Ok) } }
        state.error?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { vm.refresh() }) } }

        LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            items(state.groups, key = { it.releaseId }) { g ->
                val serviceOwnsThis = runtime.activeReleaseId == g.releaseId
                val phaseLabel: String
                val chipColor: androidx.compose.ui.graphics.Color
                when {
                    serviceOwnsThis -> {
                        phaseLabel = runtime.phase.label
                        chipColor = MvColors.StatusBusy
                    }
                    g.verifiedCount == g.totalCount && g.totalCount > 0 -> {
                        phaseLabel = "Published"
                        chipColor = MvColors.StatusOk
                    }
                    g.failedCount > 0 -> {
                        phaseLabel = "Needs retry"
                        chipColor = MvColors.StatusFail
                    }
                    g.uploadingCount > 0 -> {
                        // P0.2: journal says uploading_parts while service is NOT active -> interrupted/resumable
                        phaseLabel = "Interrupted — Resumable"
                        chipColor = MvColors.StatusWarn
                    }
                    else -> {
                        phaseLabel = "Staged / Pending"
                        chipColor = MvColors.StatusNeutral
                    }
                }

                ElevatedCard(
                    onClick = { onOpen(g.releaseId) },
                    modifier = Modifier.fillMaxWidth().testTag("job_group_${g.releaseId}"),
                ) {
                    Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text(g.title, style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                            StatusChip(phaseLabel, chipColor)
                        }
                        Text(
                            "${g.verifiedCount} of ${g.totalCount} copy object(s) verified",
                            style = tabularBodySmall(),
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        if (serviceOwnsThis && runtime.bytesTotal > 0L) {
                            DeterminateProgress(
                                done = runtime.bytesDone,
                                total = runtime.bytesTotal,
                                label = "${formatBytes(runtime.bytesDone)} / ${formatBytes(runtime.bytesTotal)}",
                            )
                        }
                    }
                }
            }
            if (!state.loading && state.groups.isEmpty()) {
                item { EmptyState("No upload jobs yet. Prepare a release in Library to begin.", null) }
            }
        }
    }
}

@Composable
fun JobDetailScreen(core: MvAndroidCore, releaseId: String, autoStart: Boolean = false) {
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    val runtime by PublishCoordinator.state.collectAsStateWithLifecycle()

    var showDto by remember { mutableStateOf<JSONObject?>(null) }
    var releaseMeta by remember { mutableStateOf<JSONObject?>(null) }
    var showAdvanced by remember { mutableStateOf(false) }
    var confirmCancel by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var didAutoStart by remember { mutableStateOf(false) }

    val serviceOwnsThis = runtime.activeReleaseId == releaseId

    val notifPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { /* degrade silently */ }

    fun ensureNotifPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val dto = JSONObject(ffi { core.jobShow(releaseId) })
            val rel = runCatching { JSONObject(core.releaseShow(releaseId)) }.getOrNull()
            withContext(Dispatchers.Main) {
                showDto = dto
                if (rel != null) releaseMeta = rel
            }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    fun triggerServiceStart() {
        ensureNotifPermission()
        PublishService.startPublish(ctx, releaseId)
    }

    LaunchedEffect(releaseId) {
        refresh()
        if (autoStart && !didAutoStart && !serviceOwnsThis) {
            didAutoStart = true
            triggerServiceStart()
        }
    }

    LaunchedEffect(serviceOwnsThis, runtime.phase) {
        if (serviceOwnsThis) {
            while (true) {
                delay(1500L)
                withContext(Dispatchers.IO) {
                    runCatching { JSONObject(core.jobShow(releaseId)) }.onSuccess { dto ->
                        withContext(Dispatchers.Main) { showDto = dto }
                    }
                }
            }
        } else {
            refresh()
        }
    }

    val liveSnapshot = if (serviceOwnsThis && runtime.liveJobSnapshot != null) runtime.liveJobSnapshot else showDto
    val jobsArray = liveSnapshot?.optJSONArray("jobs") ?: JSONArray()
    val jobs = remember(liveSnapshot) { (0 until jobsArray.length()).map { jobsArray.getJSONObject(it) } }
    val stats = liveSnapshot?.optJSONObject("stats")
    val encryptedSize = liveSnapshot?.optLong("encrypted_size", 0L) ?: 0L
    val totalParts = liveSnapshot?.optLong("total_parts", 0L) ?: 0L

    val allVerified = jobs.isNotEmpty() && jobs.all { it.optString("state") == "verified" }
    val hasFailed = jobs.any {
        val s = it.optString("state")
        s == "failed" || s == "error" || s == "paused"
    }
    val hasInterruptedUpload = !serviceOwnsThis && jobs.any { it.optString("state") == "uploading_parts" }

    val displayTitle = releaseMeta?.optString("primary_title")?.takeIf { it.isNotBlank() } ?: releaseId

    Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text(displayTitle, style = MaterialTheme.typography.headlineSmall)
        Text("Release: $releaseId", style = MaterialTheme.typography.labelSmall, fontFamily = FontFamily.Monospace)

        // Plain-language phase timeline
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                val statusChip = when {
                    serviceOwnsThis -> runtime.phase.label to MvColors.StatusBusy
                    runtime.pausedByTimeout && runtime.lastCompletedSummary != null -> "Paused (OS limit)" to MvColors.StatusWarn
                    allVerified -> "Published & verified" to MvColors.StatusOk
                    hasInterruptedUpload -> "Interrupted — Resumable" to MvColors.StatusWarn
                    hasFailed -> "Paused / Needs retry" to MvColors.StatusFail
                    else -> "Ready to upload" to MvColors.StatusNeutral
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Status", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                    StatusChip(statusChip.first, statusChip.second)
                }
                val activeStep = when {
                    allVerified -> 4
                    serviceOwnsThis && runtime.phase == PublishPhase.VERIFYING -> 3
                    serviceOwnsThis || stats != null -> 2
                    else -> 1
                }
                val timeline = listOf("1. Staged", "2. Uploading", "3. Verifying copies", "4. Published")
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    timeline.forEachIndexed { idx, label ->
                        Text(
                            label,
                            style = MaterialTheme.typography.labelSmall,
                            color = if (idx + 1 <= activeStep) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        }

        if (runtime.pausedByTimeout && runtime.lastCompletedSummary != null) {
            InfoBanner(runtime.lastCompletedSummary!!, BannerTone.Warn)
        } else if (runtime.lastCompletedReleaseId == releaseId && !serviceOwnsThis && allVerified) {
            InfoBanner(
                runtime.lastCompletedSummary ?: "Published — catalog snapshot and discovery updated.",
                BannerTone.Ok,
            )
        }

        val activeError = runtime.lastError ?: error
        activeError?.let {
            ErrorCard(it.headline, it.detail, it.retriable, onRetry = {
                PublishCoordinator.clearBanner()
                error = null
                refresh()
            })
        }

        if (stats != null) {
            val doneBytes = stats.optLong("bytes_uploaded", 0L)
            val partsSent = stats.optLong("parts_sent", 0L)
            val resumed = stats.optLong("resumed_parts_sent", 0L)
            val retries = stats.optLong("part_retries", 0L)
            val floods = stats.optLong("flood_events", 0L)
            val floodBudget = stats.optLong("flood_event_budget", 64L)
            if (floods > 0) {
                InfoBanner(
                    "Telegram pacing cooldowns: $floods / $floodBudget budget. Pacing slows automatically; no need to restart.",
                    BannerTone.Warn,
                )
            }
            DeterminateProgress(
                done = doneBytes,
                total = encryptedSize,
                label = "${formatBytes(doneBytes)} / ${formatBytes(encryptedSize)} • $partsSent / $totalParts parts • retries $retries",
            )
            if (resumed > 0) {
                Text("Resuming — $resumed acknowledged part(s) skipped cleanly.", style = MaterialTheme.typography.bodySmall)
            }
        } else if (serviceOwnsThis || hasInterruptedUpload) {
            val maxPart = jobs.maxOfOrNull { it.optLong("next_part", 0L) } ?: 0L
            DeterminateProgress(
                done = maxPart,
                total = totalParts,
                label = if (totalParts > 0) "Part $maxPart / $totalParts" else "Next part: $maxPart",
            )
        }

        TextButton(
            onClick = { showAdvanced = !showAdvanced },
            modifier = Modifier.heightIn(min = 48.dp).testTag("toggle_job_advanced_details"),
        ) {
            Text(if (showAdvanced) "Hide advanced object details" else "Advanced object & replica details (${jobs.size})")
        }

        if (showAdvanced) {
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
        } else {
            Spacer(Modifier.weight(1f))
        }

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(
                enabled = !serviceOwnsThis && !allVerified,
                modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_publish_button"),
                onClick = { triggerServiceStart() },
            ) {
                Text(
                    when {
                        serviceOwnsThis -> "Uploading in service…"
                        allVerified -> "Published"
                        hasInterruptedUpload -> "Resume publish"
                        else -> "Start publish"
                    }
                )
            }
            if (serviceOwnsThis) {
                OutlinedButton(
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_cancel_retry_button"),
                    onClick = { confirmCancel = true },
                ) { Text("Cancel") }
            } else if (hasFailed) {
                OutlinedButton(
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_cancel_retry_button"),
                    onClick = {
                        scope.launch(Dispatchers.IO) {
                            runCatching { ffi { core.jobRetry(releaseId) } }
                            triggerServiceStart()
                        }
                    },
                ) { Text("Reset & retry") }
            }
        }
    }

    if (confirmCancel) {
        ConfirmDialog(
            title = "Cancel active upload?",
            body = "MediaVault will pause $displayTitle cleanly. Already acknowledged parts remain saved for resume.",
            confirmText = "Cancel upload",
            onConfirm = {
                confirmCancel = false
                PublishService.cancelPublish(ctx, releaseId)
            },
            onDismiss = { confirmCancel = false },
        )
    }
}
