package org.mediavault.publisher.screens

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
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

    // Follow-up2 audit §6 P2.2: refresh aggregate groups only on MEANINGFUL
    // transitions (which release is active) — not on every phase tick, which
    // multiplied list/library queries while progress streamed.
    LaunchedEffect(runtime.activeReleaseId) {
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
        val context = LocalContext.current
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                onClick = { vm.retryAllPending(context) },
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

        var expandedJobs by remember { mutableStateOf(setOf<String>()) }

        LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(vertical = 8.dp)) {
            items(state.groups, key = { it.releaseId }) { g ->
                val serviceOwnsThis = runtime.activeReleaseId == g.releaseId
                val isGroupPublished = (g.verifiedCount == g.totalCount && g.totalCount > 0) ||
                    g.releaseStatus == "active" || g.releaseStatus == "published"
                val isActiveOrFailed = serviceOwnsThis || g.failedCount > 0 || g.uploadingCount > 0
                val phaseLabel: String
                val chipColor: androidx.compose.ui.graphics.Color
                when {
                    serviceOwnsThis -> {
                        phaseLabel = runtime.phase.label
                        chipColor = MvColors.StatusBusy
                    }
                    isGroupPublished -> {
                        phaseLabel = "Published"
                        chipColor = MvColors.StatusOk
                    }
                    g.failedCount > 0 -> {
                        phaseLabel = "Needs retry"
                        chipColor = MvColors.StatusFail
                    }
                    g.uploadingCount > 0 -> {
                        phaseLabel = "Interrupted — Resumable"
                        chipColor = MvColors.StatusWarn
                    }
                    else -> {
                        phaseLabel = "Staged / Pending"
                        chipColor = MvColors.StatusNeutral
                    }
                }
                val isExpanded = g.releaseId in expandedJobs

                Column(
                    Modifier
                        .fillMaxWidth()
                        .testTag("job_group_${g.releaseId}"),
                ) {
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .heightIn(min = 56.dp)
                            .padding(horizontal = 16.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(
                            Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Text(g.title, style = MaterialTheme.typography.titleSmall)
                            Text(
                                formatJobReplicaSummary(g),
                                style = tabularBodySmall(),
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            if (!g.lastError.isNullOrBlank()) {
                                Text(
                                    g.lastError,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.error,
                                )
                            }
                            if (serviceOwnsThis && runtime.bytesTotal > 0L) {
                                DeterminateProgress(
                                    done = runtime.bytesDone,
                                    total = runtime.bytesTotal,
                                    label = "${formatBytes(runtime.bytesDone)} / ${formatBytes(runtime.bytesTotal)}",
                                )
                            } else if (g.totalCount > 0 && !isGroupPublished) {
                                DeterminateProgress(
                                    done = g.verifiedCount.toLong(),
                                    total = g.totalCount.toLong(),
                                    label = "${g.verifiedCount}/${g.totalCount} replica uploads",
                                )
                            }
                        }
                        Spacer(Modifier.width(8.dp))
                        Column(horizontalAlignment = Alignment.End) {
                            StatusChip(phaseLabel, chipColor)
                            Row {
                                if (isActiveOrFailed) {
                                    TextButton(
                                        onClick = {
                                            expandedJobs = if (isExpanded) {
                                                expandedJobs - g.releaseId
                                            } else {
                                                expandedJobs + g.releaseId
                                            }
                                        },
                                        modifier = Modifier.heightIn(min = 48.dp),
                                    ) { Text(if (isExpanded) "Less" else "Diag") }
                                }
                                TextButton(
                                    onClick = { onOpen(g.releaseId) },
                                    modifier = Modifier.heightIn(min = 48.dp),
                                ) { Text("Open") }
                            }
                        }
                    }
                    if (isExpanded && isActiveOrFailed) {
                        Surface(
                            color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.4f),
                            modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                        ) {
                            Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(
                                    "replica uploads: ${g.verifiedCount} verified, ${g.uploadingCount} active, ${g.failedCount} failed, ${g.pendingCount} pending (${g.totalCount} total)",
                                    style = tabularLabelSmall(),
                                )
                                if (g.distinctObjectCount > 0) {
                                    Text(
                                        "media objects: ${g.verifiedObjectCount} of ${g.distinctObjectCount} fully verified",
                                        style = tabularLabelSmall(),
                                    )
                                }
                                g.updatedAt?.let {
                                    Text("last update: $it", style = tabularLabelSmall(), color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                                Text(
                                    "release_id: ${g.releaseId}",
                                    fontFamily = FontFamily.Monospace,
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }
                    HorizontalDivider()
                }
            }
            if (!state.loading && state.groups.isEmpty()) {
                item { EmptyState("No upload jobs yet. Prepare a release in Library to begin.", null) }
            }
        }
    }
}

@Composable
fun JobDetailScreen(
    core: MvAndroidCore,
    releaseId: String,
    autoStart: Boolean = false,
    onBack: () -> Unit = {},
    onBackToLibrary: () -> Unit = onBack,
) {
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

    suspend fun loadStateFromCore(): Boolean {
        return withContext(Dispatchers.IO) {
            try {
                val dto = JSONObject(ffi { core.jobShow(releaseId) })
                val rel = runCatching { JSONObject(core.releaseShow(releaseId)) }.getOrNull()
                val arr = dto.optJSONArray("jobs") ?: JSONArray()
                val jobList = (0 until arr.length()).map { arr.getJSONObject(it) }
                val relStatus = rel?.optString("status").orEmpty()
                    .ifBlank { dto.optString("release_status", "") }
                val published = MetaReviewHelper.isReleasePublished(jobList, relStatus)
                withContext(Dispatchers.Main) {
                    showDto = dto
                    if (rel != null) releaseMeta = rel
                }
                published
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { error = e }
                false
            }
        }
    }

    fun refresh() {
        scope.launch { loadStateFromCore() }
    }

    fun triggerServiceStart() {
        ensureNotifPermission()
        PublishService.startPublish(ctx, releaseId)
    }

    LaunchedEffect(releaseId) {
        val alreadyPublished = loadStateFromCore()
        if (autoStart && !didAutoStart && !serviceOwnsThis && !alreadyPublished) {
            didAutoStart = true
            triggerServiceStart()
        }
    }

    // Review 3.0 §10.2 (P0): PublishService is the SOLE live poller while it
    // owns the job — this screen only collects PublishCoordinator.state (the
    // runtime flow above). The old 1 Hz jobShow() loop here duplicated JNI
    // calls, SQLite queries and JSON parsing. When the service is NOT active,
    // one snapshot on entry plus explicit refreshes are used.
    LaunchedEffect(serviceOwnsThis, runtime.phase) {
        if (!serviceOwnsThis) loadStateFromCore()
    }

    val liveSnapshot = if (serviceOwnsThis && runtime.liveJobSnapshot != null) runtime.liveJobSnapshot else showDto
    val jobsArray = liveSnapshot?.optJSONArray("jobs") ?: JSONArray()
    val jobs = remember(liveSnapshot) { (0 until jobsArray.length()).map { jobsArray.getJSONObject(it) } }
    val stats = liveSnapshot?.optJSONObject("stats")
    val encryptedSize = liveSnapshot?.optLong("encrypted_size", 0L) ?: 0L
    val totalParts = liveSnapshot?.optLong("total_parts", 0L) ?: 0L

    val liveBytesTotal = (liveSnapshot?.optLong("live_bytes_total", 0L) ?: 0L)
        .takeIf { it > 0L } ?: if (serviceOwnsThis && runtime.bytesTotal > 0L) runtime.bytesTotal else encryptedSize
    val liveBytesDone = if (liveSnapshot?.has("live_bytes_done") == true) {
        liveSnapshot.optLong("live_bytes_done", 0L)
    } else if (serviceOwnsThis) {
        runtime.bytesDone
    } else {
        stats?.optLong("bytes_uploaded", 0L) ?: 0L
    }
    val livePartsTotal = (liveSnapshot?.optLong("live_parts_total", 0L) ?: 0L)
        .takeIf { it > 0L } ?: if (serviceOwnsThis && runtime.partsTotal > 0L) runtime.partsTotal else totalParts
    val livePartsDone = if (liveSnapshot?.has("live_parts_done") == true) {
        liveSnapshot.optLong("live_parts_done", 0L)
    } else if (serviceOwnsThis) {
        runtime.partsDone
    } else {
        stats?.optLong("parts_sent", 0L) ?: 0L
    }
    val replicaCount = (liveSnapshot?.optInt("replica_count", 1) ?: runtime.replicas).coerceAtLeast(1)
    val releaseStatus = releaseMeta?.optString("status").orEmpty()
        .ifBlank { liveSnapshot?.optString("release_status", "").orEmpty() }

    val allVerified = MetaReviewHelper.isReleasePublished(jobs, releaseStatus)
    val isPublished = !serviceOwnsThis && allVerified
    val hasFailed = !isPublished && jobs.any {
        val s = it.optString("state")
        s == "failed" || s == "error" || s == "paused"
    }
    val hasInterruptedUpload = !serviceOwnsThis && !isPublished && jobs.any {
        val s = it.optString("state")
        s == "uploading_parts" || s == "uploading"
    }

    val displayTitle = releaseMeta?.optString("primary_title")?.takeIf { it.isNotBlank() } ?: releaseId

    Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            IconButton(
                onClick = onBack,
                modifier = Modifier.testTag("job_top_back_button"),
            ) {
                Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
            }
            Column(Modifier.weight(1f)) {
                Text(displayTitle, style = MaterialTheme.typography.headlineSmall)
                Text("Release: $releaseId", style = MaterialTheme.typography.labelSmall, fontFamily = FontFamily.Monospace)
            }
        }

        // Plain-language phase timeline
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                val statusChip = when {
                    serviceOwnsThis -> runtime.phase.label to MvColors.StatusBusy
                    runtime.pausedByTimeout && runtime.lastCompletedSummary != null -> "Paused (OS limit)" to MvColors.StatusWarn
                    isPublished -> "Upload completed" to MvColors.StatusOk
                    hasInterruptedUpload -> "Interrupted — Resumable" to MvColors.StatusWarn
                    hasFailed -> "Paused / Needs retry" to MvColors.StatusFail
                    else -> "Ready to upload" to MvColors.StatusNeutral
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Status", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                    StatusChip(statusChip.first, statusChip.second)
                }
                val activeStep = when {
                    isPublished -> 4
                    serviceOwnsThis && runtime.phase == PublishPhase.VERIFYING -> 3
                    serviceOwnsThis || stats != null || liveBytesDone > 0L -> 2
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
        } else if (isPublished) {
            val doneBanner = runtime.lastCompletedSummary?.takeIf { runtime.lastCompletedReleaseId == releaseId }
                ?: "Upload completed — verified on Telegram and catalog updated."
            InfoBanner(doneBanner, BannerTone.Ok)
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
            val floods = stats.optLong("flood_events", 0L)
            val floodBudget = stats.optLong("flood_event_budget", 64L)
            if (floods > 0) {
                InfoBanner(
                    "Telegram pacing cooldowns: $floods / $floodBudget budget. Pacing slows automatically; no need to restart.",
                    BannerTone.Warn,
                )
            }
        }

        if (serviceOwnsThis || isPublished || hasInterruptedUpload || liveBytesDone > 0L || stats != null) {
            val shownDone = if (isPublished && liveBytesTotal > 0L) liveBytesTotal else liveBytesDone
            val shownPartsDone = if (isPublished && livePartsTotal > 0L) livePartsTotal else livePartsDone
            val pct = if (liveBytesTotal > 0L) {
                ((shownDone.toDouble() / liveBytesTotal) * 100.0).toInt().coerceIn(0, 100)
            } else 0

            if (serviceOwnsThis && shownDone == 0L && shownPartsDone == 0L) {
                Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    LinearProgressIndicator(Modifier.fillMaxWidth().height(6.dp))
                    Text(
                        if (liveBytesTotal > 0L) {
                            "Starting upload (${formatBytes(liveBytesTotal)} across $replicaCount replica(s))… Running in foreground service; you can go back safely."
                        } else {
                            "Preparing encrypted chunks and connecting to Telegram…"
                        },
                        style = tabularLabelSmall(),
                    )
                }
            } else if (liveBytesTotal > 0L) {
                DeterminateProgress(
                    done = shownDone,
                    total = liveBytesTotal,
                    label = buildString {
                        append("$pct% • ${formatBytes(shownDone)} / ${formatBytes(liveBytesTotal)}")
                        if (livePartsTotal > 0L) append(" • $shownPartsDone / $livePartsTotal parts")
                        append(" • $replicaCount replica(s)")
                        val retries = stats?.optLong("part_retries", 0L) ?: 0L
                        if (retries > 0L) append(" • retries $retries")
                    },
                )
            } else if (livePartsTotal > 0L) {
                DeterminateProgress(
                    done = shownPartsDone,
                    total = livePartsTotal,
                    label = "$shownPartsDone / $livePartsTotal parts ($replicaCount replica(s))",
                )
            }

            val resumed = stats?.optLong("resumed_parts_sent", 0L) ?: 0L
            if (resumed > 0L) {
                Text("Resuming — $resumed acknowledged part(s) skipped cleanly.", style = MaterialTheme.typography.bodySmall)
            }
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
                    val jState = j.optString("state")
                    ListRow(
                        title = "${j.optString("object_id")} / replica ${j.optInt("replica_index")}",
                        subtitle = "${j.optString("channel_label")} • next part ${j.optLong("next_part")} • file_id ${if (j.isNull("file_id")) "—" else j.optLong("file_id")}",
                        chip = jState,
                        chipColor = when (jState) {
                            "verified" -> MvColors.StatusOk
                            "uploading_parts", "uploading" -> MvColors.StatusBusy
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

        if (serviceOwnsThis) {
            Text(
                "Upload continues in MediaVault's notification if you leave this screen.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_background_back_button"),
                    onClick = onBack,
                ) { Text("Back (background)") }
                OutlinedButton(
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_cancel_retry_button"),
                    onClick = { confirmCancel = true },
                ) { Text("Cancel upload") }
            }
        } else if (isPublished) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_done_library_button"),
                    onClick = onBackToLibrary,
                ) { Text("Done — Back to Library") }
                OutlinedButton(
                    modifier = Modifier.heightIn(min = 48.dp).testTag("job_back_button"),
                    onClick = onBack,
                ) { Text("Back") }
            }
        } else {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_publish_button"),
                    onClick = { triggerServiceStart() },
                ) {
                    Text(if (hasInterruptedUpload) "Resume publish" else "Start publish")
                }
                if (hasFailed) {
                    OutlinedButton(
                        modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("job_cancel_retry_button"),
                        onClick = {
                            scope.launch(Dispatchers.IO) {
                                // audit §3.6 / §5.5: a FAILED reset is a hard stop — never
                                // start the service with unchanged failed/paused rows.
                                executeJobRetryAndStart(
                                    reset = { ffi { core.jobRetry(releaseId) } },
                                    onStart = { triggerServiceStart() },
                                    onError = { cause ->
                                        scope.launch(Dispatchers.Main) {
                                            error = (cause as? MvException) ?: MvException(
                                                """{"domain":"mv","code":"E_RETRY","kind":"runtime","detail":"Resetting the failed objects failed — the service was NOT started.","retriable":true}"""
                                            )
                                        }
                                    },
                                )
                            }
                        },
                    ) { Text("Reset & retry") }
                } else {
                    OutlinedButton(
                        modifier = Modifier.heightIn(min = 48.dp).testTag("job_back_button"),
                        onClick = onBack,
                    ) { Text("Back") }
                }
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
