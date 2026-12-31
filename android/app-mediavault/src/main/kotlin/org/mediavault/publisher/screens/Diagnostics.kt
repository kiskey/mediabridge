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

    // ---- Follow-up2 30.3 / 30.4: relay topology selection (app vs user) ----
    var relayOpts by remember { mutableStateOf<org.mediavault.shared.NostrRelayOptions?>(null) }
    var relayMode by remember { mutableStateOf("app") }
    var relayEnabled by remember { mutableStateOf(true) }
    var includeRoots by remember { mutableStateOf(setOf<String>()) }
    var includePool by remember { mutableStateOf(setOf<String>()) }
    var userRootsText by remember { mutableStateOf("") }
    var userPoolText by remember { mutableStateOf("") }
    var relayUiState by remember { mutableStateOf("loading") } // loading | loaded | failed | saving | saved
    var relayError by remember { mutableStateOf<String?>(null) }
    val relayBusy = relayUiState == "saving"

    fun applyRelayOptions(o: org.mediavault.shared.NostrRelayOptions) {
        relayOpts = o
        relayMode = o.mode
        relayEnabled = o.enabled
        val rootPart = partitionRelays(o.userRootRelays, o.appRootRelays)
        val poolPart = partitionRelays(o.userRelayPool, o.appRelayPool)
        includeRoots = rootPart.selectedAppRelays
        userRootsText = rootPart.customRelays.joinToString("\n")
        includePool = poolPart.selectedAppRelays
        userPoolText = poolPart.customRelays.joinToString("\n")
    }

    fun loadRelayOptions() = scope.launch(Dispatchers.IO) {
        withContext(Dispatchers.Main) { relayUiState = "loading"; relayError = null }
        try {
            val o = ffi { core.nostrRelayOptions() }
            withContext(Dispatchers.Main) {
                applyRelayOptions(o)
                relayUiState = "loaded"
            }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) {
                relayUiState = "failed"
                relayError = e.detail
            }
        }
    }

    fun saveRelays(replacePool: Boolean, clearCustomPool: Boolean = false) {
        val roots = if (relayMode == "user") {
            mergeRelaySelections(includeRoots, userRootsText)
        } else {
            emptyList()
        }
        val pool = when {
            relayMode != "user" -> emptyList()
            clearCustomPool -> includePool.toList()
            else -> mergeRelaySelections(includePool, userPoolText)
        }
        relayUiState = "saving"
        relayError = null
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val o = ffi { core.nostrRelayUpdate(relayMode, relayEnabled, roots, pool, replacePool) }
                withContext(Dispatchers.Main) {
                    applyRelayOptions(o)
                    relayUiState = "saved"
                    dirMsg = "Nostr relays saved (${o.mode}-provided topology). Applies to the next publish operation."
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) {
                    relayUiState = "failed"
                    relayError = e.detail
                    error = e
                }
            } finally {
                withContext(Dispatchers.Main) {
                    if (relayUiState == "saving") relayUiState = "loaded"
                }
            }
        }
    }

    LaunchedEffect(Unit) { loadRelayOptions() }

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
                        style = tabularBodySmall(),
                    )
                    d.optString("npub_hex").takeIf { it.isNotBlank() && it != "null" }?.let {
                        Text("npub (hex): ${it.take(24)}…", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.labelSmall)
                    }
                }
            }
        }

        // ---- Follow-up2 30.3 / 30.4: relay topology (application vs user) ----
        Card(Modifier.fillMaxWidth().testTag("nostr_relay_card")) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Relay topology", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                    val (stateLabel, stateColor) = when (relayUiState) {
                        "loading" -> "Loading" to MvColors.StatusBusy
                        "saving" -> "Saving" to MvColors.StatusBusy
                        "saved" -> "Saved" to MvColors.StatusOk
                        "failed" -> "Failed" to MvColors.StatusFail
                        else -> "Loaded" to MvColors.StatusNeutral
                    }
                    StatusChip(stateLabel, stateColor)
                }
                if (relayUiState == "loading" || relayUiState == "saving") {
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                }
                relayError?.let {
                    InfoBanner("Relay settings error: $it", BannerTone.Warn)
                }
                relayOpts?.let { o ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            if (relayMode == "app") "Application-provided relays (built-in roots + shard pool)"
                            else "User-provided relays (validated & normalized by Rust)",
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                        Switch(
                            checked = relayEnabled,
                            enabled = !relayBusy,
                            onCheckedChange = { relayEnabled = it; if (relayUiState == "saved") relayUiState = "loaded" },
                            modifier = Modifier.testTag("nostr_enabled_switch"),
                        )
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilterChip(
                            selected = relayMode == "app",
                            enabled = !relayBusy,
                            onClick = { relayMode = "app"; if (relayUiState == "saved") relayUiState = "loaded" },
                            label = { Text("Application-provided") },
                            modifier = Modifier.heightIn(min = 48.dp),
                        )
                        FilterChip(
                            selected = relayMode == "user",
                            enabled = !relayBusy,
                            onClick = { relayMode = "user"; if (relayUiState == "saved") relayUiState = "loaded" },
                            label = { Text("User-provided") },
                            modifier = Modifier.heightIn(min = 48.dp),
                        )
                    }
                    if (relayMode == "app") {
                        Text(
                            "Uses the application's built-in Nostr topology: " +
                                "${o.appRootRelays.size} root relay(s) and a ${o.appRelayPool.size}-relay shard pool " +
                                "(cut into ${o.shardCount} shards × ${o.relaysPerShard} relay(s), " +
                                "write quorum ${o.writeQuorumShard}/${o.relaysPerShard} per shard and ${o.writeQuorumRoot} root ack(s)).",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    } else {
                        Text("Root relays — include from the application list and/or add your own (one wss:// URL per line):", style = MaterialTheme.typography.bodySmall)
                        o.appRootRelays.forEach { r ->
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Checkbox(
                                    checked = r in includeRoots,
                                    enabled = !relayBusy,
                                    onCheckedChange = { on -> includeRoots = if (on) includeRoots + r else includeRoots - r },
                                )
                                Text(r, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                            }
                        }
                        OutlinedTextField(
                            value = userRootsText,
                            enabled = !relayBusy,
                            onValueChange = { userRootsText = it },
                            label = { Text("Your root relays (wss://…)") },
                            modifier = Modifier.fillMaxWidth().testTag("nostr_user_roots"),
                        )
                        Text("Shard pool — shards are cut from this pool (${o.shardCount} shards × ${o.relaysPerShard} relay(s)):", style = MaterialTheme.typography.bodySmall)
                        o.appRelayPool.forEach { r ->
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Checkbox(
                                    checked = r in includePool,
                                    enabled = !relayBusy,
                                    onCheckedChange = { on -> includePool = if (on) includePool + r else includePool - r },
                                )
                                Text(r, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                            }
                        }
                        OutlinedTextField(
                            value = userPoolText,
                            enabled = !relayBusy,
                            onValueChange = { userPoolText = it },
                            label = { Text("Your shard-pool relays (wss://…, optional)") },
                            modifier = Modifier.fillMaxWidth().testTag("nostr_user_pool"),
                        )
                        TextButton(
                            enabled = !relayBusy && (userPoolText.isNotBlank() || o.userRelayPool.isNotEmpty()),
                            onClick = {
                                userPoolText = ""
                                includePool = emptySet()
                                saveRelays(replacePool = true, clearCustomPool = true)
                            },
                            modifier = Modifier.heightIn(min = 48.dp).testTag("nostr_clear_pool"),
                        ) { Text("Clear custom shard pool") }
                    }
                    Text(
                        "Changes apply to the next publish operation. URLs are strictly validated (wss://, ws:// loopback only, no duplicates).",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Button(
                        enabled = !relayBusy,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("nostr_save_relays"),
                        onClick = { saveRelays(replacePool = true) },
                    ) { Text(if (relayBusy) "Saving…" else "Save relay topology") }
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
            Text("Directory channel: $ch • seq ${ds.optLong("last_seq")}", style = tabularBodySmall())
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
                        "Preview complete (no files deleted)."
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
        Text(
            "Reclaims old local staging artifacts outside active upload jobs.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        OutlinedTextField(
            daysText,
            { daysText = it.filter(Char::isDigit) },
            label = { Text("Keep staged artifacts newer than (days)") },
            singleLine = true,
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
            Text("Reclaimable: ${formatBytes(r.optLong("reclaimable_bytes", 0L))} (${pathList.size} item(s))", style = tabularBodyMedium())
            LazyColumn(Modifier.weight(1f)) {
                items(pathList) { p ->
                    Text(p, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace, modifier = Modifier.padding(vertical = 4.dp))
                    HorizontalDivider()
                }
            }
        }
    }
}

/** MV-S12 Doctor with tri-state classification (PASS / Needs setup / FAIL). */
@Composable
fun DoctorScreen(core: MvAndroidCore) {
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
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
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Diagnostics (Doctor)", style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))
            TextButton(
                enabled = report != null,
                onClick = {
                    val bundle = buildString {
                        appendLine("MediaVault Diagnostics Summary (secrets redacted)")
                        checks.forEach { c ->
                            val sev = DoctorClassifier.classify(c.optString("name"), c.optBoolean("ok"), c.optString("detail"))
                            appendLine("- [${sev.label}] ${c.optString("name")}: ${c.optString("detail")}")
                        }
                    }
                    copyToClipboard(ctx, "Diagnostics bundle", bundle, allowSensitive = false)
                },
                modifier = Modifier.heightIn(min = 48.dp),
            ) { Text("Copy bundle") }
        }
        Button(
            enabled = !busy,
            onClick = { run() },
            modifier = Modifier.heightIn(min = 48.dp).testTag("mv_doctor_run_button"),
        ) { Text(if (busy) "Running…" else "Run again") }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { run() }) }
        LazyColumn(Modifier.weight(1f)) {
            items(checks) { c ->
                val name = c.optString("name")
                val detail = c.optString("detail")
                val severity = DoctorClassifier.classify(name, c.optBoolean("ok"), detail)
                val color = when (severity) {
                    CheckSeverity.PASS -> MvColors.StatusOk
                    CheckSeverity.NEEDS_SETUP -> MvColors.StatusWarn
                    CheckSeverity.FAIL -> MvColors.StatusFail
                }
                ListRow(
                    title = name,
                    subtitle = detail,
                    chip = severity.label,
                    chipColor = color,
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
 * MV-S13 Settings (P0.3, P2.1, P2.2):
 * - Simple mode shows only Publisher identity, Telegram, Channels, and Advanced mode toggle.
 * - Advanced tools reveal Staging storage, Nostr fabric, Diagnostics, typed Section E cards,
 *   and a secret-redacted raw config.toml editor guarded by WindowSecureEffect.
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
    // Review 3.0 §4.1: concise status summaries on the Settings root —
    // fetched asynchronously after first frame (never during composition).
    var identitySummary by remember { mutableStateOf<String?>(null) }
    var channelSummary by remember { mutableStateOf<String?>(null) }
    var telegramConfigured by remember { mutableStateOf(false) }
    var advancedMode by remember { mutableStateOf(prefs.getBoolean("advanced_mode", false)) }
    // Follow-up2 audit §4 P1.1/P1.5: typed path uses the SAFE snapshot;
    // raw config.toml is fetched ONLY for the expert raw editor.
    var snapshot by remember { mutableStateOf<org.mediavault.shared.SettingsSnapshot?>(null) }
    var config by remember { mutableStateOf("") }
    var editingRaw by remember { mutableStateOf(false) }
    var revealSecrets by remember { mutableStateOf(false) }
    var confirmReveal by remember { mutableStateOf(false) }
    var draft by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var savedLine by remember { mutableStateOf<String?>(null) }

    WindowSecureEffect(editingRaw)

    fun loadSnapshot() {
        scope.launch(Dispatchers.IO) {
            runCatching { ffi { core.settingsSnapshot() } }.onSuccess { snap ->
                withContext(Dispatchers.Main) { snapshot = snap }
            }
        }
    }

    DisposableEffect(editingRaw) {
        onDispose {
            revealSecrets = false
        }
    }

    fun loadConfig() = scope.launch(Dispatchers.IO) {
        // §4 P1.5: raw TOML only enters Kotlin memory for the raw editor.
        if (config.isBlank()) {
            runCatching { ffi { core.configGet() } }.onSuccess { txt ->
                withContext(Dispatchers.Main) {
                    config = txt
                    draft = if (revealSecrets) txt else ConfigSecretCodec.redactTomlForDisplay(txt)
                }
            }
        }
    }

    /**
     * Follow-up audit §6.1: typed patch path — Rust merges, validates and
     * writes atomically; the AI key goes through its dedicated secret action.
     */
    /** Follow-up2 audit §4 P1.1/P1.3: revision echo + optional secret in ONE
     *  atomic Rust save — no partial secret-then-patch sequence. */
    fun savePatch(patch: JSONObject, aiKey: String?) {
        val snap = snapshot ?: run {
            error = MvException(
                """{"domain":"config","code":"E_SNAPSHOT","kind":"config","detail":"Settings not loaded yet — try again.","retriable":true}"""
            )
            return
        }
        busy = true
        error = null
        savedLine = null
        scope.launch(Dispatchers.IO) {
            try {
                val updated = ffi {
                    core.settingsUpdateWithSecrets(
                        patch,
                        snap.revision,
                        "ai_key".takeIf { aiKey != null },
                        aiKey,
                    )
                }
                val refreshed = if (editingRaw) ffi { core.configGet() } else null
                withContext(Dispatchers.Main) {
                    busy = false
                    snapshot = updated
                    if (refreshed != null) {
                        config = refreshed
                        draft = if (revealSecrets) refreshed else ConfigSecretCodec.redactTomlForDisplay(refreshed)
                    }
                    savedLine = "Configuration validated and saved (typed settings patch)."
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) {
                    busy = false
                    error = e
                    loadSnapshot()
                }
            }
        }
    }

    /** §4 P1.4: explicit Remove-saved-AI-key action. */
    fun removeAiKey() {
        val snap = snapshot ?: return
        busy = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val updated = ffi {
                    core.settingsUpdateWithSecrets(JSONObject(), snap.revision, "ai_key", "")
                }
                withContext(Dispatchers.Main) {
                    busy = false
                    snapshot = updated
                    savedLine = "AI provider key removed."
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e; loadSnapshot() }
            }
        }
    }

    fun saveToml(rawCandidate: String, closeRaw: Boolean = false) {
        busy = true
        error = null
        savedLine = null
        scope.launch(Dispatchers.IO) {
            try {
                ffi { core.configSave(rawCandidate) }
                withContext(Dispatchers.Main) {
                    config = rawCandidate
                    draft = if (revealSecrets) rawCandidate else ConfigSecretCodec.redactTomlForDisplay(rawCandidate)
                    savedLine = "Configuration validated and saved."
                    busy = false
                    if (closeRaw) {
                        editingRaw = false
                        revealSecrets = false
                    }
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e }
            }
        }
    }

    LaunchedEffect(Unit) {
        loadSnapshot()
        loadConfig()
        scope.launch(Dispatchers.IO) {
            val hasIdentity = runCatching { core.identityExists() }.getOrDefault(false)
            val idLine = if (hasIdentity) {
                runCatching {
                    val info = JSONObject(core.identityShow())
                    "Publisher ID ${info.optString("publisher_id").take(16)}…"
                }.getOrDefault("Created")
            } else {
                "Not created yet"
            }
            val tg = runCatching { core.telegramSettingsSnapshot() }
            val chans = runCatching { JSONArray(core.channelList()) }
            val roles = mutableMapOf<String, Int>()
            if (chans.isSuccess) {
                for (i in 0 until chans.getOrNull()!!.length()) {
                    val k = chans.getOrNull()!!.getJSONObject(i).optString("kind")
                    roles[k] = (roles[k] ?: 0) + 1
                }
            }
            withContext(Dispatchers.Main) {
                identitySummary = idLine
                telegramConfigured = tg.getOrNull()?.sessionState != "not_configured"
                channelSummary = buildString {
                    append("${roles["metadata"] ?: 0} metadata • ${roles["storage"] ?: 0} storage • ${roles["directory"] ?: 0} directory")
                    if ((roles["metadata"] ?: 0) == 0 || (roles["storage"] ?: 0) == 0) append(" — setup incomplete")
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
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text("Settings", style = MaterialTheme.typography.headlineSmall)
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
        savedLine?.let { InfoBanner(it, BannerTone.Ok) }

        ListRow(
            "Publisher identity",
            identitySummary ?: "Create, back up, restore signing key",
            if (identitySummary == null || identitySummary == "Not created yet") "Backup recommended" else null,
            onClick = onIdentity,
        )
        HorizontalDivider()
        ListRow(
            "Telegram",
            when {
                telegramConfigured -> "Credentials configured — session, replace or remove"
                else -> "Sign-in required"
            },
            if (telegramConfigured) null else "Needs attention",
            onClick = onTelegram,
        )
        HorizontalDivider()
        ListRow(
            "Destinations & channels",
            channelSummary ?: "Metadata, storage & directory channels",
            null,
            onClick = onChannels,
        )
        HorizontalDivider()

        Row(
            Modifier.fillMaxWidth().padding(vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("Advanced mode", style = MaterialTheme.typography.bodyLarge)
                Text(
                    "Expose diagnostics, staging maintenance, Nostr topology, and typed engine parameters.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            Switch(
                checked = advancedMode,
                onCheckedChange = {
                    advancedMode = it
                    prefs.edit().putBoolean("advanced_mode", it).apply()
                    if (!it) {
                        editingRaw = false
                        revealSecrets = false
                    }
                },
                modifier = Modifier.testTag("mv_advanced_mode_switch"),
            )
        }

        if (advancedMode) {
            HorizontalDivider()
            Text("Advanced tools", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(top = 4.dp))
            ListRow("Staging storage", "Preview and reclaim old staged artifacts", null, onClick = onStaging)
            HorizontalDivider()
            ListRow("Nostr fabric", "Shard/quorum status, publish bootstrap & directory", null, onClick = onNostr)
            HorizontalDivider()
            ListRow("Diagnostics", "Doctor checks, budgets, upload governor", null, onClick = onDoctor)
            HorizontalDivider()

            if (snapshot != null) {
                val snap = snapshot!!
                val aiKeyConfigured = parseAiKeyConfigured(snap.values)
                MvTypedSettingsSection(
                    core = core,
                    values = snap.values,
                    revision = snap.revision,
                    aiKeyConfigured = aiKeyConfigured,
                    onRemoveAiKey = { removeAiKey() },
                    busy = busy,
                    onCommit = { patch, aiKey -> savePatch(patch, aiKey) },
                    onValidationError = { msg ->
                        error = MvException("""{"domain":"config","code":"E_VALIDATE","kind":"config","detail":${escapeJsonString(msg)},"retriable":false}""")
                    },
                )
            }

            if (!editingRaw) {
                TextButton(
                    onClick = {
                        revealSecrets = false
                        draft = ConfigSecretCodec.redactTomlForDisplay(config)
                        editingRaw = true
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("mv_open_raw_toml"),
                ) { Text("Expert: edit raw config.toml (secrets redacted)") }
            } else {
                InfoBanner(
                    text = if (revealSecrets) {
                        "Sensitive secrets are revealed temporarily on this protected screen."
                    } else {
                        "Secret fields (api_hash, api_key) stay masked as \"${ConfigSecretCodec.REDACTED_PLACEHOLDER}\" and are preserved on save."
                    },
                    tone = if (revealSecrets) BannerTone.Warn else BannerTone.Info,
                )
                TextButton(
                    onClick = {
                        if (revealSecrets) {
                            revealSecrets = false
                            draft = ConfigSecretCodec.redactTomlForDisplay(config)
                        } else {
                            confirmReveal = true
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text(if (revealSecrets) "Hide sensitive settings" else "Reveal sensitive settings") }

                OutlinedTextField(
                    value = draft,
                    onValueChange = { draft = it },
                    modifier = Modifier.fillMaxWidth().height(280.dp).testTag("mv_raw_toml_input"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        enabled = !busy,
                        onClick = {
                            val finalToml = if (revealSecrets) draft else ConfigSecretCodec.restoreRedactedSecrets(draft, config)
                            saveToml(finalToml, closeRaw = true)
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("mv_raw_toml_save"),
                    ) { Text("Validate and save") }
                    TextButton(
                        onClick = {
                            editingRaw = false
                            revealSecrets = false
                            draft = ConfigSecretCodec.redactTomlForDisplay(config)
                        },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Cancel") }
                }
            }
        }
    }

    if (confirmReveal) {
        ConfirmDialog(
            title = "Reveal sensitive credentials?",
            body = "api_hash and api_key will be visible while editing this screen.",
            confirmText = "Reveal",
            onConfirm = {
                confirmReveal = false
                revealSecrets = true
                draft = config
            },
            onDismiss = { confirmReveal = false },
        )
    }
}

internal fun parseAiKeyConfigured(values: JSONObject): Boolean {
    val k = values.optJSONObject("ai")?.opt("api_key") ?: return false
    if (k == JSONObject.NULL) return false
    return runCatching { JSONObject(k.toString()).optBoolean("configured") }.getOrDefault(false)
}

