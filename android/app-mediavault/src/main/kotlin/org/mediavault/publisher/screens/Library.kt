package org.mediavault.publisher.screens

import android.app.Activity
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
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

    val checklist = remember(
        state.hasIdentity,
        backedUp,
        state.hasTelegram,
        state.hasMetadataChannel,
        state.hasStorageChannel,
        state.hasConfirmedChannel,
        state.releases.size,
    ) {
        MetaReviewHelper.buildSetupChecklist(
            hasIdentity = state.hasIdentity,
            backedUp = backedUp,
            hasTelegram = state.hasTelegram,
            hasMetadataChannel = state.hasMetadataChannel,
            hasStorageChannel = state.hasStorageChannel,
            hasConfirmedChannel = state.hasConfirmedChannel,
            hasRelease = state.releases.isNotEmpty(),
            onOpenIdentity = onOpenIdentity,
            onOpenTelegram = onOpenTelegram,
            onOpenChannels = onOpenChannels,
            onOpenAddMedia = onAddMedia,
        )
    }
    val incompleteCount = checklist.count { !it.done }

    BoxWithConstraints(Modifier.fillMaxSize()) {
        val twoPane = maxWidth >= 840.dp
        val gridCols = if (twoPane) GridCells.Adaptive(180.dp) else GridCells.Adaptive(160.dp)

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
                            Text("Library", style = MaterialTheme.typography.headlineSmall)
                            state.status?.let {
                                Text(
                                    "active ${it.optInt("active")} • staged ${it.optInt("staged")} • withdrawn ${it.optInt("withdrawn")}",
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
                        label = { Text("Search releases") },
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 4.dp)
                            .testTag("mv_library_search"),
                    )

                    // Follow-up2 audit §6 P1.3: horizontally scrollable chip
                    // row (narrow-width/large-font safe) with the release-
                    // manager status vocabulary.
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 4.dp)
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        listOf("All", "Draft / Staged", "Publishing", "Published", "Needs attention", "Withdrawn").forEach { f ->
                            FilterChip(
                                selected = state.filter == f,
                                onClick = { vm.setFilter(f) },
                                label = { Text(f) },
                                modifier = Modifier.heightIn(min = 48.dp),
                            )
                        }
                    }

                    state.infoLine?.let { Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) { InfoBanner(it, BannerTone.Ok) } }
                    state.error?.let {
                        Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) {
                            ErrorCard(it.headline, it.detail, it.retriable, onRetry = { vm.refresh() })
                        }
                    }

                    // Follow-up2 audit §6 P1.1: filtering happens SERVER-SIDE
                    // (libraryListPage) with debounced search in the ViewModel —
                    // no full-list pass on recomposition.
                    val visible = state.releases

                    if (state.loading && state.releases.isEmpty()) {
                        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                            repeat(3) {
                                Surface(
                                    shape = MaterialTheme.shapes.medium,
                                    color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.5f),
                                    modifier = Modifier.fillMaxWidth().height(84.dp),
                                ) {}
                            }
                        }
                    } else {
                        LazyVerticalGrid(
                            columns = gridCols,
                            modifier = Modifier.weight(1f),
                            contentPadding = PaddingValues(16.dp),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            items(visible, key = { it.optString("release_id") }) { r ->
                                val rid = r.optString("release_id")
                                // Follow-up2 audit §6 P1.2: compact, information-
                                // dense asset row (title, size, status) instead of
                                // a sparse generic box.
                                Card(
                                    modifier = Modifier.fillMaxWidth().testTag("release_card_$rid"),
                                    onClick = {
                                        if (twoPane) selectedReleaseId = rid else onOpenRelease(rid)
                                    },
                                ) {
                                    Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                                        Row(verticalAlignment = Alignment.CenterVertically) {
                                            Text(
                                                r.optString("title").ifBlank { rid },
                                                style = MaterialTheme.typography.titleSmall,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis,
                                                modifier = Modifier.weight(1f),
                                            )
                                            val chip = when (r.optString("status")) {
                                                "active", "published" -> "Published" to MvColors.StatusOk
                                                "publishing" -> "Publishing" to MvColors.StatusBusy
                                                "withdrawn" -> "Withdrawn" to MvColors.StatusFail
                                                "failed" -> "Needs attention" to MvColors.StatusFail
                                                else -> "Draft / Staged" to MvColors.StatusNeutral
                                            }
                                            StatusChip(chip.first, chip.second)
                                        }
                                        Text(
                                            formatBytes(r.optLong("file_size")),
                                            style = tabularBodySmall(),
                                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        )
                                    }
                                }
                            }
                            if (state.hasMore) {
                                item(span = { GridItemSpan(maxLineSpan) }) {
                                    // Follow-up2 audit §6 P1.1: paged loading.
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
                                                "Load more (${state.releases.size} of ${state.totalMatching})"
                                        )
                                    }
                                }
                            }
                            if (visible.isEmpty()) {
                                item(span = { GridItemSpan(maxLineSpan) }) {
                                    EmptyState(
                                        if (state.query.isNotBlank()) {
                                            "No releases matching \"${state.query.trim()}\"."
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
