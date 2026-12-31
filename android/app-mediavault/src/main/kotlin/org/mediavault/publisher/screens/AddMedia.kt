package org.mediavault.publisher.screens

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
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
import org.mediavault.publisher.*
import org.mediavault.shared.*

/**
 * MV-S7 Add media (Single file, Multi-file, Folder tree SAF preflight — P1.5)
 * and MV-S8 Grouped Metadata Review matching `mv_meta::ExtractedMeta` (P1.4)
 * with non-destructive AI merge, valid `"publisher_confirmed"` provenance,
 * and preflight confirm-publish summary.
 */
@Composable
fun AddMediaScreen(
    core: MvAndroidCore,
    onOpenTelegram: () -> Unit,
    onOpenChannels: () -> Unit,
    onOpenIdentity: () -> Unit,
    onOpenSettings: () -> Unit = {},
    onStaged: () -> Unit,
    onPublishNow: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current

    var anyExtension by remember { mutableStateOf(false) }
    var preflightValid by remember { mutableStateOf<List<BatchMediaCandidate>>(emptyList()) }
    var preflightSkipped by remember { mutableStateOf<List<SkippedMediaCandidate>>(emptyList()) }

    // Active ingested item ready for metadata review / staging
    var activeInboxPath by remember { mutableStateOf<String?>(null) }
    var activeName by remember { mutableStateOf<String?>(null) }
    var activeSize by remember { mutableLongStateOf(0L) }
    var activeSha by remember { mutableStateOf<String?>(null) }

    var baselineForm by remember { mutableStateOf(EditableMetaForm()) }
    var form by remember { mutableStateOf(EditableMetaForm()) }
    var showMoreMeta by remember { mutableStateOf(false) }
    var showRawJson by remember { mutableStateOf(false) }

    var channelSummary by remember { mutableStateOf("Checking channels…") }
    var missingSetupNote by remember { mutableStateOf<String?>(null) }
    var confirmPublishDto by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var busyStage by remember { mutableStateOf("") }
    var batchSummary by remember { mutableStateOf<String?>(null) }
    var infoLine by remember { mutableStateOf<String?>(null) }
    var aiConfigActionNote by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }

    val notifPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { /* degrade silently */ }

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
                val rows = (0 until chs.length()).map { chs.getJSONObject(it) }
                val storageCount = rows.count { it.optString("kind") == "storage" }
                val confirmedCount = rows.count { it.optString("kind") == "storage" && it.optBoolean("verified") }
                val hasMeta = rows.any { it.optString("kind") == "metadata" }
                val hasId = runCatching { core.identityExists() }.getOrDefault(false)
                val tgOk = runCatching { JSONObject(core.tgStatus()).optBoolean("authorized", false) }.getOrDefault(false)
                val cfg = core.configGet()
                val replicas = ConfigSecretCodec.readTomlScalar(cfg, "replica_count", "publish") ?: "2"
                val policy = ConfigSecretCodec.readTomlString(cfg, "distribution_policy", "publish") ?: "spread"
                val summary = "$storageCount storage channel(s) ($confirmedCount confirmed) • $replicas replica(s) • $policy"
                val note = when {
                    !hasId -> "Publisher identity required before publishing (offline staging still works)."
                    !tgOk -> "Telegram sign-in needed to upload (offline staging still works)."
                    !hasMeta || storageCount == 0 -> "Add metadata and storage channels before publishing."
                    else -> null
                }
                summary to note
            }.onSuccess { (summary, note) ->
                withContext(Dispatchers.Main) {
                    channelSummary = summary
                    missingSetupNote = note
                }
            }
        }
    }

    fun ingestSingleCandidate(candidate: BatchMediaCandidate) {
        busy = true
        busyStage = "Copying ${candidate.name} to app inbox and parsing metadata…"
        error = null
        infoLine = null
        scope.launch(Dispatchers.IO) {
            try {
                val pfd = ffi { context.contentResolver.openFileDescriptor(candidate.uri, "r") }
                    ?: throw MvException("""{"domain":"mv","code":"E_IO","kind":"runtime","detail":"Unable to open selected file descriptor","retriable":false}""")
                val copied = ffi { core.safCopy(candidate.name, pfd) }
                val parsedJson = ffi { core.metaParse(candidate.name) }
                val parsedForm = MetaReviewHelper.parseExtractedMeta(parsedJson)
                withContext(Dispatchers.Main) {
                    activeInboxPath = copied.path
                    activeName = candidate.name
                    activeSize = copied.size
                    activeSha = copied.sha256
                    baselineForm = parsedForm
                    form = parsedForm
                    busy = false
                    busyStage = ""
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; busyStage = ""; error = e }
            } catch (e: Exception) {
                val detail = escapeJsonString(e.message ?: e.javaClass.simpleName)
                withContext(Dispatchers.Main) {
                    busy = false
                    busyStage = ""
                    error = MvException("""{"domain":"mv","code":"E_IO","kind":"runtime","detail":$detail,"retriable":false}""")
                }
            }
        }
    }

    fun stageAllBatchOffline() {
        val queue = preflightValid.toList()
        if (queue.isEmpty()) return
        busy = true
        error = null
        batchSummary = null
        scope.launch(Dispatchers.IO) {
            var stagedCount = 0
            val failures = mutableListOf<String>()
            for ((idx, item) in queue.withIndex()) {
                withContext(Dispatchers.Main) {
                    busyStage = "Preparing ${idx + 1} of ${queue.size}: ${item.name}"
                }
                try {
                    val pfd = ffi { context.contentResolver.openFileDescriptor(item.uri, "r") }
                        ?: throw MvException("""{"domain":"mv","code":"E_IO","kind":"runtime","detail":"Unreadable URI for ${item.name}","retriable":false}""")
                    val copied = ffi { core.safCopy(item.name, pfd) }
                    val parsedJson = ffi { core.metaParse(item.name) }
                    ffi { core.stageAdd(copied.path, parsedJson) }
                    stagedCount++
                } catch (e: MvException) {
                    failures += "${item.name}: ${e.headline}"
                } catch (e: Exception) {
                    failures += "${item.name}: ${e.message ?: e.javaClass.simpleName}"
                }
            }
            withContext(Dispatchers.Main) {
                busy = false
                busyStage = ""
                preflightValid = emptyList()
                val note = buildString {
                    append("Prepared $stagedCount of ${queue.size} release(s) offline.")
                    if (failures.isNotEmpty()) append(" Failed: ${failures.joinToString("; ")}")
                }
                batchSummary = note
                if (stagedCount > 0 && failures.isEmpty()) {
                    onStaged()
                }
            }
        }
    }

    val pickSingle = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            val scan = SafBatchScanner.inspectUris(context, listOf(uri), anyExtension)
            preflightSkipped = scan.skipped
            if (scan.valid.size == 1) {
                preflightValid = emptyList()
                ingestSingleCandidate(scan.valid.first())
            } else {
                preflightValid = scan.valid
            }
        }
    }

    val pickMultiple = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) {
            val scan = SafBatchScanner.inspectUris(context, uris, anyExtension)
            preflightValid = scan.valid
            preflightSkipped = scan.skipped
            batchSummary = null
        }
    }

    val pickFolder = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { treeUri ->
        if (treeUri != null) {
            busy = true
            busyStage = "Scanning folder…"
            scope.launch(Dispatchers.IO) {
                val scan = SafBatchScanner.scanFolderTree(context, treeUri, anyExtension)
                withContext(Dispatchers.Main) {
                    busy = false
                    busyStage = ""
                    preflightValid = scan.valid
                    preflightSkipped = scan.skipped
                    batchSummary = null
                }
            }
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
        Text("Add media", style = MaterialTheme.typography.headlineSmall)
        infoLine?.let { InfoBanner(it, BannerTone.Ok) }
        aiConfigActionNote?.let { note ->
            InfoBanner(
                text = note,
                tone = BannerTone.Warn,
                action = onOpenSettings,
                actionText = "Open Settings",
            )
        }
        batchSummary?.let { InfoBanner(it, BannerTone.Info) }
        missingSetupNote?.let { note ->
            InfoBanner(
                text = note,
                tone = BannerTone.Warn,
                action = when {
                    note.contains("identity", ignoreCase = true) -> onOpenIdentity
                    note.contains("Telegram", ignoreCase = true) -> onOpenTelegram
                    else -> onOpenChannels
                },
                actionText = "Fix setup",
            )
        }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }

        if (busy) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
            if (busyStage.isNotBlank()) Text(busyStage, style = MaterialTheme.typography.bodySmall)
        }

        if (activeInboxPath == null) {
            FilterChip(
                selected = anyExtension,
                onClick = { anyExtension = !anyExtension },
                label = { Text("Allow any file extension") },
                modifier = Modifier.heightIn(min = 48.dp),
            )
            val mime = if (anyExtension) arrayOf("*/*") else arrayOf("video/*", "audio/*", "application/x-matroska", "application/octet-stream")
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !busy,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("pick_media_button"),
                    onClick = { pickSingle.launch(mime) },
                ) { Text("Choose file") }
                OutlinedButton(
                    enabled = !busy,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("pick_multiple_button"),
                    onClick = { pickMultiple.launch(mime) },
                ) { Text("Choose files") }
            }
            OutlinedButton(
                enabled = !busy,
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("pick_folder_button"),
                onClick = { pickFolder.launch(null) },
            ) { Text("Choose folder") }

            Text(
                "Files are copied via Android Storage Access Framework into MediaVault's private staging inbox.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )

            if (preflightValid.isNotEmpty() || preflightSkipped.isNotEmpty()) {
                HorizontalDivider()
                Text("Preflight summary", style = MaterialTheme.typography.titleMedium)
                preflightSkipped.forEach { sk ->
                    ListRow(
                        title = sk.name,
                        subtitle = sk.reason,
                        chip = "Skipped",
                        chipColor = MvColors.StatusWarn,
                    )
                    HorizontalDivider()
                }
                preflightValid.forEach { item ->
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(item.name, style = MaterialTheme.typography.bodyMedium)
                            Text(
                                if (item.sizeBytes > 0) formatBytes(item.sizeBytes) else "Unknown size",
                                style = tabularBodySmall(),
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        if (preflightValid.size == 1) {
                            TextButton(
                                enabled = !busy,
                                onClick = {
                                    preflightValid = emptyList()
                                    ingestSingleCandidate(item)
                                },
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) { Text("Review & stage") }
                        }
                        TextButton(
                            enabled = !busy,
                            onClick = { preflightValid = preflightValid.filterNot { it.uri == item.uri } },
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) { Text("Remove") }
                    }
                    HorizontalDivider()
                }
                if (preflightValid.isNotEmpty()) {
                    Button(
                        enabled = !busy,
                        onClick = { stageAllBatchOffline() },
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("stage_batch_button"),
                    ) { Text("Prepare ${preflightValid.size} file(s) offline") }
                }
            }
        } else {
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(activeName ?: "", style = MaterialTheme.typography.titleSmall)
                            Text("${formatBytes(activeSize)} copied to inbox", style = tabularBodySmall())
                        }
                        TextButton(
                            enabled = !busy,
                            onClick = {
                                activeInboxPath = null
                                activeName = null
                                showMoreMeta = false
                            },
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) { Text("Change file") }
                    }
                    activeSha?.let {
                        Text("sha256: ${it.take(24)}…", style = MaterialTheme.typography.labelSmall, fontFamily = FontFamily.Monospace)
                    }
                }
            }

            Text("1. Identity", style = MaterialTheme.typography.titleMedium)

            // Kind selector
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                listOf("movie" to "Movie", "series" to "Series", "episode" to "Episode").forEach { (k, label) ->
                    FilterChip(
                        selected = form.kind.value == k,
                        onClick = {
                            form = form.copy(kind = MetaFieldState(k, MetaReviewHelper.PROVENANCE_CONFIRMED))
                        },
                        label = { Text(label) },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
            }

            MetaFieldRow(
                label = "Primary title",
                field = form.primaryTitle,
                baseline = baselineForm.primaryTitle,
                testTag = "meta_title_input",
                onChange = { v -> form = form.copy(primaryTitle = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                onReset = { form = form.copy(primaryTitle = baselineForm.primaryTitle) },
            )
            MetaFieldRow(
                label = "Release year",
                field = form.year,
                baseline = baselineForm.year,
                testTag = "meta_year_input",
                onChange = { v -> form = form.copy(year = MetaFieldState(v.filter(Char::isDigit).take(4), MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                onReset = { form = form.copy(year = baselineForm.year) },
            )

            if (form.kind.value != "movie") {
                Text("Series details", style = MaterialTheme.typography.titleSmall)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = form.season.value,
                        onValueChange = { v -> form = form.copy(season = MetaFieldState(v.filter(Char::isDigit), MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                        label = { Text("Season") },
                        singleLine = true,
                        modifier = Modifier.weight(1f).testTag("meta_season_input"),
                    )
                    OutlinedTextField(
                        value = form.episode.value,
                        onValueChange = { v -> form = form.copy(episode = MetaFieldState(v.filter(Char::isDigit), MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                        label = { Text("Episode") },
                        singleLine = true,
                        modifier = Modifier.weight(1f).testTag("meta_episode_input"),
                    )
                }
                MetaFieldRow(
                    label = "Episode title",
                    field = form.episodeTitle,
                    baseline = baselineForm.episodeTitle,
                    testTag = "meta_ep_title_input",
                    onChange = { v -> form = form.copy(episodeTitle = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(episodeTitle = baselineForm.episodeTitle) },
                )
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(
                    onClick = { showMoreMeta = !showMoreMeta },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("toggle_more_meta"),
                ) { Text(if (showMoreMeta) "Fewer details" else "More details (Video / Audio / ID)") }

                // audit §2.7: disclose exactly which context the AI preview sends
                Text(
                    "AI preview uses the filename only (never folder names or file contents). " +
                        "If 'Send folder name' is enabled in Settings, the folder is included during staging, not here.",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                TextButton(
                    enabled = !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("ai_enrich_button"),
                    onClick = {
                        busy = true
                        busyStage = "Requesting AI metadata enrichment…"
                        error = null
                        infoLine = null
                        aiConfigActionNote = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                // audit §2.7: the SAF single-file flow has no parent
                                // folder available — this preview is FILENAME-ONLY
                                // by design (disclosed in the UI below). The
                                // staging path still applies send_folder_name from
                                // the real folder via the Rust pipeline fallback.
                                val res = ffi { core.aiExtract(activeName.orEmpty(), "", "") }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    busyStage = ""
                                    if (res == "null" || res.isBlank()) {
                                        aiConfigActionNote = "No AI suggestion returned. Check [ai] enabled, model (e.g. openrouter/free), and API key under Settings → Advanced."
                                    } else {
                                        val merge = MetaReviewHelper.mergeAiMeta(form, res)
                                        form = merge.form
                                        infoLine = "Applied ${merge.appliedFieldsCount} AI suggestion(s) to blank fields; manual edits preserved."
                                    }
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    busyStage = ""
                                    if (e.code == "E_AI_DISABLED" || e.detail.contains("ai.", ignoreCase = true)) {
                                        aiConfigActionNote = e.detail
                                    } else {
                                        error = e
                                    }
                                }
                            }
                        }
                    },
                ) { Text("Enrich with AI") }
            }

            if (form.aiExtras.isNotEmpty() || !form.aiRawJson.isNullOrBlank()) {
                var aiDetailsOpen by remember { mutableStateOf(false) }
                var aiRawOpen by remember { mutableStateOf(false) }
                val evidenceRows = remember(form.aiRawJson) { MetaReviewHelper.buildAiEvidenceRows(form.aiRawJson) }
                Text("4. AI evidence (read-only)", style = MaterialTheme.typography.titleMedium)
                TextButton(
                    onClick = { aiDetailsOpen = !aiDetailsOpen },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("ai_full_details_toggle"),
                ) {
                    Text(
                        if (aiDetailsOpen) "Hide AI details (${form.aiExtras.size} rows)"
                        else "AI details (${form.aiExtras.size} rows)",
                    )
                }
                if (aiDetailsOpen) {
                    Card(Modifier.fillMaxWidth()) {
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                "Read-only normalized AI output. Editing the fields above sets publisher_confirmed provenance without altering this snapshot.",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            // audit §2.9: render BOTH the structured evidence and the
                            // extras lines — never hide one behind the other.
                            evidenceRows.forEach { er ->
                                Text(
                                    "${er.section} · ${er.label}: ${er.value}",
                                    style = MaterialTheme.typography.bodySmall,
                                )
                            }
                            form.aiExtras.forEach { line ->
                                Text(line, style = MaterialTheme.typography.bodySmall)
                            }
                            if (!form.aiRawJson.isNullOrBlank()) {
                                TextButton(
                                    onClick = { aiRawOpen = !aiRawOpen },
                                    modifier = Modifier.heightIn(min = 48.dp).testTag("ai_raw_json_toggle"),
                                ) { Text(if (aiRawOpen) "Hide raw normalized JSON" else "View raw normalized JSON") }
                                if (aiRawOpen) {
                                    Surface(
                                        shape = MaterialTheme.shapes.small,
                                        color = MaterialTheme.colorScheme.surfaceVariant,
                                    ) {
                                        Text(
                                            form.aiRawJson.orEmpty(),
                                            style = MaterialTheme.typography.bodySmall,
                                            fontFamily = FontFamily.Monospace,
                                            modifier = Modifier.fillMaxWidth().padding(10.dp),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (form.aiWarnings.isNotEmpty()) {
                InfoBanner("AI notes: ${form.aiWarnings.joinToString("; ")}", BannerTone.Warn)
            }

            if (showMoreMeta) {
                Text("2. Release", style = MaterialTheme.typography.titleSmall)
                MetaFieldRow(
                    label = "IMDb ID (e.g. tt1234567)",
                    field = form.imdbId,
                    baseline = baselineForm.imdbId,
                    testTag = "meta_imdb_input",
                    onChange = { v -> form = form.copy(imdbId = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(imdbId = baselineForm.imdbId) },
                )

                Text("3. Tracks — video technical tags", style = MaterialTheme.typography.titleSmall)
                MetaFieldRow(
                    label = "Resolution (2160p, 1080p, 720p…)",
                    field = form.resolution,
                    baseline = baselineForm.resolution,
                    testTag = "meta_resolution_input",
                    onChange = { v -> form = form.copy(resolution = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(resolution = baselineForm.resolution) },
                )
                MetaFieldRow(
                    label = "Codec (x265, HEVC, AV1, H.264…)",
                    field = form.codec,
                    baseline = baselineForm.codec,
                    testTag = "meta_codec_input",
                    onChange = { v -> form = form.copy(codec = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(codec = baselineForm.codec) },
                )
                MetaFieldRow(
                    label = "HDR (HDR10, DV, HLG…)",
                    field = form.hdr,
                    baseline = baselineForm.hdr,
                    testTag = "meta_hdr_input",
                    onChange = { v -> form = form.copy(hdr = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(hdr = baselineForm.hdr) },
                )
                MetaFieldRow(
                    label = "Source (BluRay, WEB-DL, HDTV…)",
                    field = form.source,
                    baseline = baselineForm.source,
                    testTag = "meta_source_input",
                    onChange = { v -> form = form.copy(source = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(source = baselineForm.source) },
                )
                MetaFieldRow(
                    label = "Edition / Cut",
                    field = form.edition,
                    baseline = baselineForm.edition,
                    testTag = "meta_edition_input",
                    onChange = { v -> form = form.copy(edition = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(edition = baselineForm.edition) },
                )
                MetaFieldRow(
                    label = "Release group",
                    field = form.releaseGroup,
                    baseline = baselineForm.releaseGroup,
                    testTag = "meta_group_input",
                    onChange = { v -> form = form.copy(releaseGroup = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(releaseGroup = baselineForm.releaseGroup) },
                )
                MetaFieldRow(
                    label = "Container (mkv, mp4…)",
                    field = form.container,
                    baseline = baselineForm.container,
                    testTag = "meta_container_input",
                    onChange = { v -> form = form.copy(container = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(container = baselineForm.container) },
                )

                Text("Audio & subtitles", style = MaterialTheme.typography.titleSmall)
                MetaFieldRow(
                    label = "Audio languages (comma-separated, e.g. en, ja)",
                    field = form.audioLangs,
                    baseline = baselineForm.audioLangs,
                    testTag = "meta_audio_langs_input",
                    onChange = { v -> form = form.copy(audioLangs = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(audioLangs = baselineForm.audioLangs) },
                )
                MetaFieldRow(
                    label = "Subtitle languages (comma-separated)",
                    field = form.subtitleLangs,
                    baseline = baselineForm.subtitleLangs,
                    testTag = "meta_sub_langs_input",
                    onChange = { v -> form = form.copy(subtitleLangs = MetaFieldState(v, MetaReviewHelper.PROVENANCE_CONFIRMED)) },
                    onReset = { form = form.copy(subtitleLangs = baselineForm.subtitleLangs) },
                )

                TextButton(
                    onClick = { showRawJson = !showRawJson },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("toggle_raw_meta_json"),
                ) { Text(if (showRawJson) "Hide metadata JSON" else "View read-only metadata JSON") }

                if (showRawJson) {
                    Surface(shape = MaterialTheme.shapes.small, color = MaterialTheme.colorScheme.surfaceVariant) {
                        Text(
                            MetaReviewHelper.toExtractedMetaJson(form),
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace,
                            modifier = Modifier.fillMaxWidth().padding(12.dp),
                        )
                    }
                }
            }

            val playbackHint = remember(activeName, form.container.value) {
                val lowerName = activeName.orEmpty().lowercase()
                val container = form.container.value.lowercase()
                buildList {
                    if (container.isNotBlank() && container !in setOf("mp4", "mkv", "webm", "m4v", "mov")) {
                        add("Container '$container' may not play in the built-in Android player.")
                    }
                    if (Regex("""\b(dts|dts-hd|truehd|atmos)\b""").containsMatchIn(lowerName)) {
                        add("DTS/TrueHD audio may play silently on Android devices without a compatible decoder.")
                    }
                }.joinToString(" ")
            }
            if (playbackHint.isNotBlank()) {
                InfoBanner(playbackHint, BannerTone.Warn)
            }

            Card(Modifier.fillMaxWidth().testTag("stage_summary_card")) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Submission summary", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(MetaReviewHelper.buildStageSummary(form), style = MaterialTheme.typography.bodySmall)
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !busy,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("stage_and_publish_button"),
                    onClick = {
                        val path = activeInboxPath ?: return@Button
                        busy = true
                        busyStage = "Encrypting and sealing staged objects…"
                        error = null
                        val metaJson = MetaReviewHelper.toExtractedMetaJson(form)
                        val reviewedAiJson = form.aiRawJson
                        scope.launch(Dispatchers.IO) {
                            try {
                                val raw = ffi { core.stageAdd(path, metaJson, reviewedAiJson) }
                                val dto = JSONObject(raw)
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    busyStage = ""
                                    confirmPublishDto = dto
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; busyStage = ""; error = e }
                            }
                        }
                    },
                ) { Text("Prepare & publish") }
                OutlinedButton(
                    enabled = !busy,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag("prepare_only_button"),
                    onClick = {
                        val path = activeInboxPath ?: return@OutlinedButton
                        busy = true
                        busyStage = "Encrypting and sealing offline…"
                        error = null
                        val metaJson = MetaReviewHelper.toExtractedMetaJson(form)
                        val reviewedAiJson = form.aiRawJson
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.stageAdd(path, metaJson, reviewedAiJson) }
                                withContext(Dispatchers.Main) { busy = false; busyStage = ""; onStaged() }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; busyStage = ""; error = e }
                            }
                        }
                    },
                ) { Text("Prepare only") }
            }
            Text(
                "Prepare only: encrypts & seals locally without Telegram. Prepare & publish: opens preflight confirmation before starting background upload.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }

    confirmPublishDto?.let { dto ->
        val rid = dto.optString("release_id")
        val encBytes = dto.optLong("encrypted_size")
        val recs = dto.optLong("record_count")
        AlertDialog(
            onDismissRequest = { confirmPublishDto = null },
            title = { Text("Ready to publish") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Targets: $channelSummary", style = MaterialTheme.typography.bodyMedium)
                    Text("Encrypted upload: ${formatBytes(encBytes)} ($recs records)", style = tabularBodyMedium())
                    Text("Release: $rid", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("Starting upload runs MediaVault's foreground service notification until complete.", style = MaterialTheme.typography.bodySmall)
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
                ) { Text("Start upload") }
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

@Composable
private fun MetaFieldRow(
    label: String,
    field: MetaFieldState,
    baseline: MetaFieldState,
    testTag: String,
    onChange: (String) -> Unit,
    onReset: () -> Unit,
) {
    val provLabel = when (field.provenance) {
        MetaReviewHelper.PROVENANCE_CONFIRMED -> "Edited"
        MetaReviewHelper.PROVENANCE_AI -> "AI suggested"
        MetaReviewHelper.PROVENANCE_FILENAME -> "Filename"
        MetaReviewHelper.PROVENANCE_FOLDER -> "Folder"
        else -> "Unknown"
    }
    val provColor = when (field.provenance) {
        MetaReviewHelper.PROVENANCE_CONFIRMED -> MvColors.StatusBusy
        MetaReviewHelper.PROVENANCE_AI -> MvColors.StatusOk
        else -> MvColors.StatusNeutral
    }
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = field.value,
                onValueChange = onChange,
                label = { Text(label) },
                singleLine = true,
                modifier = Modifier.weight(1f).testTag(testTag),
            )
            StatusChip(provLabel, provColor)
        }
        if (field != baseline) {
            TextButton(
                onClick = onReset,
                modifier = Modifier.heightIn(min = 48.dp),
            ) { Text("Reset to parsed value") }
        }
    }
}
