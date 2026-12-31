package org.mediavault.publisher.screens

import android.app.Activity
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.publisher.MetaReviewHelper
import org.mediavault.publisher.MvLibraryViewModel
import org.mediavault.shared.*

/**
 * MV-S6 Library (home): adaptive grid (P2.9), optional list-detail pane on expanded
 * widths (>=840dp), live setup checklist banner until complete (P1.10), backup reminder,
 * and Release Detail view.
 */
@Composable
fun LibraryScreen(
    core: MvAndroidCore,
    onAddMedia: () -> Unit,
    onOpenRelease: (String) -> Unit,
    onOpenIdentity: () -> Unit,
    onOpenTelegram: () -> Unit,
    onOpenChannels: () -> Unit,
    onOpenJob: (String) -> Unit,
    onOpenSettings: () -> Unit,
) {
    val vm: MvLibraryViewModel = viewModel(factory = MvLibraryViewModel.Factory(core))
    val state by vm.state.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val backedUp = remember(state.hasIdentity, state.loading) {
        context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE)
            .getBoolean("identity_backed_up", false)
    }
    var selectedReleaseId by remember { mutableStateOf<String?>(null) }
    var advancedEditions by remember { mutableStateOf(setOf<String>()) }
    var actionMessage by remember { mutableStateOf<String?>(null) }
    var actionError by remember { mutableStateOf<MvException?>(null) }
    var confirmWithdrawId by remember { mutableStateOf<String?>(null) }
    val clipboard = androidx.compose.ui.platform.LocalClipboardManager.current
    val scope = rememberCoroutineScope()

    val checklist = remember(
        state.hasIdentity,
        backedUp,
        state.hasTelegram,
        state.hasMetadataChannel,
        state.hasStorageChannel,
        state.hasConfirmedChannel,
        state.titleGroups.size,
    ) {
        MetaReviewHelper.buildSetupChecklist(
            hasIdentity = state.hasIdentity,
            backedUp = backedUp,
            hasTelegram = state.hasTelegram,
            hasMetadataChannel = state.hasMetadataChannel,
            hasStorageChannel = state.hasStorageChannel,
            hasConfirmedChannel = state.hasConfirmedChannel,
            hasRelease = state.titleGroups.isNotEmpty(),
            onOpenIdentity = onOpenIdentity,
            onOpenTelegram = onOpenTelegram,
            onOpenChannels = onOpenChannels,
            onOpenAddMedia = onAddMedia,
        )
    }
    val incompleteCount = checklist.count { !it.done }

    fun sectionLabel(status: String): String = when (status) {
        "publishing" -> "Publishing"
        "failed", "error", "paused" -> "Needs attention"
        "staged" -> "Staged"
        "active", "published" -> "Published"
        "withdrawn" -> "Withdrawn"
        else -> "Staged"
    }

    fun statusBadge(status: String): Pair<String, androidx.compose.ui.graphics.Color> = when (status) {
        "active", "published" -> "Published" to MvColors.StatusOk
        "publishing" -> "Publishing" to MvColors.StatusBusy
        "withdrawn" -> "Withdrawn" to MvColors.StatusFail
        "failed", "error", "paused" -> "Needs attention" to MvColors.StatusFail
        else -> "Staged" to MvColors.StatusNeutral
    }

    BoxWithConstraints(Modifier.fillMaxSize()) {
        val twoPane = maxWidth >= 840.dp

        Scaffold(
            floatingActionButton = {
                FloatingActionButton(
                    onClick = onAddMedia,
                    modifier = Modifier.testTag("add_media_fab"),
                ) {
                    Icon(Icons.Default.Add, contentDescription = "Add media")
                }
            },
        ) { innerPadding ->
            Row(Modifier.fillMaxSize().padding(innerPadding)) {
                Column(Modifier.weight(1f).fillMaxHeight()) {
                    Row(
                        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text("Release Manager", style = MaterialTheme.typography.headlineSmall)
                            state.status?.let {
                                Text(
                                    "published ${it.optInt("active")} • staged ${it.optInt("staged")} • withdrawn ${it.optInt("withdrawn")}",
                                    style = tabularLabelSmall(),
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        IconButton(
                            onClick = { vm.refresh() },
                            modifier = Modifier.testTag("mv_library_refresh_button"),
                        ) {
                            Icon(Icons.Default.Refresh, contentDescription = "Refresh library")
                        }
                        IconButton(
                            onClick = onOpenSettings,
                            modifier = Modifier.testTag("library_settings_button"),
                        ) {
                            Icon(Icons.Default.Settings, contentDescription = "Settings")
                        }
                    }

                    if (state.hasIdentity && !backedUp) {
                        Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                            InfoBanner(
                                text = "Back up your publisher ID so you never lose signing control.",
                                tone = BannerTone.Warn,
                                action = onOpenIdentity,
                                actionText = "Back up",
                            )
                        }
                    }

                    if (incompleteCount > 0 && !state.loading) {
                        Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                            val nextAction = {
                                when {
                                    !state.hasIdentity -> onOpenIdentity()
                                    !state.hasTelegram -> onOpenTelegram()
                                    !state.hasStorageChannel || !state.hasMetadataChannel -> onOpenChannels()
                                    else -> onAddMedia()
                                }
                            }
                            InfoBanner(
                                text = "Setup progress: ${checklist.size - incompleteCount} of ${checklist.size} complete.",
                                tone = BannerTone.Info,
                                action = nextAction,
                                actionText = "Next step",
                            )
                        }
                    }

                    OutlinedTextField(
                        value = state.query,
                        onValueChange = { vm.setQuery(it) },
                        label = { Text("Search titles, editions, filenames, IDs") },
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 4.dp)
                            .testTag("mv_library_search"),
                    )

                    val totalAll = state.publishingGroups + state.failedGroups +
                        state.stagedGroups + state.activeGroups + state.withdrawnGroups
                    val filterOptions = listOf(
                        "All" to totalAll,
                        "Publishing" to state.publishingGroups,
                        "Needs attention" to state.failedGroups,
                        "Draft / Staged" to state.stagedGroups,
                        "Published" to state.activeGroups,
                        "Withdrawn" to state.withdrawnGroups,
                    )
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 4.dp)
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        filterOptions.forEach { (label, count) ->
                            val chipText = if (label == "Draft / Staged") "Staged ($count)" else "$label ($count)"
                            FilterChip(
                                selected = state.filter == label,
                                onClick = { vm.setFilter(label) },
                                label = { Text(chipText) },
                                modifier = Modifier.heightIn(min = 48.dp),
                            )
                        }
                    }

                    actionMessage?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) { InfoBanner(it, BannerTone.Ok) } }
                    state.infoLine?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) { InfoBanner(it, BannerTone.Ok) } }
                    (actionError ?: state.error)?.let {
                        Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) {
                            ErrorCard(it.headline, it.detail, it.retriable, onRetry = { actionError = null; vm.refresh() })
                        }
                    }

                    if (state.loading && state.titleGroups.isEmpty()) {
                        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                            repeat(3) {
                                Surface(
                                    shape = MaterialTheme.shapes.medium,
                                    color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.5f),
                                    modifier = Modifier.fillMaxWidth().height(64.dp),
                                ) {}
                            }
                        }
                    } else {
                        val sectionOrder = listOf("Publishing", "Needs attention", "Staged", "Published", "Withdrawn")
                        val bySection = remember(state.titleGroups) {
                            state.titleGroups.groupBy { sectionLabel(it.latestStatus) }
                        }
                        val sectionCounts = mapOf(
                            "Publishing" to state.publishingGroups,
                            "Needs attention" to state.failedGroups,
                            "Staged" to state.stagedGroups,
                            "Published" to state.activeGroups,
                            "Withdrawn" to state.withdrawnGroups,
                        )

                        androidx.compose.foundation.lazy.LazyColumn(
                            modifier = Modifier.weight(1f),
                            contentPadding = PaddingValues(bottom = 88.dp),
                        ) {
                            sectionOrder.forEach { sec ->
                                val groupsInSection = bySection[sec].orEmpty()
                                if (groupsInSection.isEmpty()) return@forEach
                                item(key = "sec_$sec") {
                                    val secCount = sectionCounts[sec] ?: groupsInSection.size
                                    val secActivity = when (sec) {
                                        "Publishing" -> "active uploads"
                                        "Needs attention" -> "retry or inspect"
                                        "Staged" -> "ready to publish"
                                        "Published" -> "live in catalog"
                                        else -> "tombstoned"
                                    }
                                    Surface(
                                        color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.45f),
                                        modifier = Modifier.fillMaxWidth(),
                                    ) {
                                        Row(
                                            Modifier
                                                .fillMaxWidth()
                                                .padding(horizontal = 16.dp, vertical = 8.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                        ) {
                                            Text(
                                                sec,
                                                style = MaterialTheme.typography.labelLarge,
                                                modifier = Modifier.weight(1f),
                                            )
                                            Text(
                                                "$secCount • $secActivity",
                                                style = tabularLabelSmall(),
                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                            )
                                        }
                                    }
                                }
                                items(
                                    count = groupsInSection.size,
                                    key = { idx -> "tg_${groupsInSection[idx].titleId}" },
                                ) { idx ->
                                    val g = groupsInSection[idx]
                                    val expanded = g.titleId in state.expandedTitles
                                    val chip = statusBadge(g.latestStatus)
                                    val edPage = state.editionsByTitle[g.titleId]
                                    val isLoadingEd = g.titleId in state.loadingEditions

                                    Column(Modifier.fillMaxWidth()) {
                                        Row(
                                            Modifier
                                                .fillMaxWidth()
                                                .heightIn(min = 56.dp)
                                                .padding(horizontal = 16.dp, vertical = 10.dp)
                                                .testTag("title_group_${g.titleId}"),
                                            verticalAlignment = Alignment.CenterVertically,
                                        ) {
                                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                                val heading = listOfNotNull(
                                                    g.primaryTitle,
                                                    g.year?.toString(),
                                                    if (g.kind == "series") "Series" else "Movie",
                                                ).joinToString(" • ")
                                                Text(
                                                    heading,
                                                    style = MaterialTheme.typography.titleSmall,
                                                    maxLines = 1,
                                                    overflow = TextOverflow.Ellipsis,
                                                )
                                                val metaLine = buildString {
                                                    append("${g.editionCount} edition(s)")
                                                    if (g.requiredReplicaCount > 0) {
                                                        append(" • ${g.verifiedReplicaCount}/${g.requiredReplicaCount} replicas")
                                                    }
                                                    append(" • ${formatBytes(g.totalSize)}")
                                                    g.lastPublishedAt?.take(10)?.let { append(" • pub $it") }
                                                }
                                                Text(
                                                    metaLine,
                                                    style = tabularLabelSmall(),
                                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                )
                                                g.lastError?.let { err ->
                                                    Text(
                                                        err,
                                                        style = MaterialTheme.typography.bodySmall,
                                                        color = MaterialTheme.colorScheme.error,
                                                        maxLines = 1,
                                                        overflow = TextOverflow.Ellipsis,
                                                    )
                                                }
                                            }
                                            Spacer(Modifier.width(8.dp))
                                            StatusChip(chip.first, chip.second)
                                            TextButton(
                                                onClick = { vm.toggleGroupExpanded(g.titleId) },
                                                modifier = Modifier
                                                    .heightIn(min = 48.dp)
                                                    .testTag("toggle_group_${g.titleId}"),
                                            ) {
                                                Text(if (expanded) "Hide" else "Editions")
                                            }
                                        }

                                        if (expanded) {
                                            if (isLoadingEd && edPage == null) {
                                                Row(
                                                    Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 10.dp),
                                                    verticalAlignment = Alignment.CenterVertically,
                                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                                ) {
                                                    CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                                                    Text("Loading editions…", style = MaterialTheme.typography.bodySmall)
                                                }
                                            }
                                            edPage?.rows?.forEach { ed ->
                                                val rid = ed.releaseId
                                                var menuOpen by remember(rid) { mutableStateOf(false) }
                                                val showAdv = rid in advancedEditions
                                                val edChip = statusBadge(ed.status)
                                                val tech = listOfNotNull(
                                                    ed.resolution,
                                                    ed.codec?.uppercase(),
                                                    ed.hdr,
                                                    ed.container?.uppercase(),
                                                ).joinToString(" • ")

                                                Column(
                                                    Modifier
                                                        .fillMaxWidth()
                                                        .padding(start = 24.dp, end = 8.dp, top = 4.dp, bottom = 6.dp)
                                                        .testTag("release_card_$rid"),
                                                ) {
                                                    Row(
                                                        Modifier.fillMaxWidth().heightIn(min = 48.dp),
                                                        verticalAlignment = Alignment.CenterVertically,
                                                    ) {
                                                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                                            Text(
                                                                ed.label ?: ed.originalFilename ?: "Edition",
                                                                style = MaterialTheme.typography.bodyMedium,
                                                                maxLines = 1,
                                                                overflow = TextOverflow.Ellipsis,
                                                            )
                                                            val detailLine = buildString {
                                                                if (tech.isNotBlank()) append("$tech • ")
                                                                append(formatBytes(ed.fileSize))
                                                                if (ed.requiredReplicaCount > 0) {
                                                                    append(" • ${ed.verifiedReplicaCount}/${ed.requiredReplicaCount} replicas")
                                                                }
                                                            }
                                                            Text(
                                                                detailLine,
                                                                style = tabularBodySmall(),
                                                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                            )
                                                            ed.originalFilename?.takeIf { it != ed.label }?.let { fn ->
                                                                Text(
                                                                    fn,
                                                                    style = MaterialTheme.typography.labelSmall,
                                                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                                    maxLines = 1,
                                                                    overflow = TextOverflow.Ellipsis,
                                                                )
                                                            }
                                                            ed.lastError?.let { err ->
                                                                Text(
                                                                    err,
                                                                    style = MaterialTheme.typography.bodySmall,
                                                                    color = MaterialTheme.colorScheme.error,
                                                                    maxLines = 2,
                                                                    overflow = TextOverflow.Ellipsis,
                                                                )
                                                            }
                                                        }
                                                        StatusChip(edChip.first, edChip.second)
                                                        Box {
                                                            TextButton(
                                                                onClick = { menuOpen = true },
                                                                modifier = Modifier.heightIn(min = 48.dp).testTag("release_menu_$rid"),
                                                            ) { Text("Actions") }
                                                            DropdownMenu(
                                                                expanded = menuOpen,
                                                                onDismissRequest = { menuOpen = false },
                                                            ) {
                                                                DropdownMenuItem(
                                                                    text = { Text("Open job") },
                                                                    onClick = { menuOpen = false; onOpenJob(rid) },
                                                                )
                                                                DropdownMenuItem(
                                                                    text = { Text("View release") },
                                                                    onClick = {
                                                                        menuOpen = false
                                                                        if (twoPane) selectedReleaseId = rid else onOpenRelease(rid)
                                                                    },
                                                                )
                                                                DropdownMenuItem(
                                                                    text = { Text(if (showAdv) "Hide advanced IDs" else "Show advanced IDs") },
                                                                    onClick = {
                                                                        menuOpen = false
                                                                        advancedEditions = if (showAdv) advancedEditions - rid else advancedEditions + rid
                                                                    },
                                                                )
                                                                DropdownMenuItem(
                                                                    text = { Text("Copy release ID") },
                                                                    onClick = {
                                                                        menuOpen = false
                                                                        clipboard.setText(androidx.compose.ui.text.AnnotatedString(rid))
                                                                        actionMessage = "Copied $rid"
                                                                    },
                                                                )
                                                                if (ed.status in setOf("failed", "error", "paused", "staged")) {
                                                                    DropdownMenuItem(
                                                                        text = { Text(if (ed.status == "staged") "Publish" else "Retry") },
                                                                        onClick = {
                                                                            menuOpen = false
                                                                            scope.launch(Dispatchers.IO) {
                                                                                try {
                                                                                    if (ed.status != "staged") ffi { core.jobRetry(rid) }
                                                                                    org.mediavault.publisher.PublishService.startPublish(context, rid)
                                                                                    withContext(Dispatchers.Main) {
                                                                                        actionMessage = if (ed.status == "staged") "Starting publish…" else "Retrying edition…"
                                                                                        onOpenJob(rid)
                                                                                    }
                                                                                } catch (e: MvException) {
                                                                                    withContext(Dispatchers.Main) { actionError = e }
                                                                                }
                                                                            }
                                                                        },
                                                                    )
                                                                }
                                                                if (ed.status == "active" || ed.status == "published") {
                                                                    DropdownMenuItem(
                                                                        text = { Text("Withdraw") },
                                                                        onClick = { menuOpen = false; confirmWithdrawId = rid },
                                                                    )
                                                                }
                                                            }
                                                        }
                                                    }
                                                    if (showAdv) {
                                                        Surface(
                                                            color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.4f),
                                                            shape = MaterialTheme.shapes.small,
                                                            modifier = Modifier.fillMaxWidth().padding(end = 8.dp, bottom = 4.dp),
                                                        ) {
                                                            Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                                                Text("release_id: $rid", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelSmall)
                                                                ed.manifestHash?.let { mh ->
                                                                    Text("manifest_hash: $mh", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelSmall)
                                                                }
                                                                Text(
                                                                    "records: ${ed.recordCount} • distinct objects: ${ed.distinctObjectCount}",
                                                                    fontFamily = FontFamily.Monospace,
                                                                    style = MaterialTheme.typography.labelSmall,
                                                                )
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if (edPage?.hasMore == true) {
                                                TextButton(
                                                    enabled = !isLoadingEd,
                                                    onClick = { vm.loadEditions(g.titleId, append = true) },
                                                    modifier = Modifier
                                                        .padding(start = 24.dp)
                                                        .heightIn(min = 48.dp)
                                                        .testTag("load_more_editions_${g.titleId}"),
                                                ) {
                                                    Text(
                                                        if (isLoadingEd) "Loading…" else
                                                            "Load more editions (${edPage.rows.size} of ${edPage.totalMatching})",
                                                    )
                                                }
                                            }
                                        }
                                        HorizontalDivider()
                                    }
                                }
                            }
                            if (state.hasMore) {
                                item(key = "load_more") {
                                    Box(Modifier.padding(16.dp)) {
                                        OutlinedButton(
                                            enabled = !state.loadingMore,
                                            onClick = { vm.loadMore() },
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .heightIn(min = 48.dp)
                                                .testTag("mv_library_load_more"),
                                        ) {
                                            Text(
                                                if (state.loadingMore) "Loading…" else
                                                    "Load more titles (${state.titleGroups.size} of ${state.totalMatching})"
                                            )
                                        }
                                    }
                                }
                            }
                            if (state.titleGroups.isEmpty()) {
                                item(key = "empty") {
                                    EmptyState(
                                        if (state.query.isNotBlank()) {
                                            "No titles matching \"${state.query.trim()}\"."
                                        } else {
                                            "Your shelf is empty. Add your first file or folder to prepare a release."
                                        },
                                        actionText = if (state.query.isNotBlank()) "Clear search" else "Add media",
                                        onAction = if (state.query.isNotBlank()) ({ vm.setQuery("") }) else onAddMedia,
                                    )
                                }
                            }
                        }
                    }
                }

                confirmWithdrawId?.let { targetRid ->
                    ConfirmDialog(
                        title = "Withdraw $targetRid?",
                        body = "Tombstones are final. This tells every follower to stop serving this release.",
                        confirmText = "Withdraw now",
                        onConfirm = {
                            confirmWithdrawId = null
                            scope.launch(Dispatchers.IO) {
                                try {
                                    ffi { core.withdraw(targetRid) }
                                    withContext(Dispatchers.Main) { actionMessage = "Withdrew $targetRid" }
                                    vm.refresh()
                                } catch (e: MvException) {
                                    withContext(Dispatchers.Main) { actionError = e }
                                }
                            }
                        },
                        onDismiss = { confirmWithdrawId = null },
                    )
                }

                if (twoPane && selectedReleaseId != null) {
                    VerticalDivider()
                    Box(Modifier.weight(1f).fillMaxHeight()) {
                        ReleaseDetailScreen(
                            core = core,
                            releaseId = selectedReleaseId!!,
                            onBack = { selectedReleaseId = null },
                            onOpenJob = onOpenJob,
                        )
                    }
                }
            }
        }
    }
}

/** Release Detail screen with plain-language summary and double-confirmed withdraw. */
@Composable
fun ReleaseDetailScreen(
    core: MvAndroidCore,
    releaseId: String,
    onBack: () -> Unit,
    onOpenJob: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var detail by remember { mutableStateOf<JSONObject?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var withdrawStep by remember { mutableIntStateOf(0) }
    var doneLine by remember { mutableStateOf<String?>(null) }

    fun load() = scope.launch(Dispatchers.IO) {
        try {
            val d = JSONObject(ffi { core.releaseShow(releaseId) })
            withContext(Dispatchers.Main) { detail = d }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    LaunchedEffect(releaseId) { load() }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        TextButton(onClick = onBack, modifier = Modifier.heightIn(min = 48.dp)) { Text("Back") }
        doneLine?.let { InfoBanner(it, BannerTone.Ok) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { load() }) }

        detail?.let { d ->
            val st = d.optString("status")
            val isActive = st == "active" || st == "published"
            Text(d.optString("primary_title"), style = MaterialTheme.typography.headlineSmall)
            StatusChip(
                when (st) {
                    "active", "published" -> "Published"
                    "publishing" -> "Publishing"
                    "withdrawn" -> "Withdrawn"
                    else -> "Staged"
                },
                when (st) {
                    "active", "published" -> MvColors.StatusOk
                    "publishing" -> MvColors.StatusBusy
                    "withdrawn" -> MvColors.StatusFail
                    else -> MvColors.StatusNeutral
                },
            )
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Release ID: ${d.optString("release_id")}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("File size: ${formatBytes(d.optLong("file_size"))}", style = tabularBodyMedium())
                    Text("Encrypted size: ${formatBytes(d.optLong("encrypted_size"))}", style = tabularBodyMedium())
                    Text(
                        "Sealed segments: ${d.optLong("record_count")} × ${formatBytes(d.optLong("record_size"))}",
                        style = tabularBodySmall(),
                    )
                    d.optString("original_filename").takeIf { it.isNotBlank() }?.let {
                        Text("Source file: $it", style = MaterialTheme.typography.bodySmall)
                    }
                    d.optString("published_at").takeIf { it.isNotBlank() }?.let {
                        Text("Published: $it", style = MaterialTheme.typography.bodySmall)
                    }
                    d.optString("synopsis").takeIf { it.isNotBlank() }?.let {
                        Spacer(Modifier.height(4.dp))
                        Text(it, style = MaterialTheme.typography.bodyMedium)
                    }
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(
                    onClick = { onOpenJob(releaseId) },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("open_release_job_button"),
                ) { Text("View job") }
                if (isActive) {
                    Button(
                        colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error),
                        modifier = Modifier.heightIn(min = 48.dp).testTag("withdraw_release_button"),
                        onClick = { withdrawStep = 1 },
                    ) { Text("Withdraw") }
                }
            }
        }
    }

    if (withdrawStep == 1) {
        val title = detail?.optString("primary_title") ?: releaseId
        ConfirmDialog(
            "Withdraw $title?",
            "Tombstones are final. This tells every follower to stop serving this release.",
            "Continue",
            onConfirm = { withdrawStep = 2 },
            onDismiss = { withdrawStep = 0 },
        )
    } else if (withdrawStep == 2) {
        ConfirmDialog(
            "Confirm withdrawal of $releaseId",
            "Withdrawals cannot be undone. Proceed with publishing a permanent tombstone?",
            "Withdraw now",
            onConfirm = {
                withdrawStep = 0
                scope.launch(Dispatchers.IO) {
                    try {
                        ffi { core.withdraw(releaseId) }
                        withContext(Dispatchers.Main) { doneLine = "Release withdrawn." }
                        load()
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { error = e }
                    }
                }
            },
            onDismiss = { withdrawStep = 0 },
        )
    }
}
