package org.mediavault.publisher.screens

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mediavault.core.MvAndroidCore
import org.mediavault.shared.*

/**
 * Typed, validated Section E configuration cards for MediaVault (P2.2):
 * Reads & updates via section-aware ConfigSecretCodec without exposing raw TOML secrets.
 */
@Composable
fun MvTypedSettingsSection(
    core: MvAndroidCore,
    /**
     * Follow-up2 audit §4 P1.1/P1.5: values come from the SAFE snapshot —
     * raw config.toml is NOT loaded into Kotlin for the typed path.
     */
    values: org.json.JSONObject,
    revision: Long,
    aiKeyConfigured: Boolean,
    onRemoveAiKey: () -> Unit,
    busy: Boolean,
    /** Typed patch; `aiKey` = explicit Set (null = keep saved). */
    onCommit: (patch: org.json.JSONObject, aiKey: String?) -> Unit,
    onValidationError: (String) -> Unit,
) {
    // Snapshot-driven value accessors (typed JSON, no TOML parsing).
    fun sec(name: String): org.json.JSONObject? = values.optJSONObject(name)
    fun sVal(name: String, key: String, def: String): String {
        val v = sec(name)?.opt(key) ?: return def
        return if (v == org.json.JSONObject.NULL) def else v.toString()
    }
    fun bVal(name: String, key: String, def: Boolean): Boolean =
        when (sec(name)?.opt(key)) { true -> true; false -> false; else -> def }
    // Review 3.0 §7.3: AI provider connection test (Settings → Metadata).
    val scope = rememberCoroutineScope()
    var aiTestLine by remember { mutableStateOf<String?>(null) }
    var aiTestOk by remember { mutableStateOf<Boolean?>(null) }
    var recordMib by remember(values) { mutableStateOf(sVal("publish", "record_size_mib", "1")) }
    var policy by remember(values) { mutableStateOf(sVal("publish", "distribution_policy", "spread")) }
    var replicas by remember(values) { mutableStateOf(sVal("publish", "replica_count", "2")) }
    var uploadPartBytes by remember(values) { mutableStateOf(sVal("publish", "upload_part_bytes", "524288")) }
    var inflightParts by remember(values) { mutableStateOf(sVal("publish", "upload_inflight_parts", "3")) }
    var globalInflight by remember(values) { mutableStateOf(sVal("publish", "upload_global_inflight_requests", "16")) }
    var channelInflight by remember(values) { mutableStateOf(sVal("publish", "upload_channel_inflight_requests", "8")) }
    var stagingQuotaGib by remember(values) {
        mutableStateOf(sVal("publish", "staging_quota_gib", "50"))
    }
    var keepStagedDays by remember(values) {
        mutableStateOf(sVal("publish", "keep_staged_days", "7"))
    }
    var verifyFullHash by remember(values) {
        mutableStateOf(bVal("publish", "verify_full_hash", false))
    }

    var nostrEnabled by remember(values) {
        mutableStateOf(bVal("nostr", "enabled", true))
    }
    var dirEnabled by remember(values) {
        mutableStateOf(bVal("directory", "enabled", false))
    }
    var dirChannel by remember(values) {
        mutableStateOf(sVal("directory", "channel", ""))
    }
    var dirPublishOnRelease by remember(values) {
        mutableStateOf(bVal("directory", "publish_on_release", true))
    }

    var aiEnabled by remember(values) {
        mutableStateOf(bVal("ai", "enabled", false))
    }
    var userToggledAi by remember(values) { mutableStateOf(false) }
    var aiModel by remember(values) {
        mutableStateOf(sVal("ai", "model", ""))
    }
    var aiBaseUrl by remember(values) {
        mutableStateOf(sVal("ai", "base_url", "https://openrouter.ai/api/v1"))
    }
    var aiMode by remember(values) {
        mutableStateOf(sVal("ai", "mode", "fill_gaps"))
    }
    var aiApiKeyDraft by remember { mutableStateOf("") }
    val hasStoredAiKey = remember(values) {
        // Snapshot exposes only the "configured" flag for secrets (§4 P1.5).
        aiKeyConfigured
    }

    var logLevel by remember(values) {
        mutableStateOf(sVal("logging", "level", "info"))
    }

    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        // Card 1: Publish & Upload Safety
        ElevatedCard(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Upload safety & distribution", style = MaterialTheme.typography.titleMedium)
                Text("Default: 1 MiB records • spread • 2 replicas. Applies on next publish.", style = MaterialTheme.typography.bodySmall)

                Text("Record size", style = MaterialTheme.typography.labelMedium)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("1", "2", "4").forEach { m ->
                        FilterChip(
                            selected = recordMib == m,
                            onClick = { recordMib = m },
                            label = { Text("$m MiB") },
                            modifier = Modifier.heightIn(min = 48.dp),
                        )
                    }
                }

                Text("Distribution policy", style = MaterialTheme.typography.labelMedium)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("spread", "round-robin", "fill-first").forEach { p ->
                        FilterChip(
                            selected = policy == p,
                            onClick = { policy = p },
                            label = { Text(p) },
                            modifier = Modifier.heightIn(min = 48.dp),
                        )
                    }
                }

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = replicas,
                        onValueChange = { replicas = it.filter(Char::isDigit) },
                        label = { Text("Replicas (>= 1)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    OutlinedTextField(
                        value = uploadPartBytes,
                        onValueChange = { uploadPartBytes = it.filter(Char::isDigit) },
                        label = { Text("Part bytes (e.g. 524288)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                }

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = inflightParts,
                        onValueChange = { inflightParts = it.filter(Char::isDigit) },
                        label = { Text("In-flight parts (1..8)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    OutlinedTextField(
                        value = globalInflight,
                        onValueChange = { globalInflight = it.filter(Char::isDigit) },
                        label = { Text("Global in-flight (1..64)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                }

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = channelInflight,
                        onValueChange = { channelInflight = it.filter(Char::isDigit) },
                        label = { Text("Channel in-flight (1..16)") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    OutlinedTextField(
                        value = stagingQuotaGib,
                        onValueChange = { stagingQuotaGib = it.filter(Char::isDigit) },
                        label = { Text("Staging quota GiB") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                }

                OutlinedTextField(
                    value = keepStagedDays,
                    onValueChange = { keepStagedDays = it.filter(Char::isDigit) },
                    label = { Text("Staging retention (days)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Verify full SHA-256 on upload resume", modifier = Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                    Switch(checked = verifyFullHash, onCheckedChange = { verifyFullHash = it })
                }

                Button(
                    enabled = !busy,
                    onClick = {
                        val err = ConfigSecretCodec.validateMediaVaultPublishSettings(
                            recordSizeMib = recordMib.toIntOrNull(),
                            policy = policy,
                            replicaCount = replicas.toIntOrNull(),
                            uploadInflightParts = inflightParts.toIntOrNull(),
                            uploadGlobalInflight = globalInflight.toIntOrNull(),
                            uploadChannelInflight = channelInflight.toIntOrNull(),
                            uploadPartBytes = uploadPartBytes.toIntOrNull(),
                        )
                        if (err != null) {
                            onValidationError(err)
                            return@Button
                        }
                        var updated = config
                        // §6.1: typed patch — Rust validates and writes atomically.
                        val patch = org.json.JSONObject()
                        patch.put("publish.record_size_mib", recordMib.toLongOrNull() ?: 1L)
                        patch.put("publish.distribution_policy", policy)
                        patch.put("publish.replica_count", replicas.toLongOrNull() ?: 2L)
                        patch.put("publish.upload_part_bytes", uploadPartBytes.toLongOrNull() ?: 524288L)
                        patch.put("publish.upload_inflight_parts", inflightParts.toLongOrNull() ?: 3L)
                        patch.put("publish.upload_global_inflight_requests", globalInflight.toLongOrNull() ?: 16L)
                        patch.put("publish.upload_channel_inflight_requests", channelInflight.toLongOrNull() ?: 8L)
                        patch.put("publish.staging_quota_gib", stagingQuotaGib.ifBlank { "50" }.toLongOrNull() ?: 50L)
                        patch.put("publish.keep_staged_days", keepStagedDays.ifBlank { "7" }.toLongOrNull() ?: 7L)
                        patch.put("publish.verify_full_hash", verifyFullHash)
                        onCommit(patch, null)
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("mv_save_publish_settings"),
                ) { Text("Save upload settings") }
            }
        }

        // Card 2: Discovery & Directory
        ElevatedCard(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Discovery & directory", style = MaterialTheme.typography.titleMedium)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Enable Nostr fabric publishing", modifier = Modifier.weight(1f))
                    Switch(checked = nostrEnabled, onCheckedChange = { nostrEnabled = it })
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Enable Telegram directory channel", modifier = Modifier.weight(1f))
                    Switch(checked = dirEnabled, onCheckedChange = { dirEnabled = it })
                }
                OutlinedTextField(
                    value = dirChannel,
                    onValueChange = { dirChannel = it },
                    label = { Text("Directory channel label") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Publish directory update on release", modifier = Modifier.weight(1f))
                    Switch(checked = dirPublishOnRelease, onCheckedChange = { dirPublishOnRelease = it })
                }
                OutlinedButton(
                    enabled = !busy,
                    onClick = {
                        var updated = config
                        val patch = org.json.JSONObject()
                        patch.put("nostr.enabled", nostrEnabled)
                        patch.put("directory.enabled", dirEnabled)
                        patch.put("directory.channel", dirChannel.trim())
                        patch.put("directory.publish_on_release", dirPublishOnRelease)
                        onCommit(patch, null)
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                ) { Text("Save discovery settings") }
            }
        }

        // Card 3: AI Enrichment & Logging (AI key entered via masked field only)
        val hasAnyKey = hasStoredAiKey || aiApiKeyDraft.isNotBlank()
        val aiReadyNow = aiEnabled && aiModel.isNotBlank() && hasAnyKey
        val aiChip = when {
            aiReadyNow -> "Ready" to MvColors.StatusOk
            !aiEnabled && (aiModel.isNotBlank() || hasAnyKey) -> "Disabled" to MvColors.StatusWarn
            aiEnabled -> "Incomplete" to MvColors.StatusWarn
            else -> "Off" to MvColors.StatusNeutral
        }
        ElevatedCard(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Metadata AI & logging", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                    StatusChip(aiChip.first, aiChip.second)
                }
                Text("Uses OpenRouter to extract metadata from filenames. Never overwrites your edited fields.", style = MaterialTheme.typography.bodySmall)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Enable AI metadata enrichment", modifier = Modifier.weight(1f))
                    Switch(
                        checked = aiEnabled,
                        onCheckedChange = {
                            userToggledAi = true
                            aiEnabled = it
                        },
                        modifier = Modifier.testTag("mv_ai_enabled_switch"),
                    )
                }
                OutlinedTextField(
                    value = aiModel,
                    onValueChange = {
                        aiModel = it
                        if (!aiEnabled && !userToggledAi && it.isNotBlank() && hasAnyKey) {
                            aiEnabled = true
                        }
                    },
                    label = { Text("OpenRouter model ID (e.g. openrouter/free)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("mv_ai_model_input"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    FilterChip(
                        selected = aiModel.trim() == "openrouter/free",
                        onClick = {
                            aiModel = "openrouter/free"
                            if (aiBaseUrl.isBlank()) aiBaseUrl = "https://openrouter.ai/api/v1"
                            if (!aiEnabled && !userToggledAi && hasAnyKey) aiEnabled = true
                        },
                        label = { Text("Use openrouter/free") },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
                OutlinedTextField(
                    value = aiBaseUrl,
                    onValueChange = { aiBaseUrl = it },
                    label = { Text("OpenRouter API base URL") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("mv_ai_base_url_input"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    FilterChip(
                        selected = aiMode == "fill_gaps",
                        onClick = { aiMode = "fill_gaps" },
                        label = { Text("fill_gaps") },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                    FilterChip(
                        selected = aiMode == "override",
                        onClick = { aiMode = "override" },
                        label = { Text("override") },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
                OutlinedTextField(
                    value = aiApiKeyDraft,
                    onValueChange = {
                        aiApiKeyDraft = it
                        if (!aiEnabled && !userToggledAi && it.isNotBlank()) {
                            aiEnabled = true
                        }
                    },
                    label = {
                        Text(
                            if (hasStoredAiKey) "OpenRouter API key (${ConfigSecretCodec.REDACTED_PLACEHOLDER} — leave blank to keep)"
                            else "OpenRouter API key"
                        )
                    },
                    visualTransformation = PasswordVisualTransformation(),
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("mv_ai_api_key_input"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("error", "warn", "info", "debug").forEach { lvl ->
                        FilterChip(
                            selected = logLevel == lvl,
                            onClick = { logLevel = lvl },
                            label = { Text(lvl) },
                            modifier = Modifier.heightIn(min = 48.dp),
                        )
                    }
                }
                OutlinedButton(
                    enabled = !busy,
                    onClick = {
                        val trimmedModel = aiModel.trim()
                        val trimmedKey = aiApiKeyDraft.trim()
                        val trimmedUrl = aiBaseUrl.trim().ifBlank { "https://openrouter.ai/api/v1" }
                        if (aiEnabled && (trimmedModel.isEmpty() || (trimmedKey.isEmpty() && !hasStoredAiKey))) {
                            onValidationError("Enter both an OpenRouter model ID (e.g. openrouter/free) and API key before saving.")
                            return@OutlinedButton
                        }
                        var updated = config
                        val patch = org.json.JSONObject()
                        patch.put("ai.enabled", aiEnabled)
                        patch.put("ai.provider", "openrouter")
                        patch.put("ai.base_url", trimmedUrl)
                        patch.put("ai.model", trimmedModel)
                        patch.put("ai.mode", aiMode)
                        patch.put("logging.level", logLevel)
                        patch.put("logging.redact", true)
                        // §6.1: the API key is a secret — dedicated action, never the patch.
                        onCommit(patch, trimmedKey.takeIf { it.isNotEmpty() })
                        aiApiKeyDraft = ""
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("mv_save_ai_settings"),
                ) { Text("Save AI & logging") }
                if (aiKeyConfigured) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            "OpenRouter API key: saved (masked)",
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                        // Follow-up2 audit §4 P1.4: explicit removal — the blank
                        // key field means KEEP; this button clears the secret.
                        TextButton(
                            enabled = !busy,
                            onClick = onRemoveAiKey,
                            modifier = Modifier.heightIn(min = 48.dp).testTag("mv_ai_remove_key"),
                        ) { Text("Remove saved key", color = MaterialTheme.colorScheme.error) }
                    }
                }
                OutlinedButton(
                    enabled = !busy,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("mv_ai_test_connection"),
                    onClick = {
                        aiTestLine = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                val res = ffi { core.aiConfigTest() }
                                withContext(Dispatchers.Main) {
                                    aiTestOk = res.ok
                                    aiTestLine = if (res.ok) "Connection OK — ${res.detail}" else "Test failed — ${res.detail}"
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) {
                                    aiTestOk = false
                                    aiTestLine = "Test failed — ${e.detail}"
                                }
                            }
                        }
                    },
                ) { Text("Test AI provider connection") }
                when (aiTestOk) {
                    true -> InfoBanner(aiTestLine ?: "", BannerTone.Ok)
                    false -> InfoBanner(aiTestLine ?: "", BannerTone.Error)
                    else -> {}
                }
            }
        }
    }
}
