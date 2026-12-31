package org.mediavault.consumer.screens

import android.Manifest
import android.app.Activity
import android.os.Build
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
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.ServeCoordinator
import org.mediavault.consumer.ServeService
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

/**
 * SB-S8 Connect Stremio, SB-S9 Cache & storage, SB-S10 Diagnostics (tri-state checks +
 * §R budgets + §T playback telemetry), and SB-S11 Settings (persisted simple/advanced gate,
 * typed editors in SbSettingsCards.kt, secret-redacted raw config.toml).
 */
@Composable
fun StremioScreen(core: SbAndroidCore) {
    val scope = rememberCoroutineScope()
    val ctx = LocalContext.current
    val runtimeState by ServeCoordinator.state.collectAsStateWithLifecycle()
    var status by remember { mutableStateOf<JSONObject?>(null) }
    var testLine by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var busy by remember { mutableStateOf(false) }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val st = JSONObject(ffi { core.serveStatus() })
            withContext(Dispatchers.Main) { status = st }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    fun startServerNow() {
        busy = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                ServeService.ensureServerRunning(ctx, core)
                val s = JSONObject(ffi { core.serveStatus() })
                withContext(Dispatchers.Main) { status = s; busy = false }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e }
            }
        }
    }

    val notifPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { _ ->
        startServerNow()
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
        runtimeState.error?.let { srvErr ->
            InfoBanner(srvErr, BannerTone.Error)
        }
        status?.let { st ->
            val running = st.optBoolean("running") || runtimeState.running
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
                    Text(stremioUrl, style = tabularBodySmall())
                    Text(
                        "bind ${st.optString("bind", "127.0.0.1")}:${st.optInt("port", 9750)} • LAN ${if (st.optBoolean("lan")) "on (token required)" else "off"}",
                        style = tabularLabelSmall(),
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
                        testLine = "Add-on URL copied"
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
                                    testLine = "Stremio self-test passed: manifest & stream endpoints OK"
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
            if (busy || runtimeState.starting) LinearProgressIndicator(Modifier.fillMaxWidth())
            testLine?.let { InfoBanner(it, BannerTone.Ok) }
            Text(
                "Open Stremio -> Add-ons -> Install from URL, and paste the address above.",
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
                        style = tabularBodySmall(),
                    )
                    Text(
                        "Encrypted at rest: ${st.optBoolean("disk_enabled")}",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Text(
                        "Catalog entries: ${st.optLong("catalog_entries")}",
                        style = tabularBodySmall(),
                    )
                }
            }
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !busy,
                    onClick = { confirmClear = true },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("cache_clear_button"),
                ) {
                    Text("Clear downloaded catalog & playback cache")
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
                                    line = "Full-text search index rebuilt."
                                    busy = false
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("cache_reindex_button"),
                ) {
                    Text("Rebuild search index")
                }
            }
            Text(
                "Clearing removes synced catalog tables, FTS search entries, and cached media chunks (your Telegram session and publisher trust keys remain intact).",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        line?.let { InfoBanner(it, BannerTone.Ok) }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null; refresh() }) }
    }

    if (confirmClear) {
        ConfirmDialog(
            title = "Clear downloaded catalog & playback cache?",
            body = "Removes synced titles, FTS search index, active playback engines, and cached disk chunks. Run Check for updates afterward to restore your catalog.",
            confirmText = "Clear all",
            onConfirm = {
                confirmClear = false
                busy = true
                error = null
                scope.launch(Dispatchers.IO) {
                    try {
                        ffi { core.cacheClear() }
                        refresh()
                        withContext(Dispatchers.Main) {
                            line = "Catalog and playback cache cleared. Run Check for updates to resync."
                            busy = false
                        }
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
    val context = LocalContext.current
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
                Row(
                    Modifier.fillMaxWidth().padding(top = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text("Doctor", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                    TextButton(
                        onClick = {
                            val report = buildString {
                                appendLine("StreamBridge Diagnostics Bundle")
                                val arr = d.optJSONArray("checks")
                                if (arr != null) {
                                    for (i in 0 until arr.length()) {
                                        val c = arr.getJSONObject(i)
                                        val cls = DoctorClassifier.classify(
                                            c.optString("name"),
                                            c.optBoolean("ok"),
                                            c.optString("detail"),
                                        )
                                        appendLine("[${cls.label}] ${c.optString("name")}: ${c.optString("detail")}")
                                    }
                                }
                                telemetry?.let { t ->
                                    appendLine("Engines alive: ${t.optLong("engines_alive")}")
                                    appendLine("Bytes: ${t.optLong("bytes_downloaded")} downloaded / ${t.optLong("bytes_served")} served")
                                    appendLine("Network fetches: ${t.optLong("network_fetches")} (coalesced: ${t.optLong("coalesced_fetches")})")
                                    appendLine("Cache hits: ${t.optLong("mem_hits")} mem / ${t.optLong("disk_hits")} disk")
                                    appendLine("Prefetch: ${t.optLong("prefetch_started")} started / ${t.optLong("prefetch_aborted")} aborted")
                                    appendLine("Seek p50: ${t.optLong("seek_p50_ms", -1)} ms")
                                    appendLine("TTFB p50: ${t.optLong("ttfb_p50_ms", -1)} ms")
                                    // 30.10: HTTP + cooldown — the blind spots that hid the 30.9 stall
                                    appendLine("HTTP: ${t.optLong("http_requests")} req, ${t.optLong("http_status_2xx")}x2xx, ${t.optLong("http_status_4xx")}x4xx, ${t.optLong("http_status_5xx")}x5xx, ${t.optLong("http_body_errors")} body errors, ${t.optLong("http_session_miss")} session miss")
                                    appendLine("Telegram read cooldown remaining: ${t.optLong("telegram_cooldown_ms")} ms")
                                }
                            }
                            copyToClipboard(context, "Diagnostics report", report, allowSensitive = false)
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("diag_copy_bundle_button"),
                    ) {
                        Text("Copy report")
                    }
                }
            }
            val checks = d.optJSONArray("checks")
            if (checks != null) {
                items(count = checks.length(), key = { i -> "chk_${i}_${checks.getJSONObject(i).optString("name")}" }) { i ->
                    val c = checks.getJSONObject(i)
                    val name = c.optString("name")
                    val detail = c.optString("detail")
                    val sev = DoctorClassifier.classify(name, c.optBoolean("ok"), detail)
                    ListRow(
                        title = name,
                        subtitle = detail,
                        chip = sev.label,
                        chipColor = when (sev) {
                            CheckSeverity.PASS -> MvColors.StatusOk
                            CheckSeverity.NEEDS_SETUP -> MvColors.StatusWarn
                            CheckSeverity.FAIL -> MvColors.StatusFail
                        },
                    )
                    HorizontalDivider()
                }
            }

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
                        Text("Engines alive: ${t.optLong("engines_alive")}", style = tabularBodySmall())
                        Text(
                            "Cache hits — mem ${t.optLong("mem_hits")}, disk ${t.optLong("disk_hits")}",
                            style = tabularBodySmall(),
                        )
                        Text(
                            "Network fetches: ${t.optLong("network_fetches")} (coalesced ${t.optLong("coalesced_fetches")})",
                            style = tabularBodySmall(),
                        )
                        Text(
                            "Bytes downloaded ${formatBytes(t.optLong("bytes_downloaded"))}, served ${formatBytes(t.optLong("bytes_served"))}",
                            style = tabularBodySmall(),
                        )
                        Text(
                            "Prefetch started ${t.optLong("prefetch_started")}, aborted ${t.optLong("prefetch_aborted")}",
                            style = tabularBodySmall(),
                        )
                        val ttfb50 = t.optLong("ttfb_p50_ms", -1)
                        if (ttfb50 >= 0) {
                            Text("TTFB p50: $ttfb50 ms", style = tabularBodySmall())
                        }
                        val seek50 = t.optLong("seek_p50_ms", -1)
                        Text(
                            if (seek50 >= 0) {
                                "Seek latency p50/p95/p99: $seek50/${t.optLong("seek_p95_ms", 0)}/${t.optLong("seek_p99_ms", 0)} ms"
                            } else {
                                "Seek latency: no samples yet"
                            },
                            style = tabularBodySmall(),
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
    onNostrDirectory: () -> Unit,
    onDoctor: () -> Unit,
) {
    // Review 3.0 §4.1: concise status summaries on the Settings root.
    var homeSnapshot by remember { mutableStateOf<org.mediavault.core.SbHomeSnapshot?>(null) }
    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching { ffi { core.homeSnapshot() } }.onSuccess { snap ->
                withContext(Dispatchers.Main) { homeSnapshot = snap }
            }
        }
    }
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("sb_ui", Activity.MODE_PRIVATE) }
    val scope = rememberCoroutineScope()

    // Follow-up2 audit §4 P1.1/P1.5: the typed path is driven by the SAFE
    // SettingsSnapshot (revision + non-secret values). Raw config.toml is
    // fetched ONLY when the user explicitly opens the expert raw editor.
    var snapshot by remember { mutableStateOf<org.mediavault.shared.SettingsSnapshot?>(null) }
    var config by remember { mutableStateOf("") }
    var advancedMode by remember { mutableStateOf(prefs.getBoolean("advanced_mode", false)) }
    var editingRaw by remember { mutableStateOf(false) }
    var editingTyped by remember { mutableStateOf(false) }
    var revealSensitive by remember { mutableStateOf(false) }
    var confirmReveal by remember { mutableStateOf(false) }
    var draft by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var savedLine by remember { mutableStateOf<String?>(null) }

    WindowSecureEffect(enabled = editingTyped || editingRaw || revealSensitive)

    fun loadRawIfPossible() {
        if (config.isNotBlank()) return
        scope.launch(Dispatchers.IO) {
            runCatching { ffi { core.configGet() } }.onSuccess { toml ->
                withContext(Dispatchers.Main) {
                    config = toml
                    draft = if (revealSensitive) toml else ConfigSecretCodec.redactTomlForDisplay(toml)
                }
            }
        }
    }

    fun loadSnapshot() {
        scope.launch(Dispatchers.IO) {
            runCatching { ffi { core.settingsSnapshot() } }.onSuccess { snap ->
                withContext(Dispatchers.Main) { snapshot = snap }
            }
        }
    }

    LaunchedEffect(Unit) { loadSnapshot() }

    fun applySnapshot(updated: org.mediavault.shared.SettingsSnapshot) {
        snapshot = updated
        if (editingRaw) {
            scope.launch(Dispatchers.IO) {
                runCatching { ffi { core.configGet() } }.onSuccess { toml ->
                    withContext(Dispatchers.Main) {
                        config = toml
                        draft = if (revealSensitive) toml else ConfigSecretCodec.redactTomlForDisplay(toml)
                    }
                }
            }
        }
    }

    /**
     * Follow-up2 audit §4 P1.1/P1.3/P1.4: ONE logical save — revision echo
     * + optional secret applied atomically in Rust (no partial saves, no
     * separate multi-step FFI writes).
     */
    fun savePatch(patch: JSONObject, lanToken: String?) {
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
                        "lan_token".takeIf { lanToken != null },
                        lanToken,
                    )
                }
                withContext(Dispatchers.Main) {
                    busy = false
                    applySnapshot(updated)
                    savedLine = "Configuration validated and saved (typed settings patch)."
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) {
                    busy = false
                    error = e
                    // Stale revision → reload so the next save targets current state.
                    loadSnapshot()
                }
            }
        }
    }

    /** §4 P1.4: explicit Remove-saved-token action with confirmation. */
    fun removeLanToken() {
        val snap = snapshot ?: return
        busy = true
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val patch = JSONObject()
                val updated = ffi {
                    core.settingsUpdateWithSecrets(patch, snap.revision, "lan_token", "")
                }
                withContext(Dispatchers.Main) {
                    busy = false
                    applySnapshot(updated)
                    savedLine = "LAN token removed."
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e; loadSnapshot() }
            }
        }
    }

    fun saveToml(updatedRaw: String, closeRaw: Boolean = false, closeTyped: Boolean = false) {
        busy = true
        error = null
        savedLine = null
        scope.launch(Dispatchers.IO) {
            try {
                ffi { core.configSave(updatedRaw) }
                withContext(Dispatchers.Main) {
                    busy = false
                    config = updatedRaw
                    draft = if (revealSensitive) updatedRaw else ConfigSecretCodec.redactTomlForDisplay(updatedRaw)
                    savedLine = "Configuration saved and validated."
                    if (closeRaw) editingRaw = false
                    if (closeTyped) editingTyped = false
                }
            } catch (e: MvException) {
                withContext(Dispatchers.Main) { busy = false; error = e }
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

        ListRow(
            "Telegram",
            "Session, sign in/out, replace or remove API credentials",
            null,
            onClick = onTelegram,
        )
        HorizontalDivider()
        ListRow(
            "Publisher sources",
            homeSnapshot?.let { "${it.publisherCount} imported • ${it.trustedPublishers} trusted" }
                ?: "Manage, import and discover publishers",
            null,
            onClick = onImport,
        )
        HorizontalDivider()
        ListRow(
            "Discovery",
            homeSnapshot?.let { "${it.catalogTitles} catalog titles synced" }
                ?: "Directory & Nostr source order, accepted publishers",
            null,
            onClick = onNostrDirectory,
        )
        HorizontalDivider()
        ListRow(
            "Connect Stremio",
            homeSnapshot?.let {
                if (it.serveRunning) "Server running — ${it.stremioUrl}" else "Local add-on server stopped"
            } ?: "Local add-on server status & URL",
            null,
            onClick = onStremio,
        )
        HorizontalDivider()

        Spacer(Modifier.height(8.dp))
        Row(
            Modifier.fillMaxWidth().heightIn(min = 48.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("Advanced mode", style = MaterialTheme.typography.bodyLarge)
                Text("Cache, diagnostics, playback/network tuning, and config.toml", style = MaterialTheme.typography.bodySmall)
            }
            Switch(
                checked = advancedMode,
                onCheckedChange = { enabled ->
                    advancedMode = enabled
                    prefs.edit().putBoolean("advanced_mode", enabled).apply()
                    if (!enabled) {
                        editingRaw = false
                        editingTyped = false
                        revealSensitive = false
                    }
                },
                modifier = Modifier.testTag("sb_advanced_mode_switch"),
            )
        }

        if (advancedMode) {
            HorizontalDivider()
            ListRow("Cache & storage", "Disk quota, clear catalog, rebuild FTS", null, onClick = onCache)
            HorizontalDivider()
            ListRow("Diagnostics", "Doctor, §R budgets, §T playback telemetry", null, onClick = onDoctor)
            HorizontalDivider()

            Spacer(Modifier.height(8.dp))
            OutlinedButton(
                onClick = { editingTyped = !editingTyped },
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_edit_keys_button"),
            ) {
                Text(if (editingTyped) "Hide engine & network settings" else "Edit network & engine settings")
            }

            if (editingTyped && snapshot != null) {
                val snap = snapshot!!
                val lanConfigured = run {
                    val tok = snap.values.optJSONObject("network")?.opt("lan_token")
                    tok != null && tok != org.json.JSONObject.NULL && tok.toString() != "false"
                }
                SbTypedSettingsEditor(
                    values = snap.values,
                    revision = snap.revision,
                    lanTokenConfigured = lanConfigured,
                    busy = busy,
                    onError = { error = it },
                    onCommit = { patch, revision, lanToken ->
                        if (lanToken != null) {
                            savePatch(patch, lanToken)
                        } else {
                            savePatch(patch, null)
                        }
                    },
                    onRemoveLanToken = { removeLanToken() },
                )
            }

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(
                    onClick = {
                        editingRaw = !editingRaw
                        // §4 P1.5: raw config crosses into Kotlin ONLY here.
                        if (editingRaw) loadRawIfPossible()
                        draft = if (revealSensitive) config else ConfigSecretCodec.redactTomlForDisplay(config)
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_edit_raw_toml"),
                ) {
                    Text(if (editingRaw) "Hide raw config.toml" else "Edit raw config.toml")
                }
                if (editingTyped || editingRaw) {
                    TextButton(
                        onClick = {
                            if (revealSensitive) {
                                revealSensitive = false
                                draft = ConfigSecretCodec.redactTomlForDisplay(config)
                            } else {
                                confirmReveal = true
                            }
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_toggle_reveal_secrets"),
                    ) {
                        Text(if (revealSensitive) "Hide secrets" else "Reveal sensitive settings")
                    }
                }
            }

            if (editingRaw) {
                InfoBanner(
                    "Secrets shown as \"${ConfigSecretCodec.REDACTED_PLACEHOLDER}\" are preserved untouched unless you explicitly replace them. They are saved in app-private configuration and masked in this editor — this is redaction, not encryption at rest.",
                    BannerTone.Info,
                )
                OutlinedTextField(
                    value = draft,
                    onValueChange = { draft = it },
                    modifier = Modifier.fillMaxWidth().height(320.dp).testTag("sb_raw_toml_input"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        enabled = !busy,
                        onClick = {
                            val restored = ConfigSecretCodec.restoreRedactedSecrets(draft, config)
                            saveToml(restored, closeRaw = true)
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_raw_toml_save"),
                    ) {
                        Text("Validate and save")
                    }
                    TextButton(
                        onClick = { editingRaw = false },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) {
                        Text("Cancel")
                    }
                }
            }
        }
    }

    if (confirmReveal) {
        ConfirmDialog(
            title = "Reveal sensitive settings?",
            body = "Shows api_hash, lan_token, and other secrets on screen while screenshots are blocked.",
            confirmText = "Reveal",
            onConfirm = {
                confirmReveal = false
                revealSensitive = true
                draft = config
            },
            onDismiss = { confirmReveal = false },
        )
    }
}

/**
 * Review 3.0 §7.2: Nostr status/topology and Directory status/test surfaces for
 * StreamBridge (Settings → Discovery). Typed core DTOs — never raw TOML.
 */
@Composable
fun SbNostrDirectoryScreen(core: SbAndroidCore) {
    val scope = rememberCoroutineScope()
    var nostr by remember { mutableStateOf<JSONObject?>(null) }
    var directory by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }

    // ---- Follow-up2 30.3 / 30.4: relay topology selection (app vs user) ----
    var relayOpts by remember { mutableStateOf<org.mediavault.shared.NostrRelayOptions?>(null) }
    var relayMode by remember { mutableStateOf("app") }
    var relayEnabled by remember { mutableStateOf(true) }
    var includeRoots by remember { mutableStateOf(setOf<String>()) }
    var userRootsText by remember { mutableStateOf("") }
    var relayUiState by remember { mutableStateOf("loading") } // loading | loaded | failed | saving | saved
    var relayError by remember { mutableStateOf<String?>(null) }
    var relayMsg by remember { mutableStateOf<String?>(null) }
    val relayBusy = relayUiState == "saving"

    fun applyRelayOptions(o: org.mediavault.shared.NostrRelayOptions) {
        relayOpts = o
        relayMode = o.mode
        relayEnabled = o.enabled
        val part = partitionRelays(o.userRootRelays, o.appRootRelays)
        includeRoots = part.selectedAppRelays
        userRootsText = part.customRelays.joinToString("\n")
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

    fun saveRelays() {
        val roots = if (relayMode == "user") {
            mergeRelaySelections(includeRoots, userRootsText)
        } else {
            emptyList()
        }
        relayUiState = "saving"
        relayError = null
        error = null
        scope.launch(Dispatchers.IO) {
            try {
                val o = ffi { core.nostrRelayUpdate(relayMode, relayEnabled, roots, emptyList(), false) }
                withContext(Dispatchers.Main) {
                    applyRelayOptions(o)
                    relayUiState = "saved"
                    relayMsg = "Nostr relays saved (${o.mode}-provided topology). Applies to the next discovery operation."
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

    fun refresh() = scope.launch(Dispatchers.IO) {
        busy = true
        error = null
        try {
            val n = JSONObject(ffi { core.nostrStatusDetail() })
            val d = JSONObject(ffi { core.directoryStatus() })
            withContext(Dispatchers.Main) { nostr = n; directory = d; busy = false }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { busy = false; error = e }
        }
    }

    LaunchedEffect(Unit) { refresh(); loadRelayOptions() }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Discovery", style = MaterialTheme.typography.headlineSmall)
        relayMsg?.let { InfoBanner(it, BannerTone.Ok) }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { refresh() }) }

        nostr?.let { n ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("Nostr fabric", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                        StatusChip(
                            if (n.optBoolean("enabled")) "enabled" else "off",
                            if (n.optBoolean("enabled")) MvColors.StatusOk else MvColors.StatusNeutral,
                        )
                    }
                    val relays = n.optJSONArray("root_relays")
                    Text(
                        if (relays != null && relays.length() > 0) {
                            "Root relays: " + (0 until relays.length()).joinToString(", ") { relays.getString(it) }
                        } else {
                            "Root relays: default pool (§8.7.4)"
                        },
                        style = tabularBodySmall(),
                    )
                    val op = n.optString("trusted_operator")
                    Text(
                        if (op.isNotBlank()) "Trusted operator: ${op.take(16)}…${op.takeLast(8)}" else "Trusted operator: none (any signed shard accepted with a warning)",
                        style = tabularBodySmall(),
                    )
                }
            }
        }

        Card(Modifier.fillMaxWidth().testTag("sb_nostr_relay_card")) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Nostr relays", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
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
                            if (relayMode == "app") "Application-provided root relays"
                            else "User-provided root relays (validated & normalized by Rust)",
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                        Switch(
                            checked = relayEnabled,
                            enabled = !relayBusy,
                            onCheckedChange = { relayEnabled = it; if (relayUiState == "saved") relayUiState = "loaded" },
                            modifier = Modifier.testTag("sb_nostr_enabled_switch"),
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
                            "Uses the application's built-in root relays (${o.appRootRelays.joinToString(", ")}). " +
                                "Shard sets are fetched from the fabric shard index (${o.shardCount} shards) — " +
                                "pinned shard overrides remain available in the expert raw config.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    } else {
                        Text("Include root relays from the application list and/or add your own (one wss:// URL per line):", style = MaterialTheme.typography.bodySmall)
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
                            modifier = Modifier.fillMaxWidth().testTag("sb_nostr_user_roots"),
                        )
                    }
                    Text(
                        "Changes apply to the next discovery operation. URLs are strictly validated (wss://, ws:// loopback only, no duplicates).",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Button(
                        enabled = !relayBusy,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_nostr_save_relays"),
                        onClick = { saveRelays() },
                    ) { Text(if (relayBusy) "Saving…" else "Save relay topology") }
                }
            }
        }

        directory?.let { d ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("Directory source", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                        StatusChip(
                            if (d.optBoolean("enabled")) "enabled" else "off",
                            if (d.optBoolean("enabled")) MvColors.StatusOk else MvColors.StatusNeutral,
                        )
                    }
                    Text("Directory channel: ${d.optString("channel").ifBlank { "not set" }}", style = tabularBodySmall())
                    Text("Publishers seen: ${d.optLong("publishers_seen")}", style = tabularBodySmall())
                }
            }
        }

        Text(
            "Discovery refresh runs when you tap Check for updates in Discover. Source order, refresh interval and allowlist live in the typed engine settings (Advanced).",
            style = MaterialTheme.typography.bodySmall,
        )
    }
}
