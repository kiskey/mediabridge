package org.mediavault.publisher.screens

import android.app.Activity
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
 * MV-S11 Nostr fabric (with npub/shard/quorum card + directory publish A16).
 */
@Composable
fun NostrScreen(core: MvAndroidCore) {
    val scope = rememberCoroutineScope()
    var detail by remember { mutableStateOf<JSONObject?>(null) }
    var dirStatus by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var report by remember { mutableStateOf<JSONObject?>(null) }
    var dirMsg by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val d = JSONObject(ffi { core.nostrStatusDetail() })
            val ds = JSONObject(ffi { core.directoryStatus() })
            withContext(Dispatchers.Main) { detail = d; dirStatus = ds }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    LaunchedEffect(Unit) { refresh() }

    val relaysArray = detail?.optJSONArray("relays") ?: JSONArray()
    val relays = remember(detail) {
        (0 until relaysArray.length()).map { relaysArray.getJSONObject(it) }
    }

    Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Nostr discovery fabric", style = MaterialTheme.typography.headlineSmall)
        detail?.let { d ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(
                        "Enabled: ${d.optBoolean("enabled")} • Shard ${d.optInt("shard")} of ${d.optInt("shard_count")}",
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        "Quorum: shard ${d.optInt("write_quorum_shard")} • root ${d.optInt("write_quorum_root")}",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    d.optString("npub_hex").takeIf { it.isNotBlank() && it != "null" }?.let {
                        Text("npub (hex): ${it.take(24)}…", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelSmall)
                    }
                }
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(
                enabled = !busy,
                modifier = Modifier.heightIn(min = 48.dp).testTag("nostr_publish_button"),
                onClick = {
                    busy = true
                    scope.launch(Dispatchers.IO) {
                        try {
                            val r = JSONObject(ffi { core.nostrPublish() })
                            withContext(Dispatchers.Main) { report = r; busy = false }
                            refresh()
                        } catch (e: MvException) {
                            withContext(Dispatchers.Main) { busy = false; error = e }
                        }
                    }
                },
            ) { Text(if (busy) "Publishing…" else "Publish bootstrap") }
            OutlinedButton(
                enabled = !busy,
                modifier = Modifier.heightIn(min = 48.dp).testTag("directory_publish_button"),
                onClick = {
                    busy = true
                    scope.launch(Dispatchers.IO) {
                        try {
                            val msg = ffi { core.directoryPublish() }
                            withContext(Dispatchers.Main) { dirMsg = msg; busy = false }
                            refresh()
                        } catch (e: MvException) {
                            withContext(Dispatchers.Main) { busy = false; error = e }
                        }
                    }
                },
            ) { Text("Publish directory") }
        }
        dirStatus?.let { ds ->
            val ch = ds.optString("channel_ref").takeIf { it.isNotBlank() && it != "null" } ?: "none configured"
            Text("Directory channel: $ch • seq ${ds.optLong("last_seq")}", style = MaterialTheme.typography.bodySmall)
        }
        dirMsg?.let { InfoBanner(it, BannerTone.Ok) }
        report?.let { InfoBanner(it.optString("detail"), if (it.optBoolean("ok")) BannerTone.Ok else BannerTone.Warn) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { refresh() }) }
        LazyColumn(Modifier.weight(1f)) {
            items(relays) { r ->
                ListRow(
                    title = r.optString("url"),
                    subtitle = "tier ${r.optString("tier")} • fails ${r.optInt("consecutive_failures")}",
                    chip = if (r.isNull("last_ok")) "never" else "ok",
                    chipColor = if (r.isNull("last_ok")) MvColors.StatusNeutral else MvColors.StatusOk,
                )
                HorizontalDivider()
            }
            if (relays.isEmpty()) item { EmptyState("No relay results yet.", null) }
        }
    }
}

/** A12: Staging cleanup screen (dry-run preview + confirm clean). */
@Composable
fun StagingScreen(core: MvAndroidCore) {
    val scope = rememberCoroutineScope()
    var daysText by remember { mutableStateOf("7") }
    var report by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var msg by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }

    fun runClean(dryRun: Boolean) {
        busy = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val days = daysText.toLongOrNull()?.coerceAtLeast(0L) ?: 7L
            val r = JSONObject(ffi { core.stagingClean(days, dryRun) })
            withContext(Dispatchers.Main) {
                report = r
                busy = false
                msg = if (dryRun) {
                    "Dry run complete."
                } else {
                    "Reclaimed ${formatBytes(r.optLong("reclaimable_bytes", 0L))}."
                }
            }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e }
            }
        }
    }

    Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text("Staging storage", style = MaterialTheme.typography.headlineSmall)
        OutlinedTextField(
            daysText,
            { daysText = it.filter(Char::isDigit) },
            label = { Text("Keep staged artifacts newer than (days)") },
            modifier = Modifier.fillMaxWidth().testTag("staging_days_input"),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(
                enabled = !busy,
                onClick = { runClean(true) },
                modifier = Modifier.heightIn(min = 48.dp).testTag("staging_dry_run_button"),
            ) { Text("Preview clean") }
            OutlinedButton(
                enabled = !busy,
                onClick = { runClean(false) },
                modifier = Modifier.heightIn(min = 48.dp).testTag("staging_clean_button"),
            ) { Text("Clean now") }
        }
        msg?.let { InfoBanner(it, BannerTone.Info) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable) }
        report?.let { r ->
            val paths = r.optJSONArray("paths") ?: JSONArray()
            val pathList = (0 until paths.length()).map { paths.getString(it) }
            Text("Reclaimable: ${formatBytes(r.optLong("reclaimable_bytes", 0L))} (${pathList.size} item(s))")
            LazyColumn(Modifier.weight(1f)) {
                items(pathList) { p ->
                    Text(p, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace, modifier = Modifier.padding(vertical = 4.dp))
                    HorizontalDivider()
                }
            }
        }
    }
}

/** MV-S12 Doctor — fixed LazyListScope item{} wrapping + governor & budgets. */
@Composable
fun DoctorScreen(core: MvAndroidCore) {
    val scope = rememberCoroutineScope()
    var report by remember { mutableStateOf<JSONObject?>(null) }
    var governor by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }

    fun run() {
        busy = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val r = JSONObject(ffi { core.doctor() })
                val g = runCatching { JSONObject(core.governorDiagnostics()) }.getOrNull()
                withContext(Dispatchers.Main) { report = r; governor = g; busy = false }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e }
            }
        }
    }

    LaunchedEffect(Unit) { run() }

    val checksArr = report?.optJSONArray("checks") ?: JSONArray()
    val checks = remember(report) { (0 until checksArr.length()).map { checksArr.getJSONObject(it) } }
    val budgetsArr = report?.optJSONArray("budgets") ?: JSONArray()
    val budgets = remember(report) { (0 until budgetsArr.length()).map { budgetsArr.getJSONObject(it) } }

    Column(Modifier.fillMaxSize().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Diagnostics (Doctor)", style = MaterialTheme.typography.headlineSmall)
        Button(
            enabled = !busy,
            onClick = { run() },
            modifier = Modifier.heightIn(min = 48.dp).testTag("mv_doctor_run_button"),
        ) { Text("Run again") }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { run() }) }
        LazyColumn(Modifier.weight(1f)) {
            items(checks) { c ->
                ListRow(
                    title = c.optString("name"),
                    subtitle = c.optString("detail"),
                    chip = if (c.optBoolean("ok")) "ok" else "FAIL",
                    chipColor = if (c.optBoolean("ok")) MvColors.StatusOk else MvColors.StatusFail,
                )
                HorizontalDivider()
            }
            if (budgets.isNotEmpty()) {
                item {
                    Text(
                        "Budgets (§R)",
                        style = MaterialTheme.typography.titleMedium,
                        modifier = Modifier.padding(top = 12.dp, bottom = 4.dp),
                    )
                }
                items(budgets) { b ->
                    ListRow(title = b.optString("label"), subtitle = b.optString("value"), chip = null)
                    HorizontalDivider()
                }
            }
            governor?.let { g ->
                item {
                    Text(
                        "Upload governor",
                        style = MaterialTheme.typography.titleMedium,
                        modifier = Modifier.padding(top = 12.dp, bottom = 4.dp),
                    )
                    ListRow(
                        title = "In-flight requests",
                        subtitle = "global <= ${g.optInt("global_inflight_limit")} • per-channel <= ${g.optInt("per_channel_inflight_limit")}",
                        chip = "active ${g.optJSONArray("active_publish_releases")?.length() ?: 0}",
                        chipColor = MvColors.StatusBusy,
                    )
                    ListRow(
                        title = "Flood events",
                        subtitle = "${g.optLong("recent_flood_events")} / ${g.optLong("flood_event_budget")} budget",
                        chip = if (g.optLong("recent_flood_events") > 0) "warn" else "ok",
                        chipColor = if (g.optLong("recent_flood_events") > 0) MvColors.StatusWarn else MvColors.StatusOk,
                    )
                }
            }
        }
    }
}

/**
 * MV-S13 Settings tree: fixes "Publisher identity" routing (B-14), adds
 * Staging route (A12), Advanced-mode toggle, and per-key validated Section E
 * widgets alongside the raw TOML editor.
 */
@Composable
fun SettingsScreen(
    core: MvAndroidCore,
    onIdentity: () -> Unit,
    onTelegram: () -> Unit,
    onChannels: () -> Unit,
    onNostr: () -> Unit,
    onStaging: () -> Unit,
    onDoctor: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    val prefs = remember { ctx.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE) }
    var advancedMode by remember { mutableStateOf(prefs.getBoolean("advanced_mode", false)) }
    var config by remember { mutableStateOf("") }
    var editing by remember { mutableStateOf(false) }
    var draft by remember { mutableStateOf("") }
    var recordMib by remember { mutableStateOf("1") }
    var inflightParts by remember { mutableStateOf("3") }
    var error by remember { mutableStateOf<MvException?>(null) }
    var savedLine by remember { mutableStateOf<String?>(null) }

    fun loadConfig() = scope.launch(Dispatchers.IO) {
        runCatching { ffi { core.configGet() } }.onSuccess { txt ->
            withContext(Dispatchers.Main) {
                config = txt
                draft = txt
                recordMib = Regex("""record_size_mib\s*=\s*(\d+)""").find(txt)?.groupValues?.get(1) ?: "1"
                inflightParts = Regex("""upload_inflight_parts\s*=\s*(\d+)""").find(txt)?.groupValues?.get(1) ?: "3"
            }
        }
    }

    LaunchedEffect(Unit) { loadConfig() }

    Column(
        Modifier
            .fillMaxSize()
            .padding(16.dp)
            .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text("Settings", style = MaterialTheme.typography.headlineSmall)
        error?.let { ErrorCard(it.headline, it.detail, it.retriable) }
        savedLine?.let { InfoBanner(it, BannerTone.Ok) }

        // B-14 fix: routes to IdentityScreen, not TelegramSignInScreen
        ListRow("Publisher identity", "Create, back up, restore, rotate", null, onClick = onIdentity)
        HorizontalDivider()
        ListRow("Telegram", "Session, sign in/out, upload limits", null, onClick = onTelegram)
        HorizontalDivider()
        ListRow("Channels", "Storage / metadata / directory channels & policy", null, onClick = onChannels)
        HorizontalDivider()
        ListRow("Staging storage", "Preview and reclaim old staged artifacts", null, onClick = onStaging)
        HorizontalDivider()
        ListRow("Nostr fabric", "Shard/quorum status, publish bootstrap & directory", null, onClick = onNostr)
        HorizontalDivider()
        ListRow("Diagnostics", "Doctor checks, budgets, upload governor", null, onClick = onDoctor)
        HorizontalDivider()

        Row(
            Modifier.fillMaxWidth().padding(vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Advanced mode", style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f))
            Switch(
                checked = advancedMode,
                onCheckedChange = {
                    advancedMode = it
                    prefs.edit().putBoolean("advanced_mode", it).apply()
                },
                modifier = Modifier.testTag("mv_advanced_mode_switch"),
            )
        }

        if (advancedMode) {
            Text("Publishing defaults", style = MaterialTheme.typography.titleSmall)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                listOf("1", "2", "4").forEach { mib ->
                    FilterChip(
                        selected = recordMib == mib,
                        onClick = { recordMib = mib },
                        label = { Text("$mib MiB") },
                    )
                }
            }
            OutlinedTextField(
                inflightParts,
                { inflightParts = it.filter(Char::isDigit) },
                label = { Text("upload_inflight_parts (1..=8)") },
                modifier = Modifier.fillMaxWidth(),
            )
            Button(
                onClick = {
                    val updated = config
                        .replace(Regex("""record_size_mib\s*=\s*\d+"""), "record_size_mib = $recordMib")
                        .replace(Regex("""upload_inflight_parts\s*=\s*\d+"""), "upload_inflight_parts = ${inflightParts.ifBlank { "3" }}")
                    scope.launch(Dispatchers.IO) {
                        try {
                            ffi { core.configSave(updated) }
                            withContext(Dispatchers.Main) {
                                config = updated
                                draft = updated
                                savedLine = "Publishing defaults saved and validated."
                                error = null
                            }
                        } catch (e: MvException) {
                            withContext(Dispatchers.Main) { error = e }
                        }
                    }
                },
                modifier = Modifier.heightIn(min = 48.dp),
            ) { Text("Save publishing defaults") }

            Spacer(Modifier.height(8.dp))
            if (!editing) {
                TextButton(
                    onClick = { editing = true },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text("Edit raw config.toml") }
            } else {
                OutlinedTextField(draft, { draft = it }, modifier = Modifier.fillMaxWidth().height(320.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = {
                            scope.launch(Dispatchers.IO) {
                                try {
                                    ffi { core.configSave(draft) }
                                    withContext(Dispatchers.Main) {
                                        config = draft
                                        savedLine = "Configuration saved and validated"
                                        editing = false
                                        error = null
                                    }
                                } catch (e: MvException) {
                                    withContext(Dispatchers.Main) { error = e }
                                }
                            }
                        },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Validate and save") }
                    TextButton(
                        onClick = { editing = false; draft = config },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Cancel") }
                }
                Text(
                    "Publish.* keys apply at the next publish; unknown keys are rejected by the engine.",
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
    }
}
