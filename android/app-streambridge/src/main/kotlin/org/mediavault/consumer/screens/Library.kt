package org.mediavault.consumer.screens

import android.app.Activity
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.items as listItems
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Sync
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import coil.compose.AsyncImage
import kotlinx.coroutines.delay
import org.mediavault.consumer.DiscoveryCoordinator
import org.mediavault.consumer.SbLibrarySort
import org.mediavault.consumer.SbLibraryViewModel
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*
import java.text.DateFormat
import java.util.Date

/**
 * SB-S5 Library (home): Movies/Series tabs + debounced FTS5 search +
 * paginated local SQL browse vs explicit network "Check for updates" sync (P1.9),
 * adaptive grid + optional >=840dp wide two-pane TitleDetail layout (P2.9).
 */
@Composable
fun LibraryScreen(
    core: SbAndroidCore,
    viewModel: SbLibraryViewModel,
    onOpenTitle: (String) -> Unit,
    onOpenDiscover: () -> Unit,
    onPlay: (kind: String, id: String, releaseId: String) -> Unit,
) {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("sb_ui", Activity.MODE_PRIVATE) }
    val state by viewModel.uiState.collectAsStateWithLifecycle()
    // Follow-up audit §2: observe the SHARED discovery operation. Library
    // reloads local rows every time a publisher batch commits
    // (catalogRevision) — new entries appear without leaving the screen.
    val discovery by DiscoveryCoordinator.state.collectAsStateWithLifecycle()
    var selectedWideTitleId by remember { mutableStateOf<String?>(null) }
    var listMode by remember { mutableStateOf(false) }

    LaunchedEffect(core) {
        DiscoveryCoordinator.hydrate(prefs)
        viewModel.refreshMetadataCounts(core, prefs)
        viewModel.reloadLocal(core, append = false)
    }

    LaunchedEffect(discovery.catalogRevision, discovery.active) {
        if (discovery.catalogRevision > 0) {
            if (discovery.active) delay(800)
            viewModel.reloadLocal(core, append = false)
        }
    }

    LaunchedEffect(discovery.publishersRevision) {
        if (discovery.publishersRevision > 0) {
            viewModel.refreshMetadataCounts(core, prefs)
        }
    }

    // Debounced FTS search (300 ms) on local SQLite index only
    LaunchedEffect(state.searchQuery, state.searchOpen) {
        if (!state.searchOpen) return@LaunchedEffect
        val q = state.searchQuery.trim()
        if (q.isEmpty()) {
            viewModel.reloadLocal(core, append = false)
            return@LaunchedEffect
        }
        if (q.length < 2) {
            viewModel.reloadLocal(core, append = false)
            return@LaunchedEffect
        }
        delay(300)
        viewModel.reloadLocal(core, append = false)
    }

    BoxWithConstraints(Modifier.fillMaxSize()) {
        val isWideTwoPane = maxWidth >= 840.dp
        Row(Modifier.fillMaxSize()) {
            Column(Modifier.weight(if (isWideTwoPane && selectedWideTitleId != null) 0.52f else 1f).fillMaxHeight()) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        "Library",
                        style = MaterialTheme.typography.headlineSmall,
                        modifier = Modifier.weight(1f),
                    )
                    IconButton(
                        onClick = { viewModel.toggleSearch(core) },
                        modifier = Modifier.testTag("library_search_toggle"),
                    ) {
                        Icon(
                            if (state.searchOpen) Icons.Default.Close else Icons.Default.Search,
                            contentDescription = if (state.searchOpen) "Close search" else "Search library",
                        )
                    }
                    IconButton(
                        enabled = !state.loading,
                        onClick = { viewModel.reloadLocal(core, append = false) },
                        modifier = Modifier.testTag("library_refresh_button"),
                    ) {
                        Icon(Icons.Default.Refresh, contentDescription = "Reload local library")
                    }
                    IconButton(
                        enabled = !discovery.active,
                        onClick = { viewModel.checkForUpdates(core, prefs) },
                        modifier = Modifier.testTag("library_sync_updates_button"),
                    ) {
                        Icon(Icons.Default.Sync, contentDescription = "Check for updates")
                    }
                }

                // Follow-up2 audit P2.2/P1.5: shared compact discovery status
                // strip (same state as Discover) with a visible Cancel.
                if (discovery.active) {
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            DiscoveryCoordinator.phaseLabel(discovery) +
                                if (discovery.totalPublishers > 0) {
                                    " • ${discovery.completedPublishers}/${discovery.totalPublishers}" +
                                        (if (discovery.publishersFailed > 0) " • ${discovery.publishersFailed} failed" else "")
                                } else "",
                            style = tabularLabelSmall(),
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            enabled = !discovery.cancelling,
                            onClick = { DiscoveryCoordinator.cancel(core) },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("library_cancel_sync_button"),
                        ) {
                            Text(if (discovery.cancelling) "Cancelling…" else "Cancel")
                        }
                    }
                    LinearProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 16.dp))
                }

                // Freshness / status banner (P1.9)
                val checkedLabel = remember(state.lastCheckedAtMs, state.publisherCount) {
                    val time = if (state.lastCheckedAtMs > 0L) {
                        DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(state.lastCheckedAtMs))
                    } else {
                        "Not checked yet"
                    }
                    "${state.publisherCount} publisher(s) • Last checked: $time"
                }
                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        checkedLabel,
                        style = tabularLabelSmall(),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.weight(1f),
                    )
                }

                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp)
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    FilterChip(
                        selected = state.kind == "movie",
                        onClick = { viewModel.setKind(core, "movie") },
                        label = { Text("Movies") },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("library_tab_movies"),
                    )
                    FilterChip(
                        selected = state.kind == "series",
                        onClick = { viewModel.setKind(core, "series") },
                        label = { Text("Series") },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("library_tab_series"),
                    )
                    FilterChip(
                        selected = !listMode,
                        onClick = { listMode = false },
                        label = { Text("Grid") },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("library_view_grid"),
                    )
                    FilterChip(
                        selected = listMode,
                        onClick = { listMode = true },
                        label = { Text("List") },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("library_view_list"),
                    )
                }

                Row(
                    Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 2.dp)
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    SbLibrarySort.entries.forEach { sortOption ->
                        FilterChip(
                            selected = state.sort == sortOption,
                            onClick = { viewModel.setSort(core, sortOption) },
                            label = { Text("Sort: ${sortOption.label}") },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("library_sort_${sortOption.name.lowercase()}"),
                        )
                    }
                }

                if (state.searchOpen) {
                    OutlinedTextField(
                        value = state.searchQuery,
                        onValueChange = { viewModel.updateSearchQuery(it) },
                        label = { Text("Search local catalog") },
                        supportingText = if (state.searchTooShort) {
                            { Text("Enter at least 2 characters") }
                        } else null,
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 8.dp)
                            .testTag("library_search_input"),
                    )
                }

                if (state.loading && !discovery.active) {
                    LinearProgressIndicator(
                        Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 4.dp),
                    )
                }

                if (state.showingStaleCacheWarning) {
                    Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                        InfoBanner(
                            "Couldn't check for updates — showing your last synced library.",
                            BannerTone.Warn,
                            action = { viewModel.checkForUpdates(core, prefs) },
                            actionText = "Retry",
                        )
                    }
                }

                state.error?.let { err ->
                    if (!state.showingStaleCacheWarning) {
                        Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                            ErrorCard(
                                err.headline,
                                err.detail,
                                err.retriable,
                                onRetry = { viewModel.reloadLocal(core, append = false) },
                            )
                        }
                    }
                }

                if (listMode) {
                    LazyColumn(
                        contentPadding = PaddingValues(16.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                        modifier = Modifier.weight(1f),
                    ) {
                        listItems(
                            state.titles,
                            key = { it.titleId },
                            contentType = { "title_row" },
                        ) { t ->
                            val titleId = t.titleId
                            val title = t.primaryTitle.ifBlank { titleId }
                            val meta = listOfNotNull(
                                t.year?.toString(),
                                t.bestResolution?.takeIf { it.isNotBlank() },
                                if (t.isHdr) "HDR" else null,
                            ).joinToString(" • ")
                            val counts = buildString {
                                if (t.kind == "series") append("${t.episodeCount} episode(s) • ")
                                append("from ${t.publisherCount} publisher(s)")
                                if (t.releaseCount > 1) append(" • ${t.releaseCount} copy(s)")
                                if (t.totalSize > 0L) append(" • ${formatBytes(t.totalSize)} combined")
                            }
                            Card(
                                onClick = {
                                    if (isWideTwoPane) selectedWideTitleId = titleId else onOpenTitle(titleId)
                                },
                                modifier = Modifier.fillMaxWidth().testTag("title_card_$titleId"),
                            ) {
                                Row(Modifier.padding(12.dp), horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                                    if (t.posterUrl != null) {
                                        AsyncImage(
                                            model = t.posterUrl,
                                            contentDescription = "$title poster",
                                            contentScale = ContentScale.Crop,
                                            modifier = Modifier.width(56.dp).aspectRatio(2f / 3f),
                                        )
                                    } else {
                                        Box(
                                            Modifier
                                                .width(56.dp)
                                                .aspectRatio(2f / 3f)
                                                .background(MaterialTheme.colorScheme.secondaryContainer),
                                            contentAlignment = Alignment.Center,
                                        ) {
                                            Text(
                                                title.firstOrNull()?.uppercaseChar()?.toString() ?: "?",
                                                style = MaterialTheme.typography.titleMedium,
                                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                                            )
                                        }
                                    }
                                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                        Text(title, style = MaterialTheme.typography.titleSmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                        if (meta.isNotEmpty()) Text(meta, style = tabularBodySmall())
                                        Text(counts, style = tabularBodySmall(), color = MaterialTheme.colorScheme.onSurfaceVariant)
                                    }
                                }
                            }
                        }
                        if (state.hasMore) {
                            item(key = "load_more_list") {
                                OutlinedButton(
                                    enabled = !state.loading,
                                    onClick = { viewModel.reloadLocal(core, append = true) },
                                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("library_load_more_button"),
                                ) { Text("Load more (${state.titles.size} of ${state.totalMatching})") }
                            }
                        }
                    }
                } else {
                    LazyVerticalGrid(
                        columns = GridCells.Adaptive(minSize = 156.dp),
                        contentPadding = PaddingValues(16.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                        modifier = Modifier.weight(1f),
                    ) {
                        if (state.loading && state.titles.isEmpty()) {
                            items(count = 6, key = { "skeleton_$it" }) {
                                Card(Modifier.fillMaxWidth()) {
                                    Column {
                                        Box(
                                            Modifier
                                                .fillMaxWidth()
                                                .aspectRatio(2f / 3f)
                                                .background(MaterialTheme.colorScheme.surfaceVariant),
                                        )
                                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                            Box(
                                                Modifier
                                                    .fillMaxWidth(0.75f)
                                                    .height(14.dp)
                                                    .background(MaterialTheme.colorScheme.surfaceVariant),
                                            )
                                            Box(
                                                Modifier
                                                    .fillMaxWidth(0.45f)
                                                    .height(10.dp)
                                                    .background(MaterialTheme.colorScheme.surfaceVariant),
                                            )
                                        }
                                    }
                                }
                            }
                        }

                        items(
                            state.titles,
                            key = { it.titleId },
                            contentType = { "title" },
                        ) { t ->
                            val titleId = t.titleId
                            val title = t.primaryTitle.ifBlank { titleId }
                            val posterUrl = t.posterUrl
                            val initial = title.firstOrNull()?.uppercaseChar()?.toString() ?: "?"
                            Card(
                                onClick = {
                                    if (isWideTwoPane) {
                                        selectedWideTitleId = titleId
                                    } else {
                                        onOpenTitle(titleId)
                                    }
                                },
                                modifier = Modifier.fillMaxWidth().testTag("title_card_$titleId"),
                            ) {
                                Column {
                                    if (posterUrl != null) {
                                        AsyncImage(
                                            model = posterUrl,
                                            contentDescription = "$title poster",
                                            contentScale = ContentScale.Crop,
                                            modifier = Modifier.fillMaxWidth().aspectRatio(2f / 3f),
                                        )
                                    } else {
                                        Box(
                                            Modifier
                                                .fillMaxWidth()
                                                .aspectRatio(2f / 3f)
                                                .background(MaterialTheme.colorScheme.secondaryContainer),
                                            contentAlignment = Alignment.Center,
                                        ) {
                                            Text(
                                                initial,
                                                style = MaterialTheme.typography.headlineLarge,
                                                color = MaterialTheme.colorScheme.onSecondaryContainer,
                                            )
                                        }
                                    }
                                    Column(Modifier.padding(12.dp)) {
                                        Text(
                                            title,
                                            style = MaterialTheme.typography.titleSmall,
                                            maxLines = 2,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        val meta = listOfNotNull(
                                            t.year?.toString(),
                                            t.bestResolution?.takeIf { it.isNotBlank() },
                                            if (t.isHdr) "HDR" else null,
                                        ).joinToString(" • ")
                                        if (meta.isNotEmpty()) {
                                            Text(meta, style = tabularBodySmall())
                                        }
                                        Text(
                                            buildString {
                                                append(
                                                    if (t.kind == "series") {
                                                        "${t.episodeCount} episode(s) • "
                                                    } else {
                                                        ""
                                                    },
                                                )
                                                append("from ${t.publisherCount} publisher(s)")
                                                if (t.releaseCount > 1) append(" • ${t.releaseCount} copy(s)")
                                            },
                                            style = tabularBodySmall(),
                                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        )
                                        if (t.totalSize > 0L) {
                                            // audit §4.7: label the aggregate so a
                                            // multi-copy title's storage is not read
                                            // as a single media file's size.
                                            Text(
                                                "Combined copy storage: ${formatBytes(t.totalSize)}",
                                                style = tabularBodySmall(),
                                            )
                                        }
                                    }
                                }
                            }
                        }

                        if (state.hasMore) {
                            item(key = "load_more", span = { GridItemSpan(maxLineSpan) }) {
                                OutlinedButton(
                                    enabled = !state.loading,
                                    onClick = { viewModel.reloadLocal(core, append = true) },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = 48.dp)
                                        .testTag("library_load_more_button"),
                                ) {
                                    Text("Load more (${state.titles.size} of ${state.totalMatching})")
                                }
                            }
                        }

                        if (!state.loading && state.titles.isEmpty()) {
                            item(key = "empty_library", span = { GridItemSpan(maxLineSpan) }) {
                                when {
                                    state.searchTooShort -> EmptyState(
                                        text = "Enter at least 2 characters to search your local catalog.",
                                        actionText = "Clear search",
                                        onAction = { viewModel.toggleSearch(core) },
                                    )
                                    state.searchOpen && state.searchQuery.isNotBlank() -> EmptyState(
                                        text = "No matches for \"${state.searchQuery.trim()}\".",
                                        actionText = "Clear search",
                                        onAction = { viewModel.toggleSearch(core) },
                                    )
                                    state.publisherCount == 0 -> EmptyState(
                                        text = "No publishers added yet. Import a publisher in Discover to see their catalog.",
                                        actionText = "Open Discover",
                                        onAction = onOpenDiscover,
                                    )
                                    else -> EmptyState(
                                        text = "No titles synced yet — run Check for updates.",
                                        actionText = "Check for updates",
                                        onAction = { viewModel.checkForUpdates(core, prefs) },
                                    )
                                }
                            }
                        }
                    }
                }
            }

            if (isWideTwoPane && selectedWideTitleId != null) {
                VerticalDivider()
                Box(Modifier.weight(0.48f).fillMaxHeight()) {
                    TitleDetailScreen(
                        core = core,
                        titleId = selectedWideTitleId!!,
                        onPlay = onPlay,
                    )
                }
            }
        }
    }
}

