package org.mediavault.publisher.screens

import android.app.Activity
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.*

/**
 * MV-S6 Library (home): 2-column release grid, local search, status filters
 * matching core `status='active'`, manual "Publish catalog snapshot" (MV-20),
 * backup reminder banner (MV-S2), and Release Detail route (B-16).
 */
@Composable
fun LibraryScreen(
    core: MvAndroidCore,
    onAddMedia: () -> Unit,
    onOpenRelease: (String) -> Unit,
    onOpenIdentity: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var releases by remember { mutableStateOf(listOf<JSONObject>()) }
    var status by remember { mutableStateOf<JSONObject?>(null) }
    var filter by remember { mutableStateOf("All") }
    var query by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var infoLine by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }
    val backedUp = remember {
        context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE)
            .getBoolean("identity_backed_up", false)
    }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val arr = JSONArray(ffi { core.libraryList() })
            val list = (0 until arr.length()).map { arr.getJSONObject(it) }
            val st = JSONObject(ffi { core.catalogStatus() })
            withContext(Dispatchers.Main) { releases = list; status = st }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    LaunchedEffect(Unit) { refresh() }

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
        Column(Modifier.fillMaxSize().padding(innerPadding)) {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Library", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
                status?.let {
                    Text(
                        "active ${it.optInt("active")} • staged ${it.optInt("staged")} • withdrawn ${it.optInt("withdrawn")}",
                        style = MaterialTheme.typography.labelSmall,
                    )
                }
                IconButton(onClick = onOpenSettings, modifier = Modifier.testTag("library_settings_button")) {
                    Icon(Icons.Default.Settings, contentDescription = "Settings")
                }
            }

            if (!backedUp) {
                Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                    InfoBanner(
                        text = "Back up your publisher ID so you never lose signing control.",
                        tone = BannerTone.Warn,
                        action = onOpenIdentity,
                        actionText = "Back up",
                    )
                }
            }

            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                label = { Text("Search releases") },
                singleLine = true,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 4.dp)
                    .testTag("mv_library_search"),
            )

            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                listOf("All", "Active", "Staged", "Withdrawn").forEach { f ->
                    FilterChip(filter == f, { filter = f }, label = { Text(f) })
                }
            }

            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp),
                horizontalArrangement = Arrangement.End,
            ) {
                TextButton(
                    enabled = !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("publish_snapshot_button"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                val msg = ffi { core.catalogSnapshot() }
                                withContext(Dispatchers.Main) { busy = false; infoLine = msg }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Publish catalog snapshot") }
            }

            infoLine?.let { Box(Modifier.padding(horizontal = 16.dp)) { InfoBanner(it, BannerTone.Ok) } }
            error?.let { Box(Modifier.padding(horizontal = 16.dp)) { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { refresh() }) } }

            val visible = releases.filter { r ->
                val st = r.optString("status")
                val matchesFilter = when (filter) {
                    "All" -> true
                    "Active" -> st == "active" || st == "published"
                    "Staged" -> st == "staged" || st == "publishing"
                    "Withdrawn" -> st == "withdrawn"
                    else -> true
                }
                val q = query.trim()
                val matchesQuery = q.isEmpty() ||
                    r.optString("title").contains(q, ignoreCase = true) ||
                    r.optString("release_id").contains(q, ignoreCase = true)
                matchesFilter && matchesQuery
            }

            LazyVerticalGrid(
                columns = GridCells.Fixed(2),
                modifier = Modifier.weight(1f),
                contentPadding = PaddingValues(16.dp),
            ) {
                items(visible) { r ->
                    val rid = r.optString("release_id")
                    Card(
                        modifier = Modifier.padding(6.dp).testTag("release_card_$rid"),
                        onClick = { onOpenRelease(rid) },
                    ) {
                        Column(Modifier.padding(12.dp)) {
                            Text(r.optString("title"), style = MaterialTheme.typography.titleSmall, maxLines = 2)
                            Text(formatBytes(r.optLong("file_size")), style = MaterialTheme.typography.bodySmall)
                            Spacer(Modifier.height(6.dp))
                            val chip = when (r.optString("status")) {
                                "active", "published" -> "Published" to MvColors.StatusOk
                                "publishing" -> "Publishing" to MvColors.StatusBusy
                                "withdrawn" -> "Withdrawn" to MvColors.StatusFail
                                else -> "Staged" to MvColors.StatusNeutral
                            }
                            StatusChip(chip.first, chip.second)
                        }
                    }
                }
                if (visible.isEmpty()) {
                    item(span = { GridItemSpan(2) }) {
                        EmptyState("Your shelf is empty. Add your first file.", "Add media", onAddMedia)
                    }
                }
            }
        }
    }
}

/** B-16: Release Detail screen — shows metadata/size/status and gates withdraw
 *  strictly to active/published releases with double confirmation (P5). */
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
    var withdrawStep by remember { mutableStateOf(0) } // 0 none, 1 first, 2 second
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
                    Text("Release: ${d.optString("release_id")}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("File size: ${formatBytes(d.optLong("file_size"))}", style = MaterialTheme.typography.bodyMedium)
                    Text("Encrypted size: ${formatBytes(d.optLong("encrypted_size"))}", style = MaterialTheme.typography.bodyMedium)
                    Text("Records: ${d.optLong("record_count")} × ${formatBytes(d.optLong("record_size"))}", style = MaterialTheme.typography.bodySmall)
                    d.optString("original_filename").takeIf { it.isNotBlank() }?.let {
                        Text("Source: $it", style = MaterialTheme.typography.bodySmall)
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
            "Withdraw",
            onConfirm = { withdrawStep = 2 },
            onDismiss = { withdrawStep = 0 },
        )
    } else if (withdrawStep == 2) {
        ConfirmDialog(
            "Are you sure?",
            "Withdraw $releaseId — this cannot be undone.",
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
