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
    config: String,
    busy: Boolean,
    onSave: (String) -> Unit,
    onValidationError: (String) -> Unit,
) {
    // Review 3.0 §7.3: AI provider connection test (Settings → Metadata).
    val scope = rememberCoroutineScope()
    var aiTestLine by remember { mutableStateOf<String?>(null) }
    var aiTestOk by remember { mutableStateOf<Boolean?>(null) }
    var recordMib by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "record_size_mib", "publish") ?: "1")
    }
    var policy by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlString(config, "distribution_policy", "publish") ?: "spread")
    }
    var replicas by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "replica_count", "publish") ?: "2")
    }
    var uploadPartBytes by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "upload_part_bytes", "publish") ?: "524288")
    }
    var inflightParts by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "upload_inflight_parts", "publish") ?: "3")
    }
    var globalInflight by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "upload_global_inflight_requests", "publish") ?: "16")
    }
    var channelInflight by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "upload_channel_inflight_requests", "publish") ?: "8")
    }
    var stagingQuotaGib by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "staging_quota_gib", "publish") ?: "50")
    }
    var keepStagedDays by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "keep_staged_days", "publish") ?: "7")
    }
    var verifyFullHash by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "verify_full_hash", "publish")?.toBooleanStrictOrNull() ?: false)
    }

    var nostrEnabled by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "enabled", "nostr")?.toBooleanStrictOrNull() ?: true)
    }
    var dirEnabled by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "enabled", "directory")?.toBooleanStrictOrNull() ?: false)
    }
    var dirChannel by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlString(config, "channel", "directory") ?: "")
    }
    var dirPublishOnRelease by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "publish_on_release", "directory")?.toBooleanStrictOrNull() ?: true)
    }

    var aiEnabled by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(config, "enabled", "ai")?.toBooleanStrictOrNull() ?: false)
    }
    var userToggledAi by remember(config) { mutableStateOf(false) }
    var aiModel by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlString(config, "model", "ai") ?: "")
    }
    var aiBaseUrl by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlString(config, "base_url", "ai") ?: "https://openrouter.ai/api/v1")
    }
    var aiMode by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlString(config, "mode", "ai") ?: "fill_gaps")
    }
    var aiApiKeyDraft by remember { mutableStateOf("") }
    val hasStoredAiKey = remember(config) {
        !ConfigSecretCodec.readTomlString(config, "api_key", "ai").isNullOrBlank()
    }

    var logLevel by remember(config) {
        mutableStateOf(ConfigSecretCodec.readTomlString(config, "level", "logging") ?: "info")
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
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "record_size_mib", recordMib, "publish")
                        updated = ConfigSecretCodec.upsertTomlString(updated, "distribution_policy", policy, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "replica_count", replicas, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "upload_part_bytes", uploadPartBytes, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "upload_inflight_parts", inflightParts, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "upload_global_inflight_requests", globalInflight, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "upload_channel_inflight_requests", channelInflight, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "staging_quota_gib", stagingQuotaGib.ifBlank { "50" }, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "keep_staged_days", keepStagedDays.ifBlank { "7" }, "publish")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "verify_full_hash", verifyFullHash.toString(), "publish")
                        onSave(updated)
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
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "enabled", nostrEnabled.toString(), "nostr")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "enabled", dirEnabled.toString(), "directory")
                        updated = ConfigSecretCodec.upsertTomlString(updated, "channel", dirChannel.trim(), "directory")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "publish_on_release", dirPublishOnRelease.toString(), "directory")
                        onSave(updated)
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
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "enabled", aiEnabled.toString(), "ai")
                        updated = ConfigSecretCodec.upsertTomlString(updated, "provider", "openrouter", "ai")
                        updated = ConfigSecretCodec.upsertTomlString(updated, "base_url", trimmedUrl, "ai")
                        updated = ConfigSecretCodec.upsertTomlString(updated, "model", trimmedModel, "ai")
                        updated = ConfigSecretCodec.upsertTomlString(updated, "mode", aiMode, "ai")
                        if (trimmedKey.isNotEmpty()) {
                            updated = ConfigSecretCodec.upsertTomlString(updated, "api_key", trimmedKey, "ai")
                        }
                        updated = ConfigSecretCodec.upsertTomlString(updated, "level", logLevel, "logging")
                        updated = ConfigSecretCodec.upsertTomlScalar(updated, "redact", "true", "logging")
                        onSave(updated)
                        aiApiKeyDraft = ""
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("mv_save_ai_settings"),
                ) { Text("Save AI & logging") }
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
