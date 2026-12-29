package org.mediavault.consumer.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.itemsIndexed
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import coil.compose.AsyncImage
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.consumer.R
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

private const val PAGE_SIZE = 100L

/**
 * SB-S5 Library (home): Movies/Series tabs + debounced FTS5 search +
 * paginated browse (skip/Load more, B-21). Tiles render `poster_url` only when
 * supplied by a manifest — otherwise initial-based (D7: never fabricated).
 */
@Composable
fun LibraryScreen(
    core: SbAndroidCore,
    onOpenTitle: (String) -> Unit,
    onOpenDiscover: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var kind by remember { mutableStateOf("movie") }
    var rows by remember { mutableStateOf(listOf<JSONObject>()) }
    var skip by remember { mutableLongStateOf(0L) }
    var hasMore by remember { mutableStateOf(false) }
    var searchOpen by remember { mutableStateOf(false) }
    var searchQ by remember { mutableStateOf("") }
    var loading by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }

    fun loadPage(targetKind: String, targetSkip: Long, append: Boolean) {
        scope.launch(Dispatchers.IO) {
            withContext(Dispatchers.Main) { loading = true; error = null }
            try {
                val arr = JSONArray(ffi { core.catalogList(targetKind, targetSkip) })
                val page = (0 until arr.length()).map { arr.getJSONObject(it) }
                withContext(Dispatchers.Main) {
                    rows = if (append) rows + page else page
                    skip = targetSkip
                    hasMore = page.size.toLong() >= PAGE_SIZE
                    loading = false
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { loading = false; error = e }
            }
        }
    }

    LaunchedEffect(kind) {
        if (searchQ.isBlank()) {
            loadPage(kind, 0L, append = false)
        }
    }

    // B-21: debounce FTS search (300 ms) instead of firing per keystroke
    LaunchedEffect(searchQ, searchOpen) {
        if (!searchOpen) return@LaunchedEffect
        val q = searchQ.trim()
        if (q.isEmpty()) {
            loadPage(kind, 0L, append = false)
            return@LaunchedEffect
        }
        if (q.length < 2) return@LaunchedEffect
        delay(300)
        withContext(Dispatchers.Main) { loading = true; error = null }
        withContext(Dispatchers.IO) {
            try {
                val arr = JSONArray(ffi { core.catalogSearch(q) })
                val results = (0 until arr.length()).map { arr.getJSONObject(it) }
                withContext(Dispatchers.Main) {
                    rows = results
                    hasMore = false
                    loading = false
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { loading = false; error = e }
            }
        }
    }

    Column(Modifier.fillMaxSize()) {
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
                onClick = {
                    if (searchOpen && searchQ.isNotEmpty()) {
                        searchQ = ""
                    } else {
                        searchOpen = !searchOpen
                    }
                },
                modifier = Modifier.testTag("library_search_toggle"),
            ) {
                Icon(
                    if (searchOpen) Icons.Default.Close else Icons.Default.Search,
                    contentDescription = if (searchOpen) "Close search" else "Search library",
                )
            }
            IconButton(
                onClick = {
                    if (searchOpen && searchQ.trim().length >= 2) {
                        val q = searchQ.trim()
                        scope.launch(Dispatchers.IO) {
                            withContext(Dispatchers.Main) { loading = true; error = null }
                            try {
                                val arr = JSONArray(ffi { core.catalogSearch(q) })
                                val results = (0 until arr.length()).map { arr.getJSONObject(it) }
                                withContext(Dispatchers.Main) { rows = results; hasMore = false; loading = false }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { loading = false; error = e }
                            }
                        }
                    } else {
                        loadPage(kind, 0L, append = false)
                    }
                },
                modifier = Modifier.testTag("library_refresh_button"),
            ) {
                Icon(Icons.Default.Refresh, contentDescription = "Refresh library")
            }
        }

        Row(
            Modifier.padding(horizontal = 16.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            FilterChip(
                selected = kind == "movie",
                onClick = { kind = "movie"; searchOpen = false; searchQ = "" },
                label = { Text("Movies") },
                modifier = Modifier.heightIn(min = 48.dp).testTag("library_tab_movies"),
            )
            FilterChip(
                selected = kind == "series",
                onClick = { kind = "series"; searchOpen = false; searchQ = "" },
                label = { Text("Series") },
                modifier = Modifier.heightIn(min = 48.dp).testTag("library_tab_series"),
            )
        }

        if (searchOpen) {
            OutlinedTextField(
                value = searchQ,
                onValueChange = { searchQ = it },
                label = { Text("Search the library") },
                singleLine = true,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 8.dp)
                    .testTag("library_search_input"),
            )
        }

        if (loading) {
            LinearProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp))
        }

        error?.let {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                ErrorCard(
                    it.headline,
                    it.detail,
                    it.retriable,
                    onRetry = { loadPage(kind, 0L, append = false) },
                )
            }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(2),
            contentPadding = PaddingValues(16.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            modifier = Modifier.weight(1f),
        ) {
            itemsIndexed(rows, key = { index, r -> "${index}_${r.optString("title_id")}" }) { _, r ->
                val titleId = r.optString("title_id")
                val title = r.optString("primary_title").ifBlank { titleId }
                val posterUrl = r.optString("poster_url").takeIf { it.isNotBlank() && it != "null" }
                val initial = title.firstOrNull()?.uppercaseChar()?.toString() ?: "?"
                Card(
                    onClick = { onOpenTitle(titleId) },
                    modifier = Modifier.fillMaxWidth().testTag("title_card_$titleId"),
                ) {
                    Column {
                        if (posterUrl != null) {
                            AsyncImage(
                                model = posterUrl,
                                contentDescription = "$title poster",
                                contentScale = ContentScale.Crop,
                                modifier = Modifier.fillMaxWidth().height(120.dp),
                            )
                        } else {
                            // D7: no-artwork initial tile (never fabricated)
                            Box(
                                Modifier
                                    .fillMaxWidth()
                                    .height(92.dp)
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
                                r.optInt("year").takeIf { it != 0 }?.toString(),
                                r.optString("resolution").takeIf { it.isNotBlank() && it != "null" },
                            ).joinToString(" • ")
                            if (meta.isNotEmpty()) {
                                Text(meta, style = MaterialTheme.typography.bodySmall)
                            }
                            val sizeBytes = r.optLong("size", 0L)
                            if (sizeBytes > 0L) {
                                Text(formatBytes(sizeBytes), style = MaterialTheme.typography.bodySmall)
                            }
                        }
                    }
                }
            }
            if (hasMore && !searchOpen) {
                item(key = "load_more", span = { GridItemSpan(2) }) {
                    OutlinedButton(
                        enabled = !loading,
                        onClick = { loadPage(kind, skip + PAGE_SIZE, append = true) },
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .testTag("library_load_more_button"),
                    ) {
                        Text("Load more")
                    }
                }
            }
            if (!loading && rows.isEmpty()) {
                item(key = "empty_library", span = { GridItemSpan(2) }) {
                    EmptyState(
                        text = if (searchOpen && searchQ.isNotBlank()) {
                            "No matches for \"${searchQ.trim()}\"."
                        } else {
                            stringResource(R.string.library_empty_hint)
                        },
                        actionText = if (searchOpen && searchQ.isNotBlank()) "Clear search" else "Open Discover",
                        onAction = {
                            if (searchOpen && searchQ.isNotBlank()) {
                                searchQ = ""
                                searchOpen = false
                            } else {
                                onOpenDiscover()
                            }
                        },
                    )
                }
            }
        }
    }
}
