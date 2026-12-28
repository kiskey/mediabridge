package org.mediavault.consumer.screens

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
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.consumer.R
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URI

private const val IMPORT_MAX_BYTES = 1_048_576 // 1 MiB cap per SB-S3 / C1
private const val IMPORT_TIMEOUT_MS = 15_000

/**
 * SB-S3 Add publisher (paste / QR / file / image-QR / URL sheet, verification
 * offline) and SB-S4 Publishers / Discovery ("Check now" = one merged cycle).
 * Zero channel/membership copy anywhere (§0.2, R1/R2).
 */
@Composable
fun ImportScreen(
    core: SbAndroidCore,
    initialPayload: String = "",
    onDone: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var paste by remember(initialPayload) { mutableStateOf(initialPayload) }
    var urlInput by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var successLine by remember { mutableStateOf<String?>(null) }

    val pickFile = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            importPublisher(
                core = core,
                scope = scope,
                bytes = {
                    context.contentResolver.openInputStream(uri)?.use { it.readBytes() }
                        ?: throw IllegalArgumentException("Could not open selected file.")
                },
                onSuccess = { line -> successLine = line; onDone() },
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
                onSuccess = { line -> successLine = line; onDone() },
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
                onSuccess = { line -> successLine = line; onDone() },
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
            "Paste the publisher code your publisher shared, scan their QR, pick a file, or fetch from a URL.",
            style = MaterialTheme.typography.bodyMedium,
        )
        if (initialPayload.isNotBlank()) {
            InfoBanner("Loaded a publisher code from a link. Review and tap Import.", BannerTone.Info)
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
                    onSuccess = { line -> successLine = line; onDone() },
                    onError = { error = it },
                    setBusy = { busy = it },
                )
            },
            modifier = Modifier.heightIn(min = 48.dp).testTag("import_submit_button"),
        ) {
            Text("Import")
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
                    onSuccess = { line -> successLine = line; onDone() },
                    onError = { error = it },
                    setBusy = { busy = it },
                )
            },
            modifier = Modifier.heightIn(min = 48.dp).testTag("import_fetch_url_button"),
        ) {
            Text("Fetch & import URL")
        }
        Text(
            "Where do I get this? The publisher shares an export file, QR, or link from MediaVault.",
            style = MaterialTheme.typography.bodySmall,
        )
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        successLine?.let { InfoBanner(it, BannerTone.Ok) }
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
    onSuccess: (String) -> Unit,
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
            val name = json.optString("display_name").ifBlank { json.optString("publisher_id") }
            val line = "Imported publisher $name (${json.optString("publisher_id")})"
            withContext(Dispatchers.Main) { setBusy(false); onSuccess(line) }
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
fun DiscoverScreen(core: SbAndroidCore, onAddPublisher: () -> Unit) {
    val scope = rememberCoroutineScope()
    var publishers by remember { mutableStateOf(listOf<JSONObject>()) }
    var report by remember { mutableStateOf<JSONObject?>(null) }
    var statusMessage by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var confirmRemove by remember { mutableStateOf<String?>(null) }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val arr = JSONArray(ffi { core.publisherList() })
            val parsed = (0 until arr.length()).map { arr.getJSONObject(it) }
            withContext(Dispatchers.Main) { publishers = parsed }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }
    LaunchedEffect(Unit) { refresh() }

    Column(Modifier.fillMaxSize()) {
        Row(
            Modifier.fillMaxWidth().padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                "Publishers",
                style = MaterialTheme.typography.headlineSmall,
                modifier = Modifier.weight(1f),
            )
            OutlinedButton(
                onClick = onAddPublisher,
                modifier = Modifier.heightIn(min = 48.dp).testTag("discover_add_publisher_button"),
            ) {
                Text("Add")
            }
            Button(
                enabled = !busy,
                onClick = {
                    busy = true
                    error = null
                    statusMessage = null
                    scope.launch(Dispatchers.IO) {
                        try {
                            val r = JSONObject(ffi { core.discoverNow() })
                            withContext(Dispatchers.Main) { report = r; busy = false }
                            refresh()
                        } catch (e: MvException) {
                            withContext(Dispatchers.Main) { busy = false; error = e }
                        }
                    }
                },
                modifier = Modifier.heightIn(min = 48.dp).testTag("discover_check_now_button"),
            ) {
                Text(if (busy) "Checking…" else "Check now")
            }
        }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 16.dp))
        statusMessage?.let {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                InfoBanner(it, BannerTone.Ok)
            }
        }
        report?.let { rep ->
            Card(
                Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 6.dp)
                    .testTag("discover_sync_report_card"),
            ) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Last sync summary", style = MaterialTheme.typography.titleSmall)
                    val checked = rep.optLong("publishers_checked", -1)
                    val added = rep.optLong("entries_added", -1)
                    val withdrawn = rep.optLong("entries_withdrawn", -1)
                    val rejected = rep.optLong("rejected", rep.optLong("entries_rejected", -1))
                    val stale = rep.optLong("stale", -1)
                    val summaryParts = buildList {
                        if (checked >= 0) add("checked $checked")
                        if (added >= 0) add("+$added added")
                        if (withdrawn >= 0) add("$withdrawn withdrawn")
                        if (rejected >= 0) add("$rejected rejected")
                        if (stale >= 0) add("$stale stale")
                    }
                    if (summaryParts.isNotEmpty()) {
                        Text(summaryParts.joinToString(" • "), style = MaterialTheme.typography.bodySmall)
                    }
                    rep.optJSONArray("lines")?.let { lines ->
                        for (i in 0 until lines.length()) {
                            Text(lines.getString(i), style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }
            }
        }
        error?.let {
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null; refresh() })
            }
        }
        LazyColumn(Modifier.weight(1f)) {
            items(publishers, key = { it.optString("publisher_id") }) { p ->
                val pid = p.optString("publisher_id")
                val status = p.optString("status", "ok")
                val lastSeq = if (p.isNull("last_seq")) "—" else p.optLong("last_seq").toString()
                val lastErr = p.optString("last_error").takeIf { it.isNotBlank() && it != "null" }
                ListRow(
                    title = p.optString("display_name").ifBlank { pid },
                    subtitle = buildString {
                        append("${p.optString("mode")} • seq $lastSeq")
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
                        enabled = !busy,
                        onClick = {
                            busy = true
                            error = null
                            statusMessage = null
                            scope.launch(Dispatchers.IO) {
                                try {
                                    ffi { core.publisherVerify(pid) }
                                    withContext(Dispatchers.Main) {
                                        busy = false
                                        statusMessage = "Verified $pid"
                                    }
                                    refresh()
                                } catch (e: MvException) {
                                    withContext(Dispatchers.Main) { busy = false; error = e }
                                }
                            }
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("verify_publisher_$pid"),
                    ) {
                        Text("Verify")
                    }
                    TextButton(
                        enabled = !busy,
                        onClick = { confirmRemove = pid },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("remove_publisher_$pid"),
                    ) {
                        Text("Remove", color = MaterialTheme.colorScheme.error)
                    }
                }
                HorizontalDivider()
            }
            if (publishers.isEmpty()) {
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

    confirmRemove?.let { pid ->
        ConfirmDialog(
            title = "Remove publisher?",
            body = "$pid and its catalog entries are removed from this device.",
            confirmText = "Remove",
            onConfirm = {
                confirmRemove = null
                scope.launch(Dispatchers.IO) {
                    try {
                        ffi { core.publisherRemove(pid) }
                        refresh()
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { error = e }
                    }
                }
            },
            onDismiss = { confirmRemove = null },
        )
    }
}
