package org.mediavault.publisher.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.publisher.MetaReviewHelper
import org.mediavault.shared.*

/**
 * MV-S4 Telegram sign-in: api credentials → phone → code (with 60s/FloodWait resend
 * cooldown) → 2FA (only when PasswordRequired). Protected by WindowSecureEffect.
 */
@Composable
fun TelegramSignInScreen(core: MvAndroidCore, onDone: () -> Unit) {
    val scope = rememberCoroutineScope()
    var step by remember { mutableIntStateOf(0) } // 0 creds, 1 phone, 2 code, 3 password, 4 done
    var apiId by remember { mutableStateOf("") }
    var apiHash by remember { mutableStateOf("") }
    var phone by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var resendCooldownSec by remember { mutableIntStateOf(0) }
    var showLimitsAdvanced by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var infoLine by remember { mutableStateOf<String?>(null) }
    var limitsLine by remember { mutableStateOf<String?>(null) }

    WindowSecureEffect(true)

    BackHandler(enabled = step in 1..3 && !busy) {
        error = null
        infoLine = null
        step -= 1
    }

    LaunchedEffect(resendCooldownSec) {
        if (resendCooldownSec > 0) {
            delay(1000L)
            resendCooldownSec -= 1
        }
    }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching { JSONObject(core.tgStatus()) }.onSuccess { st ->
                withContext(Dispatchers.Main) {
                    when {
                        st.optBoolean("authorized", false) -> {
                            step = 4
                            infoLine = "Telegram connected. Your session stays on this device."
                        }
                        st.optBoolean("configured", false) -> step = 1
                    }
                }
            }
        }
    }

    fun requestCode(isResend: Boolean = false) {
        val cleanPhone = MetaReviewHelper.normalizePhoneNumber(phone)
        if (cleanPhone.trimStart('+').length < 5) {
            error = MvException(
                """{"domain":"mv","code":"E_PHONE","kind":"usage","detail":"Enter a valid international phone number (for example +15551234567).","retriable":false}"""
            )
            return
        }
        busy = true
        error = null
        if (!isResend) infoLine = null
        scope.launch(Dispatchers.IO) {
            try {
                ffi { core.tgRequestCode(cleanPhone) }
                val nowAuth = runCatching {
                    JSONObject(core.tgStatus()).optBoolean("authorized", false)
                }.getOrDefault(false)
                withContext(Dispatchers.Main) {
                    phone = cleanPhone
                    busy = false
                    if (nowAuth) {
                        infoLine = "Telegram connected. Your session stays on this device."
                        step = 4
                    } else {
                        resendCooldownSec = 60
                        infoLine = "Verification code requested for $cleanPhone. Check your Telegram app's official Telegram chat first (SMS is secondary)."
                        step = 2
                    }
                }
            } catch (e: MvException) {
                val wait = MetaReviewHelper.parseFloodWaitSeconds(e)
                withContext(Dispatchers.Main) {
                    busy = false
                    if (wait > 0) resendCooldownSec = wait
                    error = e
                }
            }
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .imePadding()
            .padding(24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Sign in to Telegram", style = MaterialTheme.typography.headlineSmall)
        val displayStep = (step + 1).coerceAtMost(3)
        Text(
            if (step == 4) "Connected" else "Step $displayStep of 3",
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.primary,
        )
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
        infoLine?.let { InfoBanner(it, BannerTone.Ok) }
        limitsLine?.let { InfoBanner(it, BannerTone.Info) }

        when (step) {
            0 -> {
                Text(
                    "MediaVault uploads media through your own Telegram client API credentials. Create an app at my.telegram.org and enter your api_id and api_hash below.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                OutlinedTextField(
                    value = apiId,
                    onValueChange = { apiId = it.filter(Char::isDigit) },
                    label = { Text("api_id (number)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("tg_api_id_input"),
                )
                OutlinedTextField(
                    value = apiHash,
                    onValueChange = { apiHash = it },
                    label = { Text("api_hash") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("tg_api_hash_input"),
                )
                Button(
                    enabled = apiId.trim().toLongOrNull() != null && apiHash.isNotBlank() && !busy,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("tg_setup_continue"),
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
                Text(
                    "Enter your Telegram phone number in international format (for example +15551234567).",
                    style = MaterialTheme.typography.bodyMedium,
                )
                OutlinedTextField(
                    value = phone,
                    onValueChange = { phone = it },
                    label = { Text("Phone number (+…)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("tg_phone_input"),
                )
                Button(
                    enabled = phone.isNotBlank() && resendCooldownSec == 0 && !busy,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("tg_send_code"),
                    onClick = { requestCode(isResend = false) },
                ) {
                    Text(if (resendCooldownSec > 0) "Wait ${resendCooldownSec}s before sending" else "Send code")
                }
                TextButton(
                    enabled = !busy,
                    onClick = { error = null; infoLine = null; step = 0 },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text("Change api_id / api_hash") }
            }
            2 -> {
                Text(
                    "Enter the verification code sent to your Telegram app.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                OutlinedTextField(
                    value = code,
                    onValueChange = { code = it },
                    label = { Text("Login code") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("tg_code_input"),
                )
                Button(
                    enabled = code.isNotBlank() && !busy,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("tg_submit_code"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                val next = ffi { core.tgSignIn(code.trim()) }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    if (next.contains("PasswordRequired")) {
                                        step = 3
                                    } else {
                                        infoLine = "Telegram connected. Session saved on device."
                                        step = 4
                                    }
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Sign in") }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        enabled = phone.isNotBlank() && resendCooldownSec == 0 && !busy,
                        onClick = { requestCode(isResend = true) },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("tg_resend_code"),
                    ) {
                        Text(if (resendCooldownSec > 0) "Resend available in ${resendCooldownSec}s" else "Resend code")
                    }
                    TextButton(
                        enabled = !busy,
                        onClick = { error = null; infoLine = null; code = ""; step = 1 },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Change phone number") }
                }
            }
            3 -> {
                Text(
                    "Your Telegram account has two-step verification enabled.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                OutlinedTextField(
                    value = password,
                    onValueChange = { password = it },
                    label = { Text("Two-factor password") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("tg_2fa_input"),
                )
                Button(
                    enabled = password.isNotBlank() && !busy,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("tg_submit_2fa"),
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.tgCheckPassword(password) }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    infoLine = "Telegram connected. Session saved on device."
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
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text("Telegram session", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                            StatusChip("Connected", MvColors.StatusOk)
                        }
                        Text(
                            "Signed in and ready to upload encrypted records and catalog snapshots.",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                Button(
                    onClick = onDone,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("tg_done_button"),
                ) { Text("Done") }
                TextButton(
                    onClick = { showLimitsAdvanced = !showLimitsAdvanced },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text(if (showLimitsAdvanced) "Hide advanced session tools" else "Advanced session tools") }

                if (showLimitsAdvanced) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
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
                                            limitsLine = "Account upload ceiling: ${formatBytes(maxBytes)} max per object, $maxParts parts max"
                                        }
                                    } catch (e: MvException) {
                                        withContext(Dispatchers.Main) { busy = false; error = e }
                                    }
                                }
                            },
                        ) { Text("Fetch account limits") }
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
                        ) { Text("Sign out", color = MaterialTheme.colorScheme.error) }
                    }
                }
            }
        }
        if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
    }
}

/**
 * MV-S5 Channels (P1.3 & P2.3):
 * - Separates Metadata, Storage, and Directory channels with plain-language role cards.
 * - Clarifies local confirmation ("Confirm configured" / "Configured (local)") so local
 *   confirmation is never presented as a live Telegram write verification.
 * - Includes all 3 supported distribution policies: spread, fill-first, round-robin.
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
    var policySummary by remember { mutableStateOf("Policy: spread • 2 replicas") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var registryLine by remember { mutableStateOf<String?>(null) }
    var confirmRemove by remember { mutableStateOf<String?>(null) }

    fun loadPolicySummary() = scope.launch(Dispatchers.IO) {
        runCatching { core.configGet() }.onSuccess { toml ->
            val p = ConfigSecretCodec.readTomlString(toml, "distribution_policy", "publish") ?: "spread"
            val r = ConfigSecretCodec.readTomlScalar(toml, "replica_count", "publish") ?: "2"
            withContext(Dispatchers.Main) {
                policy = p
                replicas = r
                policySummary = "Policy: $p • $r replica(s)"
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

    val grouped = remember(channels) {
        listOf(
            "metadata" to ("Metadata channel" to "Carries signed catalog snapshots and key rotation notices."),
            "storage" to ("Storage channels" to "Hold your encrypted media objects across configured replicas."),
            "directory" to ("Directory channel" to "Optional public or private discovery pointer for followers."),
        ).mapNotNull { (k, meta) ->
            val items = channels.filter { it.optString("kind") == k }
            if (items.isEmpty() && channels.isNotEmpty() && k == "directory") null else Triple(k, meta, items)
        }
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
            Box(Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) {
                InfoBanner(
                    text = "Note: Marking a channel as configured records your confirmation locally; Telegram post permissions are verified when uploading.",
                    tone = BannerTone.Info,
                )
            }
            registryLine?.let {
                Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) { InfoBanner(it, BannerTone.Info) }
            }
            error?.let {
                Box(Modifier.padding(horizontal = 16.dp, vertical = 2.dp)) {
                    ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null; refresh() })
                }
            }
            LazyColumn(Modifier.weight(1f), contentPadding = PaddingValues(bottom = 88.dp)) {
                if (channels.isEmpty()) {
                    item {
                        EmptyState(
                            "No channels configured yet. Add a metadata channel and one or more storage channels.",
                            "Add channel",
                        ) { showAdd = true }
                    }
                } else {
                    grouped.forEach { (_, meta, groupItems) ->
                        val (heading, desc) = meta
                        item {
                            Column(Modifier.padding(horizontal = 16.dp, vertical = 10.dp)) {
                                Text(heading, style = MaterialTheme.typography.titleMedium)
                                Text(desc, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        }
                        if (groupItems.isEmpty()) {
                            item {
                                Text(
                                    "None added yet.",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                                )
                                HorizontalDivider()
                            }
                        } else {
                            items(groupItems) { c ->
                                val configured = c.optBoolean("verified")
                                val lbl = c.optString("label")
                                ListRow(
                                    title = lbl,
                                    subtitle = "${c.optString("visibility")} • ${c.optString("reference")}",
                                    chip = if (configured) "Configured (local)" else "Needs confirm",
                                    chipColor = if (configured) MvColors.StatusOk else MvColors.StatusWarn,
                                    onClick = null,
                                )
                                Row(Modifier.padding(horizontal = 16.dp)) {
                                    if (!configured) {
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
                                        ) { Text("Confirm configured") }
                                    }
                                    TextButton(
                                        onClick = { confirmRemove = lbl },
                                        modifier = Modifier.heightIn(min = 48.dp),
                                    ) { Text("Remove") }
                                }
                                HorizontalDivider()
                            }
                        }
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
            "Remove channel \"$label0\"?",
            "The channel reference is removed from this publisher. Published catalog tombstones are not affected.",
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
        val policyDesc = when (policy) {
            "spread" -> "Writes each replica across distinct channels with the highest free capacity."
            "round-robin" -> "Cycles objects evenly across all configured storage channels in order."
            else -> "Fills the primary channel first before spilling to secondary channels."
        }
        AlertDialog(
            onDismissRequest = { showPolicy = false },
            title = { Text("Distribution policy") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FilterChip(policy == "spread", { policy = "spread" }, label = { Text("spread") })
                        FilterChip(policy == "round-robin", { policy = "round-robin" }, label = { Text("round-robin") })
                        FilterChip(policy == "fill-first", { policy = "fill-first" }, label = { Text("fill-first") })
                    }
                    Text(policyDesc, style = MaterialTheme.typography.bodySmall)
                    OutlinedTextField(
                        replicas,
                        { replicas = it.filter(Char::isDigit) },
                        label = { Text("Replica count (>= 1)") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth().testTag("policy_replicas_input"),
                    )
                    Text("Applies at the next staged/published release.", style = MaterialTheme.typography.labelSmall)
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
                                    policySummary = "Policy: $policy • $replicaCount replica(s)"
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
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth().testTag("channel_ref_input"),
                        )
                    } else {
                        OutlinedTextField(
                            byIdText, { byIdText = it.filter { ch -> ch.isDigit() || ch == '-' } },
                            label = { Text("Telegram channel numeric ID") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth().testTag("channel_id_input"),
                        )
                    }
                    OutlinedTextField(
                        label, { label = it },
                        label = { Text("Label (optional)") },
                        singleLine = true,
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
                                        withContext(Dispatchers.Main) { registryLine = "Registry update: pending (retriable)" }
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
