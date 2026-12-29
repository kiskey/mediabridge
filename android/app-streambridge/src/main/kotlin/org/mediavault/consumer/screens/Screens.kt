package org.mediavault.consumer.screens

import android.Manifest
import android.app.Activity
import android.os.Build
import android.view.WindowManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.ServeService
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*
import java.security.SecureRandom
import java.util.Base64

/**
 * SB-S8 Connect Stremio, SB-S9 Cache & storage, SB-S10 Diagnostics (incl. §R
 * budgets table, B-23) and SB-S11 Settings tree with Advanced toggle and
 * per-key validated Section E editors (C6, B-15, B-25).
 */
@Composable
fun StremioScreen(core: SbAndroidCore) {
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    var status by remember { mutableStateOf<JSONObject?>(null) }
    var testLine by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var busy by remember { mutableStateOf(false) }

    fun startServerNow() {
        busy = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val s = JSONObject(ffi { core.serveStart(0L) })
                ServeService.start(ctx)
                withContext(Dispatchers.Main) { status = s; busy = false }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e }
            }
        }
    }

    // X2 / B-25: lazy POST_NOTIFICATIONS request at first server start; degrade gracefully if denied
    val notifPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { _ ->
        startServerNow()
    }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val st = JSONObject(ffi { core.serveStatus() })
            withContext(Dispatchers.Main) { status = st }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }
    LaunchedEffect(Unit) { refresh() }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Connect Stremio", style = MaterialTheme.typography.headlineSmall)
        status?.let { st ->
            val running = st.optBoolean("running")
            val stremioUrl = st.optString("stremio_url")
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            if (running) "Local add-on server is running." else "Local add-on server is stopped.",
                            style = MaterialTheme.typography.bodyLarge,
                            modifier = Modifier.weight(1f),
                        )
                        StatusChip(
                            if (running) "running" else "stopped",
                            if (running) MvColors.StatusOk else MvColors.StatusNeutral,
                        )
                    }
                    Text(stremioUrl, style = MaterialTheme.typography.bodySmall)
                    Text(
                        "bind ${st.optString("bind", "127.0.0.1")}:${st.optInt("port", 9750)} • LAN ${if (st.optBoolean("lan")) "on (token required)" else "off"}",
                        style = MaterialTheme.typography.labelSmall,
                    )
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !busy,
                    onClick = {
                        if (running) {
                            busy = true
                            error = null
                            scope.launch(Dispatchers.IO) {
                                try {
                                    ffi { core.serveStop() }
                                    ServeService.stop(ctx)
                                    val updated = JSONObject(ffi { core.serveStatus() })
                                    withContext(Dispatchers.Main) { status = updated; busy = false }
                                } catch (e: MvException) {
                                    withContext(Dispatchers.Main) { busy = false; error = e }
                                }
                            }
                        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                            !ServeService.canPostNotifications(ctx)
                        ) {
                            notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
                        } else {
                            startServerNow()
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("stremio_toggle_server_button"),
                ) {
                    Text(if (running) "Stop server" else "Start server")
                }
                OutlinedButton(
                    onClick = {
                        copyToClipboard(ctx, "Stremio URL", stremioUrl)
                        testLine = "URL copied"
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("stremio_copy_url_button"),
                ) {
                    Text("Copy URL")
                }
                OutlinedButton(
                    enabled = running && !busy,
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.stremioTest() }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    testLine = "stremio test: all endpoints OK"
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    testLine = e.detail.take(120)
                                    error = e
                                }
                            }
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("stremio_run_test_button"),
                ) {
                    Text("Run test")
                }
            }
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            testLine?.let { InfoBanner(it, BannerTone.Ok) }
            Text(
                "Open Stremio → Add-ons → Install from URL, and paste the address above.",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null; refresh() }) }
    }
}

@Composable
fun CacheScreen(core: SbAndroidCore) {
    val scope = rememberCoroutineScope()
    var status by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var line by remember { mutableStateOf<String?>(null) }
    var confirmClear by remember { mutableStateOf(false) }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val st = JSONObject(ffi { core.cacheStatus() })
            withContext(Dispatchers.Main) { status = st }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }
    LaunchedEffect(Unit) { refresh() }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Cache & storage", style = MaterialTheme.typography.headlineSmall)
        status?.let { st ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(
                        "Disk cache: ${formatBytes(st.optLong("disk_used_bytes"))} of ${formatBytes(st.optLong("disk_quota_bytes"))}",
                        style = MaterialTheme.typography.bodyLarge,
                    )
                    Text(
                        "Encrypted at rest: ${st.optBoolean("disk_enabled")}",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Text(
                        "Catalog entries: ${st.optLong("catalog_entries")}",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !busy,
                    onClick = { confirmClear = true },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("cache_clear_button"),
                ) {
                    Text("Clear cache")
                }
                OutlinedButton(
                    enabled = !busy,
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.cacheReindex() }
                                withContext(Dispatchers.Main) {
                                    line = "FTS index rebuilt"
                                    busy = false
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("cache_reindex_button"),
                ) {
                    Text("Rebuild search index")
                }
            }
            Text(
                "Cache limits live in Settings → Advanced (config editor). Changes apply on the next engine build / server restart.",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        line?.let { InfoBanner(it, BannerTone.Ok) }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null; refresh() }) }
    }

    if (confirmClear) {
        ConfirmDialog(
            title = "Clear cache?",
            body = "Catalog tables, active in-memory engine caches, and the encrypted disk cache are wiped (the disk key survives).",
            confirmText = "Clear",
            onConfirm = {
                confirmClear = false
                busy = true
                error = null
                scope.launch(Dispatchers.IO) {
                    try {
                        ffi { core.cacheClear() }
                        refresh()
                        withContext(Dispatchers.Main) { line = "Cache cleared"; busy = false }
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { busy = false; error = e }
                    }
                }
            },
            onDismiss = { confirmClear = false },
        )
    }
}

@Composable
fun DiagnosticsScreen(core: SbAndroidCore) {
    val scope = rememberCoroutineScope()
    var doctor by remember { mutableStateOf<JSONObject?>(null) }
    var telemetry by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }

    fun refresh() = scope.launch(Dispatchers.IO) {
        withContext(Dispatchers.Main) { busy = true; error = null }
        try {
            val d = JSONObject(ffi { core.doctor() })
            val t = JSONObject(ffi { core.telemetry() })
            withContext(Dispatchers.Main) { doctor = d; telemetry = t; busy = false }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { busy = false; error = e }
        }
    }
    LaunchedEffect(Unit) { refresh() }

    LazyColumn(
        Modifier.fillMaxSize().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        item(key = "diag_header") {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    "Diagnostics",
                    style = MaterialTheme.typography.headlineSmall,
                    modifier = Modifier.weight(1f),
                )
                OutlinedButton(
                    enabled = !busy,
                    onClick = { refresh() },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("diag_refresh_button"),
                ) {
                    Text(if (busy) "Running…" else "Run again")
                }
            }
        }
        error?.let { err ->
            item(key = "diag_error") {
                ErrorCard(err.headline, err.detail, err.retriable, onRetry = { refresh() })
            }
        }
        doctor?.let { d ->
            item(key = "doctor_title") {
                Text("Doctor", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(top = 8.dp))
            }
            val checks = d.optJSONArray("checks")
            if (checks != null) {
                items(count = checks.length(), key = { i -> "chk_${i}_${checks.getJSONObject(i).optString("name")}" }) { i ->
                    val c = checks.getJSONObject(i)
                    ListRow(
                        title = c.optString("name"),
                        subtitle = c.optString("detail"),
                        chip = if (c.optBoolean("ok")) "ok" else "FAIL",
                        chipColor = if (c.optBoolean("ok")) MvColors.StatusOk else MvColors.StatusFail,
                    )
                    HorizontalDivider()
                }
            }

            // B-23: §R rule-3 budgets table
            val budgets = d.optJSONArray("budgets")
            if (budgets != null && budgets.length() > 0) {
                item(key = "budgets_title") {
                    Text(
                        "Budgets (§R rule 3)",
                        style = MaterialTheme.typography.titleMedium,
                        modifier = Modifier.padding(top = 12.dp),
                    )
                }
                items(count = budgets.length(), key = { i ->
                    val b = budgets.getJSONObject(i)
                    "bgt_${i}_${b.optString("label").ifBlank { b.optString("name") }}"
                }) { i ->
                    val b = budgets.getJSONObject(i)
                    val title = b.optString("label").ifBlank { b.optString("name") }
                    val subtitle = b.optString("value").ifBlank {
                        val measured = b.optString("measured", "—")
                        val limit = b.optString("limit").ifBlank { b.optString("budget", "—") }
                        "measured $measured • budget $limit"
                    }
                    val hasStatus = b.has("status") || b.has("ok")
                    val statusLabel = if (hasStatus) {
                        val ok = b.optBoolean("ok", true)
                        b.optString("status").ifBlank { if (ok) "ok" else "OVER" }
                    } else {
                        null
                    }
                    ListRow(
                        title = title,
                        subtitle = subtitle,
                        chip = statusLabel,
                        chipColor = when (statusLabel?.lowercase()) {
                            "ok", "pass" -> MvColors.StatusOk
                            "warn", "near" -> MvColors.StatusWarn
                            "n/a", "unmeasured", null -> MvColors.StatusNeutral
                            else -> if (b.optBoolean("ok", true)) MvColors.StatusOk else MvColors.StatusFail
                        },
                    )
                    HorizontalDivider()
                }
            }
        }
        telemetry?.let { t ->
            item(key = "telemetry_section") {
                Card(Modifier.fillMaxWidth().padding(top = 12.dp)) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text("Playback telemetry (§T)", style = MaterialTheme.typography.titleMedium)
                        Text("Engines alive: ${t.optLong("engines_alive")}", style = MaterialTheme.typography.bodyMedium)
                        Text(
                            "Cache hits — mem ${t.optLong("mem_hits")}, disk ${t.optLong("disk_hits")}",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            "Network fetches: ${t.optLong("network_fetches")} (coalesced ${t.optLong("coalesced_fetches")})",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            "Bytes downloaded ${formatBytes(t.optLong("bytes_downloaded"))}, served ${formatBytes(t.optLong("bytes_served"))}",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            "Prefetch started ${t.optLong("prefetch_started")}, aborted ${t.optLong("prefetch_aborted")}",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        val ttfb50 = t.optLong("ttfb_p50_ms", -1)
                        if (ttfb50 >= 0) {
                            Text("TTFB p50: $ttfb50 ms", style = MaterialTheme.typography.bodyMedium)
                        }
                        val seek50 = t.optLong("seek_p50_ms", -1)
                        Text(
                            if (seek50 >= 0) {
                                "Seek latency p50/p95/p99: $seek50/${t.optLong("seek_p95_ms", 0)}/${t.optLong("seek_p99_ms", 0)} ms"
                            } else {
                                "Seek latency: no samples yet"
                            },
                            style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                }
            }
        }
    }
}

@Composable
fun SettingsScreen(
    core: SbAndroidCore,
    onTelegram: () -> Unit,
    onImport: () -> Unit,
    onStremio: () -> Unit,
    onCache: () -> Unit,
    onDoctor: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var config by remember { mutableStateOf("") }
    var advancedMode by remember { mutableStateOf(false) }
    var editingRaw by remember { mutableStateOf(false) }
    var editingServerKeys by remember { mutableStateOf(false) }
    var draft by remember { mutableStateOf("") }
    var error by remember { mutableStateOf<MvException?>(null) }
    var savedLine by remember { mutableStateOf<String?>(null) }

    // Per-key Section E editors (C6, V1/V2)
    var partBytes by remember { mutableStateOf("524288") }
    var workers by remember { mutableStateOf("4") }
    var port by remember { mutableStateOf("9750") }
    var advertiseHost by remember { mutableStateOf("127.0.0.1") }
    var lanEnabled by remember { mutableStateOf(false) }
    var lanToken by remember { mutableStateOf("") }

    // S2 / B-15: block screenshots while viewing/editing lan_token
    DisposableEffect(context, editingServerKeys) {
        val window = (context as? Activity)?.window
        if (editingServerKeys) {
            window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        onDispose {
            if (editingServerKeys) {
                window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
        }
    }

    fun hydrateFieldsFromToml(toml: String) {
        partBytes = readTomlScalar(toml, "part_bytes") ?: partBytes
        workers = readTomlScalar(toml, "workers") ?: workers
        port = readTomlScalar(toml, "port") ?: port
        advertiseHost = readTomlString(toml, "advertise_host") ?: advertiseHost
        lanEnabled = readTomlScalar(toml, "lan")?.toBooleanStrictOrNull() ?: lanEnabled
        lanToken = readTomlString(toml, "lan_token") ?: lanToken
    }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching { ffi { core.configGet() } }.onSuccess { toml ->
                withContext(Dispatchers.Main) {
                    config = toml
                    draft = toml
                    hydrateFieldsFromToml(toml)
                }
            }
        }
    }

    fun saveToml(updated: String, closeRaw: Boolean = false, closeKeys: Boolean = false) {
        error = null
        savedLine = null
        scope.launch(Dispatchers.IO) {
            try {
                ffi { core.configSave(updated) }
                withContext(Dispatchers.Main) {
                    config = updated
                    draft = updated
                    hydrateFieldsFromToml(updated)
                    savedLine = "Configuration saved and validated."
                    if (closeRaw) editingRaw = false
                    if (closeKeys) editingServerKeys = false
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { error = e }
            }
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .imePadding()
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text("Settings", style = MaterialTheme.typography.headlineSmall)
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
        savedLine?.let { InfoBanner(it, BannerTone.Ok) }

        ListRow("Telegram", "Session, sign in/out", null, onClick = onTelegram)
        HorizontalDivider()
        ListRow("Publishers", "Manage and discover publishers", null, onClick = onImport)
        HorizontalDivider()
        ListRow("Local server & Stremio", "Port, LAN (token required), connect", null, onClick = onStremio)
        HorizontalDivider()
        ListRow("Cache & storage", "Status, clear, reindex", null, onClick = onCache)
        HorizontalDivider()
        ListRow("Diagnostics", "Doctor, budgets, playback telemetry", null, onClick = onDoctor)
        HorizontalDivider()

        Spacer(Modifier.height(8.dp))
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("Advanced mode", style = MaterialTheme.typography.bodyLarge)
                Text("Engine keys, LAN token, and config.toml editor", style = MaterialTheme.typography.bodySmall)
            }
            Switch(
                checked = advancedMode,
                onCheckedChange = {
                    advancedMode = it
                    if (!it) {
                        editingRaw = false
                        editingServerKeys = false
                    }
                },
                modifier = Modifier.testTag("sb_advanced_mode_switch"),
            )
        }

        if (advancedMode) {
            Spacer(Modifier.height(8.dp))
            OutlinedButton(
                onClick = { editingServerKeys = !editingServerKeys },
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_edit_keys_button"),
            ) {
                Text(if (editingServerKeys) "Hide validated engine settings" else "Edit network & engine settings")
            }

            if (editingServerKeys) {
                Card(Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text("part_bytes (262144 or 524288)", style = MaterialTheme.typography.labelMedium)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilterChip(
                                selected = partBytes == "262144",
                                onClick = { partBytes = "262144" },
                                label = { Text("256 KiB") },
                                modifier = Modifier.heightIn(min = 48.dp),
                            )
                            FilterChip(
                                selected = partBytes == "524288",
                                onClick = { partBytes = "524288" },
                                label = { Text("512 KiB") },
                                modifier = Modifier.heightIn(min = 48.dp),
                            )
                        }
                        OutlinedTextField(
                            value = workers,
                            onValueChange = { workers = it.filter { ch -> ch.isDigit() } },
                            label = { Text("workers (1..8)") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth().testTag("sb_cfg_workers"),
                        )
                        OutlinedTextField(
                            value = port,
                            onValueChange = { port = it.filter { ch -> ch.isDigit() } },
                            label = { Text("port (1..65535)") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth().testTag("sb_cfg_port"),
                        )
                        OutlinedTextField(
                            value = advertiseHost,
                            onValueChange = { advertiseHost = it },
                            label = { Text("advertise_host") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth().testTag("sb_cfg_advertise_host"),
                        )
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text("Enable LAN access", modifier = Modifier.weight(1f))
                            Switch(
                                checked = lanEnabled,
                                onCheckedChange = { lanEnabled = it },
                                modifier = Modifier.testTag("sb_cfg_lan_switch"),
                            )
                        }
                        OutlinedTextField(
                            value = lanToken,
                            onValueChange = { lanToken = it },
                            label = { Text("lan_token (required if LAN enabled)") },
                            singleLine = true,
                            visualTransformation = PasswordVisualTransformation(),
                            modifier = Modifier.fillMaxWidth().testTag("sb_cfg_lan_token"),
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(
                                onClick = {
                                    val raw = ByteArray(24)
                                    SecureRandom().nextBytes(raw)
                                    lanToken = Base64.getUrlEncoder().withoutPadding().encodeToString(raw)
                                },
                                modifier = Modifier.heightIn(min = 48.dp).testTag("sb_cfg_gen_token"),
                            ) {
                                Text("Generate token")
                            }
                            Button(
                                onClick = {
                                    val w = workers.toIntOrNull()?.coerceIn(1, 8) ?: 4
                                    val p = port.toIntOrNull()?.coerceIn(1, 65535) ?: 9750
                                    if (lanEnabled && lanToken.isBlank()) {
                                        error = MvException(
                                            """{"domain":"config","code":"LAN_TOKEN_REQUIRED","kind":"invalid","detail":"LAN access requires a non-empty lan_token.","retriable":false}"""
                                        )
                                        return@Button
                                    }
                                    var updated = config
                                    updated = upsertTomlScalar(updated, "part_bytes", partBytes)
                                    updated = upsertTomlScalar(updated, "workers", w.toString())
                                    updated = upsertTomlScalar(updated, "port", p.toString())
                                    updated = upsertTomlString(updated, "advertise_host", advertiseHost.trim())
                                    updated = upsertTomlScalar(updated, "lan", lanEnabled.toString())
                                    if (lanToken.isNotBlank()) {
                                        updated = upsertTomlString(updated, "lan_token", lanToken.trim())
                                    }
                                    saveToml(updated, closeKeys = true)
                                },
                                modifier = Modifier.heightIn(min = 48.dp).testTag("sb_cfg_save_keys"),
                            ) {
                                Text("Save settings")
                            }
                        }
                    }
                }
            }

            if (!editingRaw) {
                TextButton(
                    onClick = { editingRaw = true; draft = config },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_edit_raw_toml"),
                ) {
                    Text("Edit raw config.toml")
                }
            } else {
                OutlinedTextField(
                    value = draft,
                    onValueChange = { draft = it },
                    modifier = Modifier.fillMaxWidth().height(320.dp).testTag("sb_raw_toml_input"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = { saveToml(draft, closeRaw = true) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_raw_toml_save"),
                    ) {
                        Text("Validate and save")
                    }
                    TextButton(
                        onClick = { editingRaw = false; draft = config },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) {
                        Text("Cancel")
                    }
                }
                Text(
                    "Enabling LAN requires a token (engine validate). part_bytes is limited to 262144/524288 — 1 MiB is forbidden by the engine.",
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
    }
}

private fun readTomlScalar(toml: String, key: String): String? {
    val re = Regex("""(?m)^\s*${Regex.escape(key)}\s*=\s*([^#\r\n]+)""")
    return re.find(toml)?.groupValues?.get(1)?.trim()?.trim('"')
}

private fun readTomlString(toml: String, key: String): String? {
    val re = Regex("""(?m)^\s*${Regex.escape(key)}\s*=\s*"([^"]*)"""")
    return re.find(toml)?.groupValues?.get(1)
}

private fun upsertTomlScalar(toml: String, key: String, value: String): String {
    val re = Regex("""(?m)^(\s*${Regex.escape(key)}\s*=\s*)([^#\r\n]+)""")
    return if (re.containsMatchIn(toml)) {
        re.replace(toml) { "${it.groupValues[1]}$value" }
    } else {
        toml.trimEnd() + "\n$key = $value\n"
    }
}

private fun upsertTomlString(toml: String, key: String, value: String): String {
    val escaped = value.replace("\\", "\\\\").replace("\"", "\\\"")
    val re = Regex("""(?m)^(\s*${Regex.escape(key)}\s*=\s*)"[^"]*"""")
    return if (re.containsMatchIn(toml)) {
        re.replace(toml) { """${it.groupValues[1]}"$escaped"""" }
    } else {
        toml.trimEnd() + "\n$key = \"$escaped\"\n"
    }
}
