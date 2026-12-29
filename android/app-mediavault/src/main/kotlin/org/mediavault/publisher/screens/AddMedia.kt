package org.mediavault.publisher.screens

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.*

/**
 * MV-S7 Add media (SAF pick via detached fd — B-1/L3) and MV-S8 Review metadata
 * with provenance chips, optional AI enrichment (A8), raw JSON view, and
 * confirm-publish summary step before starting upload (B-12).
 */
@Composable
fun AddMediaScreen(
    core: MvAndroidCore,
    onStaged: () -> Unit,
    onPublishNow: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var pickedPath by remember { mutableStateOf<String?>(null) }
    var pickedName by remember { mutableStateOf<String?>(null) }
    var size by remember { mutableStateOf<Long?>(null) }
    var sha256 by remember { mutableStateOf<String?>(null) }
    var metadataJson by remember { mutableStateOf("{}") }
    var editedTitle by remember { mutableStateOf("") }
    var editedYear by remember { mutableStateOf("") }
    var titleProv by remember { mutableStateOf("filename") }
    var yearProv by remember { mutableStateOf("filename") }
    var showRawJson by remember { mutableStateOf(false) }
    var anyExtension by remember { mutableStateOf(false) }
    var confirmPublishDto by remember { mutableStateOf<JSONObject?>(null) }
    var channelSummary by remember { mutableStateOf("No verified channels yet") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var infoLine by remember { mutableStateOf<String?>(null) }

    // B-25: lazy runtime POST_NOTIFICATIONS request at first publish
    val notifPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { /* degrade silently if denied (X2) */ }

    fun ensureNotifPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching {
                val chs = JSONArray(core.channelList())
                val verified = (0 until chs.length())
                    .map { chs.getJSONObject(it) }
                    .count { it.optString("kind") == "storage" && it.optBoolean("verified") }
                val cfg = core.configGet()
                val replicas = Regex("""replica_count\s*=\s*(\d+)""").find(cfg)?.groupValues?.get(1) ?: "2"
                "$verified verified storage channel(s) • $replicas replica(s)"
            }.onSuccess { summary ->
                withContext(Dispatchers.Main) { channelSummary = summary }
            }
        }
    }

    fun resolveDisplayName(uri: android.net.Uri): String {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) {
                    val v = c.getString(idx)
                    if (!v.isNullOrBlank()) return v
                }
            }
        }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "media.bin"
    }

    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            busy = true
            error = null
            infoLine = null
            scope.launch(Dispatchers.IO) {
                try {
                    val name = resolveDisplayName(uri)
                    // B-1 fix: open ParcelFileDescriptor and transfer ownership via detachFd()
                    val pfd = context.contentResolver.openFileDescriptor(uri, "r")
                        ?: throw MvException("""{"code":"E_IO","kind":"runtime","detail":"Unable to open selected file descriptor","retriable":false}""")
                    val copied = ffi { core.safCopy(name, pfd) }
                    val meta = ffi { core.metaParse(name) }
                    withContext(Dispatchers.Main) {
                        pickedPath = copied.path
                        pickedName = name
                        size = copied.size
                        sha256 = copied.sha256
                        metadataJson = meta
                        val v = JSONObject(meta)
                        val tObj = v.optJSONObject("primary_title")
                        val yObj = v.optJSONObject("year")
                        editedTitle = tObj?.optString("value")?.takeIf { it != "null" } ?: ""
                        titleProv = tObj?.optString("provenance")?.ifBlank { "filename" } ?: "filename"
                        editedYear = yObj?.optString("value")?.takeIf { it != "null" && it.isNotBlank() } ?: ""
                        yearProv = yObj?.optString("provenance")?.ifBlank { "filename" } ?: "filename"
                        busy = false
                    }
                } catch (e: MvException) {
                    withContext(Dispatchers.Main) { busy = false; error = e }
                }
            }
        }
    }

    fun buildEditedMeta(): String {
        val doc = runCatching { JSONObject(metadataJson) }.getOrElse { JSONObject() }
        if (editedTitle.isNotBlank()) {
            val f = doc.optJSONObject("primary_title") ?: JSONObject()
            f.put("value", editedTitle.trim())
            f.put("provenance", "user")
            doc.put("primary_title", f)
        }
        if (editedYear.isNotBlank()) {
            editedYear.trim().toLongOrNull()?.let { yr ->
                val f = doc.optJSONObject("year") ?: JSONObject()
                f.put("value", yr)
                f.put("provenance", "user")
                doc.put("year", f)
            }
        }
        return doc.toString()
    }

    Column(
        Modifier
            .fillMaxSize()
            .padding(16.dp)
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Add media", style = MaterialTheme.typography.headlineSmall)
        infoLine?.let { InfoBanner(it, BannerTone.Info) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }

        if (pickedPath == null) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilterChip(
                    selected = anyExtension,
                    onClick = { anyExtension = !anyExtension },
                    label = { Text("Allow any file extension") },
                )
            }
            Button(
                enabled = !busy,
                modifier = Modifier.heightIn(min = 48.dp).testTag("pick_media_button"),
                onClick = {
                    val mime = if (anyExtension) arrayOf("*/*") else arrayOf("video/*", "application/x-matroska", "application/octet-stream")
                    pick.launch(mime)
                },
            ) { Text("Pick a file") }
            Text(
                "Files are copied via Android Storage Access Framework into the app inbox for offline staging.",
                style = MaterialTheme.typography.bodySmall,
            )
            if (busy) CircularProgressIndicator()
        } else {
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(pickedName ?: "", style = MaterialTheme.typography.titleSmall)
                    Text("${formatBytes(size ?: 0L)} copied into app inbox", style = MaterialTheme.typography.bodySmall)
                    sha256?.let {
                        Text("sha256: ${it.take(24)}…", style = MaterialTheme.typography.labelSmall, fontFamily = FontFamily.Monospace)
                    }
                }
            }

            // Review metadata (MV-S8) with provenance chips
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = editedTitle,
                    onValueChange = { editedTitle = it; titleProv = "user" },
                    label = { Text("Title") },
                    modifier = Modifier.weight(1f).testTag("meta_title_input"),
                )
                StatusChip(titleProv, if (titleProv == "user") MvColors.StatusBusy else MvColors.StatusNeutral)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = editedYear,
                    onValueChange = { editedYear = it.filter(Char::isDigit); yearProv = "user" },
                    label = { Text("Year") },
                    modifier = Modifier.weight(1f).testTag("meta_year_input"),
                )
                StatusChip(yearProv, if (yearProv == "user") MvColors.StatusBusy else MvColors.StatusNeutral)
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(
                    enabled = !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("ai_enrich_button"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                val res = ffi { core.aiExtract(pickedName.orEmpty(), "", "") }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    infoLine = if (res == "null" || res.isBlank()) {
                                        "No AI enrichment returned (configure [ai] in Settings)."
                                    } else {
                                        metadataJson = res
                                        "Metadata enrichment fetched."
                                    }
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Enrich with AI") }
                TextButton(
                    onClick = { showRawJson = !showRawJson },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("toggle_raw_meta_json"),
                ) { Text(if (showRawJson) "Hide raw JSON" else "View raw JSON") }
            }

            if (showRawJson) {
                Surface(shape = MaterialTheme.shapes.small, color = MaterialTheme.colorScheme.surfaceVariant) {
                    Text(
                        buildEditedMeta(),
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        modifier = Modifier.fillMaxWidth().padding(12.dp),
                    )
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("stage_and_publish_button"),
                    onClick = {
                        val path = pickedPath ?: return@Button
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                val raw = ffi { core.stageAdd(path, buildEditedMeta()) }
                                val dto = JSONObject(raw)
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    confirmPublishDto = dto
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Stage and publish") }
                OutlinedButton(
                    enabled = !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("prepare_only_button"),
                    onClick = {
                        val path = pickedPath ?: return@OutlinedButton
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.stageAdd(path, buildEditedMeta()) }
                                withContext(Dispatchers.Main) { busy = false; onStaged() }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Prepare only") }
            }
            Text(
                "Staging is offline — no Telegram session is needed until upload.",
                style = MaterialTheme.typography.bodySmall,
            )
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        }
    }

    // B-12: confirm-publish step with target channels, copies, and encrypted size
    confirmPublishDto?.let { dto ->
        val rid = dto.optString("release_id")
        val encBytes = dto.optLong("encrypted_size")
        val recs = dto.optLong("record_count")
        AlertDialog(
            onDismissRequest = { confirmPublishDto = null },
            title = { Text("Confirm publish") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Release: $rid", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("Targets: $channelSummary", style = MaterialTheme.typography.bodyMedium)
                    Text("Encrypted size: ${formatBytes(encBytes)} ($recs records)", style = MaterialTheme.typography.bodyMedium)
                    Text("Starting upload will run a foreground notification until complete.", style = MaterialTheme.typography.bodySmall)
                }
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmPublishDto = null
                        ensureNotifPermission()
                        onPublishNow(rid)
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("confirm_publish_button"),
                ) { Text("Start publish") }
            },
            dismissButton = {
                TextButton(
                    onClick = {
                        confirmPublishDto = null
                        onStaged()
                    },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text("Keep staged") }
            },
        )
    }
}
