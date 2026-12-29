package org.mediavault.consumer.screens

import android.app.Activity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.DiscoveryCoordinator
import org.mediavault.consumer.DiscoverViewModel
import org.mediavault.consumer.R
import org.mediavault.consumer.StreamBridgeHelper
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URI
import java.text.DateFormat
import java.util.Date

private const val IMPORT_MAX_BYTES = 1_048_576 // 1 MiB cap per SB-S3 / P2.13
private const val IMPORT_TIMEOUT_MS = 15_000

/**
 * SB-S3 Add publisher (paste / QR / bounded file / image-QR / URL sheet,
 * restricted-catalog warning, Ed25519 offline verification) and
 * SB-S4 Publishers / Discovery ("Check now" = one merged cycle with error isolation).
 * Zero channel/membership copy anywhere (§0.2, R1/R2).
 */
@Composable
fun ImportScreen(
    core: SbAndroidCore,
    initialPayload: String = "",
    onImported: (displayName: String, publisherId: String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var paste by remember(initialPayload) { mutableStateOf(initialPayload) }
    var urlInput by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }

    val preview = remember(paste) { StreamBridgeHelper.inspectImportPayload(paste) }

    val pickFile = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            importPublisher(
                core = core,
                scope = scope,
                bytes = {
                    context.contentResolver.openInputStream(uri)?.use {
                        readBoundedBytes(it, IMPORT_MAX_BYTES)
                    } ?: throw IllegalArgumentException("Could not open selected file.")
                },
                onSuccess = onImported,
                onError = { error = it },
                setBusy = { busy = it },
            )
        }
    }
    val pickImage = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        // QR-from-image path works WITHOUT CAMERA permission (acceptance C1)
        if (uri != null) {
            importPublisher(
                core = core,
                scope = scope,
                bytes = {
                    val decoded = decodeQrFromImage(context, uri)
                        ?: throw IllegalArgumentException("No QR code found in the selected image.")
                    decoded.toByteArray()
                },
                onSuccess = onImported,
                onError = { error = it },
                setBusy = { busy = it },
            )
        }
    }
    val scanQr = rememberLauncherForActivityResult(QrScanContract()) { text ->
        if (text != null) {
            importPublisher(
                core = core,
                scope = scope,
                bytes = { text.trim().toByteArray() },
                onSuccess = onImported,
                onError = { error = it },
                setBusy = { busy = it },
            )
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .imePadding()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Add publisher", style = MaterialTheme.typography.headlineSmall)
        Text(
            "Paste the publisher code your publisher shared, scan their QR, pick an export file (max 1 MiB), or fetch from an HTTPS URL.",
            style = MaterialTheme.typography.bodyMedium,
        )
        InfoBanner(
            "StreamBridge verifies the publisher's Ed25519 signature locally on this device before adding them.",
            BannerTone.Info,
        )
        if (initialPayload.isNotBlank()) {
            InfoBanner("Loaded a publisher code from a link. Review and tap Import.", BannerTone.Info)
        }
        if (preview.looksRestricted) {
            InfoBanner(
                "Restricted catalogs require secret provisioning not yet supported in StreamBridge.",
                BannerTone.Warn,
            )
        }
        OutlinedTextField(
            value = paste,
            onValueChange = { paste = it },
            label = { Text("Publisher code") },
            minLines = 3,
            maxLines = 6,
            modifier = Modifier.fillMaxWidth().testTag("import_code_input"),
        )
        Button(
            enabled = !busy && paste.isNotBlank(),
            onClick = {
                error = null
                importPublisher(
                    core = core,
                    scope = scope,
                    bytes = { paste.trim().toByteArray() },
                    onSuccess = onImported,
                    onError = { error = it },
                    setBusy = { busy = it },
                )
            },
            modifier = Modifier.heightIn(min = 48.dp).testTag("import_submit_button"),
        ) {
            Text("Verify & Import")
        }
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                enabled = !busy,
                onClick = { error = null; scanQr.launch(null) },
                modifier = Modifier.heightIn(min = 48.dp).testTag("import_scan_qr_button"),
            ) {
                Text("Scan QR")
            }
            OutlinedButton(
                enabled = !busy,
                onClick = { error = null; pickFile.launch(arrayOf("*/*")) },
                modifier = Modifier.heightIn(min = 48.dp).testTag("import_pick_file_button"),
            ) {
                Text("Pick file")
            }
            OutlinedButton(
                enabled = !busy,
                onClick = { error = null; pickImage.launch(arrayOf("image/*")) },
                modifier = Modifier.heightIn(min = 48.dp).testTag("import_from_image_button"),
            ) {
                Text("From image")
            }
        }
        HorizontalDivider()
        Text("Import from URL", style = MaterialTheme.typography.titleMedium)
        OutlinedTextField(
            value = urlInput,
            onValueChange = { urlInput = it },
            label = { Text("https://… publisher file URL (max 1 MiB)") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().testTag("import_url_input"),
        )
        OutlinedButton(
            enabled = !busy && urlInput.isNotBlank(),
            onClick = {
                error = null
                val target = urlInput.trim()
                importPublisher(
                    core = core,
                    scope = scope,
                    bytes = { fetchPublisherBytesFromUrl(target) },
                    onSuccess = onImported,
                    onError = { error = it },
                    setBusy = { busy = it },
                )
            },
            modifier = Modifier.heightIn(min = 48.dp).testTag("import_fetch_url_button"),
        ) {
            Text("Fetch & import URL")
        }
        Text(
            "Where do I get this? The publisher exports an envelope file, QR, or link from MediaVault.",
            style = MaterialTheme.typography.bodySmall,
        )
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
    }
}

private fun fetchPublisherBytesFromUrl(rawUrl: String): ByteArray {
    val uri = try {
        URI(rawUrl)
    } catch (e: Exception) {
        throw IllegalArgumentException("Invalid URL: ${e.message}")
    }
    val scheme = uri.scheme?.lowercase()
    if (scheme != "https" && scheme != "http") {
        throw IllegalArgumentException("Only http and https URLs are supported.")
    }
    val conn = (uri.toURL().openConnection() as HttpURLConnection).apply {
        connectTimeout = IMPORT_TIMEOUT_MS
        readTimeout = IMPORT_TIMEOUT_MS
        instanceFollowRedirects = true
        requestMethod = "GET"
    }
    try {
        val code = conn.responseCode
        if (code !in 200..299) {
            throw IllegalStateException("Server returned HTTP $code.")
        }
        val contentLen = conn.contentLengthLong
        if (contentLen > IMPORT_MAX_BYTES) {
            throw IllegalArgumentException("Publisher file exceeds the 1 MiB limit.")
        }
        conn.inputStream.use { input ->
            val out = ByteArrayOutputStream()
            val buf = ByteArray(8192)
            var total = 0
            while (true) {
                val n = input.read(buf)
                if (n <= 0) break
                total += n
                if (total > IMPORT_MAX_BYTES) {
                    throw IllegalArgumentException("Publisher file exceeds the 1 MiB limit.")
                }
                out.write(buf, 0, n)
            }
            return out.toByteArray()
        }
    } finally {
        conn.disconnect()
    }
}

private fun importPublisher(
    core: SbAndroidCore,
    scope: CoroutineScope,
    bytes: () -> ByteArray,
    onSuccess: (displayName: String, publisherId: String) -> Unit,
    onError: (MvException) -> Unit,
    setBusy: (Boolean) -> Unit,
) {
    setBusy(true)
    scope.launch(Dispatchers.IO) {
        try {
            val payload = bytes()
            if (payload.isEmpty()) {
                throw MvException("""{"domain":"import","code":"EMPTY","kind":"invalid","detail":"Publisher payload is empty.","retriable":false}""")
            }
            val json = JSONObject(ffi { core.publisherImport(payload) })
            val pid = json.optString("publisher_id")
            val name = json.optString("display_name").ifBlank { pid }
            withContext(Dispatchers.Main) {
                setBusy(false)
                onSuccess(name, pid)
            }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { setBusy(false); onError(e) }
        } catch (e: Exception) {
            val wrapped = MvException(
                JSONObject()
                    .put("domain", "import")
                    .put("code", "E_IMPORT")
                    .put("kind", "invalid")
                    .put("detail", e.message ?: e.javaClass.simpleName)
                    .put("retriable", true)
                    .toString()
            )
            withContext(Dispatchers.Main) { setBusy(false); onError(wrapped) }
        }
    }
}

@Composable
fun DiscoverScreen(
    core: SbAndroidCore,
    viewModel: DiscoverViewModel,
    onAddPublisher: () -> Unit,
) {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("sb_ui", Activity.MODE_PRIVATE) }
    val state by viewModel.uiState.collectAsStateWithLifecycle()
    // Follow-up audit §2: the shared, incremental discovery operation state.
    val discovery by DiscoveryCoordinator.state.collectAsStateWithLifecycle()
    var confirmRemove by remember { mutableStateOf<Pair<String, String>?>(null) }
    val detailScope = rememberCoroutineScope()
    // Review 3.0 §7.2: Publisher Details page (Publisher Show parity).
    var detailFor by remember { mutableStateOf<String?>(null) }
    var detail by remember { mutableStateOf<org.mediavault.core.PublisherDetail?>(null) }
    var detailBusy by remember { mutableStateOf(false) }
    var detailError by remember { mutableStateOf<MvException?>(null) }

    fun loadDetail(pid: String) {
        detailFor = pid
        detailBusy = true
        detailError = null
        detailScope.launch(Dispatchers.IO) {
            try {
                val d = ffi { core.publisherShow(pid) }
                withContext(Dispatchers.Main) { detail = d; detailBusy = false }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { detailBusy = false; detailError = e }
            }
        }
    }

    LaunchedEffect(core) {
        DiscoveryCoordinator.hydrate(prefs)
        viewModel.refreshPublishers(core)
    }

    // Audit §8.2: refresh publisher rows when the shared operation (or any
    // single-publisher sync) changes them.
    LaunchedEffect(discovery.publishersRevision) {
        if (discovery.publishersRevision > 0) viewModel.refreshPublishers(core)
    }

    Column(Modifier.fillMaxSize()) {
        Row(
            Modifier.fillMaxWidth().padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(Modifier.weight(1f)) {
                Text("Publishers", style = MaterialTheme.typography.headlineSmall)
                if (state.lastSyncAtMs > 0L) {
                    val formatted = remember(state.lastSyncAtMs) {
                        DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(state.lastSyncAtMs))
                    }
                    Text(
                        "Last checked at $formatted",
                        style = tabularLabelSmall(),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            OutlinedButton(
                onClick = onAddPublisher,
                modifier = Modifier.heightIn(min = 48.dp).testTag("discover_add_publisher_button"),
            ) {
                Text("Add")
            }
            Button(
                // Audit §8.3: single shared operation — a second tap focuses
                // the existing run (Rust enforces single-flight too).
                enabled = !discovery.active && !state.syncing,
                onClick = { viewModel.checkNow(core, prefs) },
                modifier = Modifier.heightIn(min = 48.dp).testTag("discover_check_now_button"),
            ) {
                Text(if (discovery.active) "Checking…" else "Check now")
            }
        }
        if (discovery.active) {
            LinearProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 16.dp))
            Text(
                DiscoveryCoordinator.phaseLabel(discovery),
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
            )
            if (discovery.totalPublishers > 0) {
                Text(
                    "${discovery.completedPublishers}/${discovery.totalPublishers} publishers • " +
                        "${discovery.appliedUpdates} update(s) applied" +
                        (if (discovery.publishersFailed > 0) " • ${discovery.publishersFailed} failed" else ""),
                    style = tabularBodySmall(),
                    modifier = Modifier.padding(horizontal = 16.dp),
                )
            }
        }
        state.statusMessage?.let {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                InfoBanner(it, BannerTone.Ok)
            }
        }
        (discovery.finalReportJson?.let { runCatching { JSONObject(it) }.getOrNull() }
            ?: state.syncReport)?.let { rep ->
            Card(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 6.dp)
                    .testTag("discover_sync_report_card"),
            ) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Last sync summary", style = MaterialTheme.typography.titleSmall)
                    // Follow-up audit §2.5: map the ACTUAL Rust SyncReport DTO:
                    // records_seen, accepted, rejected (array of pairs),
                    // publishers_failed, applied_updates, stale (array).
                    val recordsSeen = rep.optInt("records_seen", 0)
                    val acceptedN = rep.optInt("accepted", 0)
                    val rejectedN = rep.optJSONArray("rejected")?.length() ?: 0
                    val staleN = rep.optJSONArray("stale")?.length() ?: 0
                    val failed = rep.optInt("publishers_failed", 0)
                    val applied = rep.optInt("applied_updates", 0)
                    val summaryParts = buildList {
                        add("$recordsSeen record(s) seen")
                        add("$acceptedN publisher(s) accepted")
                        add("$applied update(s) applied")
                        if (rejectedN > 0) add("$rejectedN rejected")
                        if (staleN > 0) add("$staleN stale")
                        if (failed > 0) add("$failed publisher(s) failed")
                    }
                    if (summaryParts.isNotEmpty()) {
                        Text(summaryParts.joinToString(" • "), style = tabularBodySmall())
                    }
                    rep.optJSONArray("lines")?.let { lines ->
                        for (i in 0 until lines.length()) {
                            Text(lines.getString(i), style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }
            }
        }
        state.error?.let {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                ErrorCard(
                    it.headline,
                    it.detail,
                    it.retriable,
                    onRetry = {
                        viewModel.clearError()
                        viewModel.checkNow(core, prefs)
                    },
                )
            }
        }
        discovery.error?.let {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                ErrorCard(
                    it.headline,
                    it.detail,
                    it.retriable,
                    onRetry = { viewModel.checkNow(core, prefs) },
                )
            }
        }
        LazyColumn(Modifier.weight(1f)) {
            items(state.publishers, key = { it.optString("publisher_id") }) { p ->
                val pid = p.optString("publisher_id")
                val name = p.optString("display_name").ifBlank { pid }
                val mode = p.optString("mode", "public")
                val status = p.optString("status", "ok")
                val lastSeq = if (p.isNull("last_seq")) "—" else p.optLong("last_seq").toString()
                val lastErr = p.optString("last_error").takeIf { it.isNotBlank() && it != "null" }
                ListRow(
                    title = name,
                    subtitle = buildString {
                        append("$mode • seq $lastSeq")
                        if (mode.equals("restricted", ignoreCase = true)) {
                            append(" • restricted catalog unsupported")
                        }
                        if (lastErr != null) append("\n$lastErr")
                    },
                    chip = status,
                    chipColor = when (status) {
                        "ok", "verified", "imported" -> MvColors.StatusOk
                        "stale" -> MvColors.StatusWarn
                        "failed" -> MvColors.StatusFail
                        else -> MvColors.StatusNeutral
                    },
                    onClick = null,
                )
                Row(
                    Modifier.padding(horizontal = 16.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    TextButton(
                        enabled = !discovery.active && !state.syncing,
                        onClick = { loadDetail(pid) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("detail_publisher_$pid"),
                    ) {
                        Text("Details")
                    }
                    TextButton(
                        enabled = !discovery.active && !state.syncing,
                        onClick = { viewModel.syncPublisher(core, pid) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sync_publisher_$pid"),
                    ) {
                        Text("Sync now")
                    }
                    TextButton(
                        enabled = !discovery.active && !state.syncing,
                        onClick = { viewModel.verifyPublisher(core, pid) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("verify_publisher_$pid"),
                    ) {
                        Text("Verify signature")
                    }
                    TextButton(
                        enabled = !discovery.active && !state.syncing,
                        onClick = { confirmRemove = pid to name },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("remove_publisher_$pid"),
                    ) {
                        Text("Remove publisher", color = MaterialTheme.colorScheme.error)
                    }
                }
                HorizontalDivider()
            }
            if (state.publishers.isEmpty() && !state.loading) {
                item(key = "empty_publishers") {
                    EmptyState(
                        stringResource(R.string.discover_empty_hint),
                        "Add publisher",
                        onAddPublisher,
                    )
                }
            }
        }
    }

    detailFor?.let { pid ->
        AlertDialog(
            onDismissRequest = { detailFor = null },
            title = { Text("Publisher details") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    when {
                        detailBusy -> LinearProgressIndicator(Modifier.fillMaxWidth())
                        detailError != null -> ErrorCard(
                            detailError!!.headline,
                            detailError!!.detail,
                            detailError!!.retriable,
                            onRetry = { loadDetail(pid) },
                        )
                        detail != null -> {
                            val d = detail!!
                            Text(d.displayName?.takeIf { it.isNotBlank() } ?: d.publisherId,
                                style = MaterialTheme.typography.titleMedium)
                            LabeledDetail("Publisher ID", d.publisherId)
                            LabeledDetail("Catalog mode", d.mode)
                            LabeledDetail("Status", d.status)
                            LabeledDetail("Trust", if (d.trust) "trusted (signature verified)" else "unverified")
                            LabeledDetail("Last sequence", d.lastSeq?.toString() ?: "—")
                            LabeledDetail("Catalog titles on device", d.catalogTitles.toString())
                            LabeledDetail("Last import/sync", d.lastSyncAt ?: "—")
                            LabeledDetail(
                                "Allowlist",
                                if (d.allowlisted) "accepted by policy" else "NOT on allowlist (sync skipped)",
                            )
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = { detailFor = null }, modifier = Modifier.heightIn(min = 48.dp)) {
                    Text("Close")
                }
            },
        )
    }

    confirmRemove?.let { (pid, name) ->
        ConfirmDialog(
            title = "Remove \"$name\"?",
            body = "Publisher $pid and its local catalog entries will be removed from this device.",
            confirmText = "Remove",
            onConfirm = {
                confirmRemove = null
                viewModel.removePublisher(core, pid)
            },
            onDismiss = { confirmRemove = null },
        )
    }
}

/** Review 3.0 §7.2: compact label/value row for the Publisher Details dialog. */
@Composable
private fun LabeledDetail(label: String, value: String) {
    Column(Modifier.fillMaxWidth()) {
        Text(label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Text(value, style = tabularBodySmall())
    }
}
