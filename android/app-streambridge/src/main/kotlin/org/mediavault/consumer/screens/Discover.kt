package org.mediavault.consumer.screens

import android.app.Activity
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Refresh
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
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.DiscoverViewModel
import org.mediavault.consumer.DiscoveryCoordinator
import org.mediavault.consumer.StreamBridgeHelper
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

/**
 * SB-S4 Discover screen: manages imported publishers, global discovery runs via
 * [DiscoveryCoordinator], per-publisher verify / sync / remove actions, and an
 * Import publisher entry point.
 */
@Composable
fun DiscoverScreen(
    core: SbAndroidCore,
    viewModel: DiscoverViewModel,
    onAddPublisher: () -> Unit,
) {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("sb_ui", Activity.MODE_PRIVATE) }
    val state by viewModel.uiState.collectAsStateWithLifecycle()
    val discovery by DiscoveryCoordinator.state.collectAsStateWithLifecycle()
    var confirmRemoveId by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(core) {
        DiscoveryCoordinator.hydrate(prefs)
        viewModel.hydrateSyncReport(prefs)
        viewModel.refreshPublishers(core)
    }

    LaunchedEffect(discovery.publishersRevision) {
        if (discovery.publishersRevision > 0) {
            viewModel.refreshPublishers(core)
        }
    }

    Scaffold(
        floatingActionButton = {
            ExtendedFloatingActionButton(
                onClick = onAddPublisher,
                icon = { Icon(Icons.Default.Add, contentDescription = null) },
                text = { Text("Import publisher") },
                modifier = Modifier.testTag("discover_import_fab"),
            )
        },
    ) { innerPadding ->
        Column(
            Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text("Discover", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
                IconButton(
                    enabled = !state.loading && !state.syncing,
                    onClick = { viewModel.refreshPublishers(core) },
                    modifier = Modifier.testTag("discover_refresh_button"),
                ) {
                    Icon(Icons.Default.Refresh, contentDescription = "Refresh publishers")
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
                Button(
                    enabled = !discovery.active && !state.syncing,
                    onClick = { viewModel.checkNow(core, prefs) },
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("discover_check_now_button"),
                ) {
                    Text(if (discovery.active) DiscoveryCoordinator.phaseLabel(discovery) else "Check for updates")
                }
                if (discovery.active) {
                    OutlinedButton(
                        enabled = !discovery.cancelling,
                        onClick = { DiscoveryCoordinator.cancel(core) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("discover_cancel_button"),
                    ) {
                        Text(if (discovery.cancelling) "Cancelling…" else "Cancel")
                    }
                }
            }

            if (discovery.active || state.syncing || state.loading) {
                LinearProgressIndicator(Modifier.fillMaxWidth())
            }
            if (state.phaseLabel.isNotBlank()) {
                Text(state.phaseLabel, style = tabularBodySmall(), color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            state.statusMessage?.let { InfoBanner(it, BannerTone.Ok) }
            state.error?.let {
                ErrorCard(it.headline, it.detail, it.retriable, onRetry = { viewModel.clearError(); viewModel.refreshPublishers(core) })
            }

            if (state.publishers.isEmpty() && !state.loading) {
                EmptyState(
                    text = "No publishers imported yet. Paste or load a signed publisher envelope to populate your library.",
                    actionText = "Import publisher",
                    onAction = onAddPublisher,
                )
            } else {
                LazyColumn(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                    contentPadding = PaddingValues(bottom = 80.dp),
                ) {
                    items(state.publishers, key = { it.optString("publisher_id") }) { pub ->
                        val pid = pub.optString("publisher_id")
                        val displayName = pub.optString("display_name").takeIf { it.isNotBlank() && it != "null" } ?: pid
                        val trusted = pub.optBoolean("trust", false)
                        val mode = pub.optString("mode", "public")
                        val status = pub.optString("status", "active")
                        Card(Modifier.fillMaxWidth().testTag("publisher_card_$pid")) {
                            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                Row(verticalAlignment = Alignment.CenterVertically) {
                                    Column(Modifier.weight(1f)) {
                                        Text(
                                            displayName,
                                            style = MaterialTheme.typography.titleSmall,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        Text(
                                            pid,
                                            style = MaterialTheme.typography.labelSmall,
                                            fontFamily = FontFamily.Monospace,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                    StatusChip(
                                        if (trusted) "Verified" else status,
                                        if (trusted) MvColors.StatusOk else MvColors.StatusNeutral,
                                    )
                                }
                                Text(
                                    "Mode: $mode • Seq: ${pub.optLong("last_seq", 0L)}",
                                    style = tabularBodySmall(),
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                    TextButton(
                                        enabled = !state.syncing && !discovery.active,
                                        onClick = { viewModel.syncPublisher(core, pid) },
                                        modifier = Modifier.heightIn(min = 48.dp).testTag("sync_pub_$pid"),
                                    ) { Text("Sync") }
                                    TextButton(
                                        enabled = !state.syncing,
                                        onClick = { viewModel.verifyPublisher(core, pid) },
                                        modifier = Modifier.heightIn(min = 48.dp).testTag("verify_pub_$pid"),
                                    ) { Text("Verify") }
                                    TextButton(
                                        enabled = !state.syncing,
                                        onClick = { confirmRemoveId = pid },
                                        modifier = Modifier.heightIn(min = 48.dp).testTag("remove_pub_$pid"),
                                    ) { Text("Remove", color = MaterialTheme.colorScheme.error) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    confirmRemoveId?.let { targetPid ->
        ConfirmDialog(
            title = "Remove publisher?",
            body = "Removes $targetPid from this device. You can re-import their signed envelope anytime.",
            confirmText = "Remove",
            onConfirm = {
                confirmRemoveId = null
                viewModel.removePublisher(core, targetPid)
            },
            onDismiss = { confirmRemoveId = null },
        )
    }
}

/**
 * SB-S4b Import publisher screen: accepts a pasted or file-picked signed
 * publisher envelope (read with [readBoundedBytes]), previews restricted-mode
 * flags via [StreamBridgeHelper.inspectImportPayload], and imports via Rust.
 */
@Composable
fun ImportScreen(
    core: SbAndroidCore,
    initialPayload: String = "",
    onImported: (displayName: String, publisherId: String) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var payload by remember(initialPayload) { mutableStateOf(initialPayload) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }

    val preview = remember(payload) { StreamBridgeHelper.inspectImportPayload(payload) }

    val pickFile = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri == null) return@rememberLauncherForActivityResult
        scope.launch(Dispatchers.IO) {
            try {
                val bytes = context.contentResolver.openInputStream(uri)?.use { stream ->
                    readBoundedBytes(stream, maxBytes = 1_048_576)
                } ?: throw MvException(
                    """{"domain":"sb","code":"E_IO","kind":"runtime","detail":"Could not open selected envelope file.","retriable":false}"""
                )
                val txt = String(bytes, Charsets.UTF_8)
                withContext(Dispatchers.Main) { payload = txt; error = null }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { error = e }
            } catch (e: Exception) {
                withContext(Dispatchers.Main) {
                    error = MvException(
                        """{"domain":"sb","code":"E_IO","kind":"runtime","detail":${escapeJsonString(e.message ?: "Could not read envelope file.")},"retriable":false}"""
                    )
                }
            }
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Import publisher", style = MaterialTheme.typography.headlineSmall)
        Text(
            "Paste a signed publisher envelope or load one from storage. StreamBridge verifies the signature before saving.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )

        OutlinedButton(
            enabled = !busy,
            onClick = { pickFile.launch(arrayOf("*/*")) },
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("import_pick_file_button"),
        ) { Text("Load envelope file") }

        OutlinedTextField(
            value = payload,
            onValueChange = { payload = it; error = null },
            label = { Text("Publisher envelope (JSON or base64)") },
            modifier = Modifier.fillMaxWidth().height(180.dp).testTag("import_payload_input"),
        )

        if (preview.looksRestricted) {
            InfoBanner(
                "This publisher advertises a restricted catalog mode. Verify trust before syncing.",
                BannerTone.Warn,
            )
        }
        if (preview.displayNameHint != null || preview.publisherIdHint != null) {
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    preview.displayNameHint?.let { Text("Publisher: $it", style = MaterialTheme.typography.titleSmall) }
                    preview.publisherIdHint?.let {
                        Text(it, style = MaterialTheme.typography.labelSmall, fontFamily = FontFamily.Monospace)
                    }
                }
            }
        }

        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }

        Button(
            enabled = !busy && payload.isNotBlank(),
            onClick = {
                val rawBytes = payload.trim().toByteArray(Charsets.UTF_8)
                busy = true
                error = null
                scope.launch(Dispatchers.IO) {
                    try {
                        val res = JSONObject(ffi { core.publisherImport(rawBytes) })
                        val pid = res.optString("publisher_id").ifBlank { preview.publisherIdHint.orEmpty() }
                        val name = res.optString("display_name")
                            .takeIf { it.isNotBlank() && it != "null" }
                            ?: preview.displayNameHint
                            ?: pid
                        withContext(Dispatchers.Main) {
                            busy = false
                            onImported(name, pid)
                        }
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { busy = false; error = e }
                    }
                }
            },
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("import_submit_button"),
        ) { Text(if (busy) "Verifying & importing…" else "Verify and import") }
    }
}
