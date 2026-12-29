package org.mediavault.publisher.screens

import android.app.Activity
import android.view.WindowManager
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
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.*

/**
 * MV-S4 Telegram sign-in: api credentials → phone → code → 2FA
 * (only when the engine reports PasswordRequired — acceptance A3).
 * Fixes B-8 (bare JSON string), B-15 (FLAG_SECURE), and adds upload-limits probe (A5).
 */
@Composable
fun TelegramSignInScreen(core: MvAndroidCore, onDone: () -> Unit) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var step by remember { mutableStateOf(0) } // 0 creds, 1 phone, 2 code, 3 password, 4 done
    var apiId by remember { mutableStateOf("") }
    var apiHash by remember { mutableStateOf("") }
    var phone by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var infoLine by remember { mutableStateOf<String?>(null) }
    var sessionFile by remember { mutableStateOf<String?>(null) }
    var limitsLine by remember { mutableStateOf<String?>(null) }

    // B-15: FLAG_SECURE on credential surface (api_hash / code / 2FA password)
    DisposableEffect(context) {
        val window = (context as? Activity)?.window
        window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose {
            window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
    }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching { JSONObject(core.tgStatus()) }.onSuccess { st ->
                withContext(Dispatchers.Main) {
                    sessionFile = st.optString("session_file").takeIf { it.isNotBlank() }
                    when {
                        st.optBoolean("authorized", false) -> {
                            step = 4
                            infoLine = "Signed in. Session active."
                        }
                        st.optBoolean("configured", false) -> step = 1
                    }
                }
            }
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Sign in to Telegram", style = MaterialTheme.typography.headlineSmall)
        val displayStep = (step + 1).coerceAtMost(3)
        Text(
            if (step == 4) "Connected" else "Step $displayStep of 3",
            style = MaterialTheme.typography.labelMedium,
        )
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
        infoLine?.let { InfoBanner(it, BannerTone.Ok) }
        limitsLine?.let { InfoBanner(it, BannerTone.Info) }

        when (step) {
            0 -> {
                Text(
                    "Create an app at my.telegram.org, then enter the api_id and api_hash here.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                OutlinedTextField(
                    apiId, { apiId = it },
                    label = { Text("api_id (number)") },
                    modifier = Modifier.fillMaxWidth().testTag("tg_api_id_input"),
                )
                OutlinedTextField(
                    apiHash, { apiHash = it },
                    label = { Text("api_hash") },
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("tg_api_hash_input"),
                )
                Button(
                    enabled = apiId.trim().toLongOrNull() != null && apiHash.isNotBlank() && !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_setup_continue"),
                    onClick = {
                        val parsedId = apiId.trim().toLongOrNull() ?: return@Button
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.tgSetup(parsedId, apiHash.trim()) }
                                withContext(Dispatchers.Main) { busy = false; step = 1 }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Continue") }
            }
            1 -> {
                OutlinedTextField(
                    phone, { phone = it },
                    label = { Text("Phone number (+…)") },
                    modifier = Modifier.fillMaxWidth().testTag("tg_phone_input"),
                )
                Button(
                    enabled = phone.isNotBlank() && !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_send_code"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.tgRequestCode(phone.trim()) }
                                withContext(Dispatchers.Main) { busy = false; step = 2 }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Send code") }
                TextButton(
                    onClick = { step = 0 },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text("Change api_id / api_hash") }
            }
            2 -> {
                OutlinedTextField(
                    code, { code = it },
                    label = { Text("Login code") },
                    modifier = Modifier.fillMaxWidth().testTag("tg_code_input"),
                )
                Button(
                    enabled = code.isNotBlank() && !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_submit_code"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                // B-8 fix: core.tgSignIn returns decoded "Authenticated" | "PasswordRequired"
                                val next = ffi { core.tgSignIn(code.trim()) }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    if (next.contains("PasswordRequired")) {
                                        step = 3
                                    } else {
                                        infoLine = "Signed in. Session saved."
                                        step = 4
                                    }
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Sign in") }
            }
            3 -> {
                OutlinedTextField(
                    password, { password = it },
                    label = { Text("Two-factor password") },
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("tg_2fa_input"),
                )
                Button(
                    enabled = password.isNotBlank() && !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_submit_2fa"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.tgCheckPassword(password) }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    infoLine = "Signed in. Session saved."
                                    step = 4
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Verify password") }
            }
            4 -> {
                sessionFile?.let {
                    Text("Session file: $it", style = MaterialTheme.typography.bodySmall)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = onDone,
                        modifier = Modifier.heightIn(min = 48.dp).testTag("tg_done_button"),
                    ) { Text("Done") }
                    OutlinedButton(
                        enabled = !busy,
                        modifier = Modifier.heightIn(min = 48.dp).testTag("tg_check_limits_button"),
                        onClick = {
                            busy = true
                            error = null
                            scope.launch(Dispatchers.IO) {
                                try {
                                    val lim = JSONObject(ffi { core.tgFetchLimits() })
                                    val maxBytes = lim.optLong("max_file_bytes")
                                    val maxParts = lim.optInt("max_file_parts")
                                    withContext(Dispatchers.Main) {
                                        busy = false
                                        limitsLine = "Upload limits: ${formatBytes(maxBytes)} max, $maxParts parts max"
                                    }
                                } catch (e: MvException) {
                                    withContext(Dispatchers.Main) { busy = false; error = e }
                                }
                            }
                        },
                    ) { Text("Check upload limits") }
                }
                TextButton(
                    onClick = {
                        scope.launch(Dispatchers.IO) {
                            runCatching { ffi { core.tgLogout() } }
                            withContext(Dispatchers.Main) {
                                infoLine = "Signed out."
                                limitsLine = null
                                step = 1
                            }
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_sign_out_button"),
                ) { Text("Sign out") }
            }
        }
    }
}

/**
 * MV-S5 Channels — the only place invite links appear in either app (R1).
 * Supports invite/public and by-id modes, channel policy editor (A6), and
 * registry update status line.
 */
@Composable
fun ChannelsScreen(core: MvAndroidCore) {
    val scope = rememberCoroutineScope()
    var channels by remember { mutableStateOf(listOf<JSONObject>()) }
    var showAdd by remember { mutableStateOf(false) }
    var showPolicy by remember { mutableStateOf(false) }
    var kind by remember { mutableStateOf("storage") }
    var useById by remember { mutableStateOf(false) }
    var reference by remember { mutableStateOf("") }
    var byIdText by remember { mutableStateOf("") }
    var label by remember { mutableStateOf("") }
    var policy by remember { mutableStateOf("spread") }
    var replicas by remember { mutableStateOf("2") }
    var policySummary by remember { mutableStateOf("Policy: spread • replicas: 2") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var registryLine by remember { mutableStateOf<String?>(null) }
    var confirmRemove by remember { mutableStateOf<String?>(null) }

    fun loadPolicySummary() = scope.launch(Dispatchers.IO) {
        runCatching { core.configGet() }.onSuccess { toml ->
            val p = Regex("""distribution_policy\s*=\s*"([^"]+)"""").find(toml)?.groupValues?.get(1) ?: "spread"
            val r = Regex("""replica_count\s*=\s*(\d+)""").find(toml)?.groupValues?.get(1) ?: "2"
            withContext(Dispatchers.Main) {
                policy = p
                replicas = r
                policySummary = "Policy: $p • replicas: $r"
            }
        }
    }

    fun refresh() = scope.launch(Dispatchers.IO) {
        try {
            val arr = JSONArray(ffi { core.channelList() })
            val list = (0 until arr.length()).map { arr.getJSONObject(it) }
            withContext(Dispatchers.Main) { channels = list }
        } catch (e: MvException) {
            withContext(Dispatchers.Main) { error = e }
        }
    }

    LaunchedEffect(Unit) {
        refresh()
        loadPolicySummary()
    }

    Box(Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize()) {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f)) {
                    Text("Channels", style = MaterialTheme.typography.headlineSmall)
                    Text(policySummary, style = MaterialTheme.typography.bodySmall)
                }
                TextButton(
                    onClick = { showPolicy = true },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("edit_channel_policy"),
                ) { Text("Policy") }
            }
            registryLine?.let {
                Box(Modifier.padding(horizontal = 16.dp)) { InfoBanner(it, BannerTone.Info) }
            }
            error?.let {
                Box(Modifier.padding(horizontal = 16.dp)) {
                    ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null; refresh() })
                }
            }
            LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(bottom = 88.dp)) {
                items(channels) { c ->
                    val verified = c.optBoolean("verified")
                    val lbl = c.optString("label")
                    ListRow(
                        title = lbl,
                        subtitle = "${c.optString("kind")} • ${c.optString("visibility")} • ${c.optString("reference")}",
                        chip = if (verified) "verified" else "unverified",
                        chipColor = if (verified) MvColors.StatusOk else MvColors.StatusNeutral,
                        onClick = null,
                    )
                    Row(Modifier.padding(horizontal = 16.dp)) {
                        if (!verified) {
                            TextButton(
                                onClick = {
                                    scope.launch(Dispatchers.IO) {
                                        try {
                                            ffi { core.channelVerify(lbl) }
                                            refresh()
                                        } catch (e: MvException) {
                                            withContext(Dispatchers.Main) { error = e }
                                        }
                                    }
                                },
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) { Text("Run verify") }
                        }
                        TextButton(
                            onClick = { confirmRemove = lbl },
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) { Text("Remove") }
                    }
                    HorizontalDivider()
                }
                if (channels.isEmpty()) {
                    item {
                        EmptyState(
                            "No channels yet. Add a public channel, private invite, or numeric ID to store your media.",
                            "Add channel",
                        ) { showAdd = true }
                    }
                }
            }
        }
        ExtendedFloatingActionButton(
            onClick = { showAdd = true },
            modifier = Modifier
                .align(Alignment.BottomEnd)
                .padding(16.dp)
                .testTag("add_channel_fab"),
        ) { Text("Add channel") }
    }

    confirmRemove?.let { label0 ->
        ConfirmDialog(
            "Remove $label0?",
            "The channel reference is removed from this publisher. Tombstones are not affected.",
            "Remove",
            onConfirm = {
                confirmRemove = null
                scope.launch(Dispatchers.IO) {
                    try {
                        ffi { core.channelRemove(label0) }
                        refresh()
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { error = e }
                    }
                }
            },
            onDismiss = { confirmRemove = null },
        )
    }

    if (showPolicy) {
        AlertDialog(
            onDismissRequest = { showPolicy = false },
            title = { Text("Distribution policy") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilterChip(policy == "spread", { policy = "spread" }, label = { Text("spread") })
                        FilterChip(policy == "fill-first", { policy = "fill-first" }, label = { Text("fill-first") })
                    }
                    OutlinedTextField(
                        replicas,
                        { replicas = it.filter(Char::isDigit) },
                        label = { Text("Replica count (>= 1)") },
                        modifier = Modifier.fillMaxWidth().testTag("policy_replicas_input"),
                    )
                }
            },
            confirmButton = {
                Button(
                    enabled = (replicas.toLongOrNull() ?: 0L) >= 1L && !busy,
                    onClick = {
                        val replicaCount = replicas.toLongOrNull()?.coerceAtLeast(1L) ?: 1L
                        busy = true
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.channelSetPolicy(policy, replicaCount) }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    showPolicy = false
                                    policySummary = "Policy: $policy • replicas: $replicaCount"
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Save") }
            },
            dismissButton = {
                TextButton(onClick = { showPolicy = false }) { Text("Cancel") }
            },
        )
    }

    if (showAdd) {
        AlertDialog(
            onDismissRequest = { showAdd = false },
            title = { Text("Add channel") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilterChip(kind == "storage", { kind = "storage" }, label = { Text("storage") })
                        FilterChip(kind == "metadata", { kind = "metadata" }, label = { Text("metadata") })
                        FilterChip(kind == "directory", { kind = "directory" }, label = { Text("directory") })
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilterChip(!useById, { useById = false }, label = { Text("Link / @handle") })
                        FilterChip(useById, { useById = true }, label = { Text("By ID (#)") })
                    }
                    if (!useById) {
                        OutlinedTextField(
                            reference, { reference = it },
                            label = { Text("t.me/+hash, +hash, @username or t.me/name") },
                            modifier = Modifier.fillMaxWidth().testTag("channel_ref_input"),
                        )
                    } else {
                        OutlinedTextField(
                            byIdText, { byIdText = it.filter { ch -> ch.isDigit() || ch == '-' } },
                            label = { Text("Telegram channel numeric ID") },
                            modifier = Modifier.fillMaxWidth().testTag("channel_id_input"),
                        )
                    }
                    OutlinedTextField(
                        label, { label = it },
                        label = { Text("Label (optional)") },
                        modifier = Modifier.fillMaxWidth().testTag("channel_label_input"),
                    )
                }
            },
            confirmButton = {
                val valid = if (useById) byIdText.toLongOrNull() != null else reference.isNotBlank()
                Button(
                    enabled = !busy && valid,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("channel_add_confirm"),
                    onClick = {
                        busy = true
                        scope.launch(Dispatchers.IO) {
                            try {
                                val idLong = if (useById) byIdText.toLongOrNull() else null
                                ffi {
                                    core.channelAdd(
                                        kind = kind,
                                        reference = if (useById) "" else reference.trim(),
                                        byId = idLong,
                                        label = label.trim().ifBlank { null },
                                    )
                                }
                                withContext(Dispatchers.Main) { registryLine = "Registry update: publishing…" }
                                runCatching { ffi { core.registryUpdate() } }
                                    .onSuccess { raw ->
                                        val detail = runCatching { JSONObject(raw).optString("detail") }.getOrDefault("done")
                                        withContext(Dispatchers.Main) { registryLine = "Registry update: $detail" }
                                    }
                                    .onFailure {
                                        withContext(Dispatchers.Main) { registryLine = "Registry update: failed (retriable)" }
                                    }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    showAdd = false
                                    reference = ""
                                    byIdText = ""
                                    label = ""
                                }
                                refresh()
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Add") }
            },
            dismissButton = { TextButton(onClick = { showAdd = false }) { Text("Cancel") } },
        )
    }
}
