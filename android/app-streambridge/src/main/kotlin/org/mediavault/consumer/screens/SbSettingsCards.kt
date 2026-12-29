package org.mediavault.consumer.screens

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import org.mediavault.shared.ConfigSecretCodec
import org.mediavault.shared.MvException
import org.mediavault.shared.WindowSecureEffect
import java.security.SecureRandom
import java.util.Base64

/**
 * Typed, section-aware StreamBridge settings editor ([network], [download], [playback],
 * [cache], [discovery], [directory], [nostr], [sync]).
 * Avoids touching inert `session_idle_timeout_seconds` (P2.2) and validates
 * values against `apps/streambridge/src/config.rs` constraints via [ConfigSecretCodec].
 */
@Composable
fun SbTypedSettingsEditor(
    configToml: String,
    revealSensitive: Boolean,
    busy: Boolean,
    onError: (MvException) -> Unit,
    /**
     * Follow-up audit §6.1: the editor now emits a TYPED `{section.key: value}`
     * patch handled by Rust (`settings_update`, validated + atomic write).
     * `lanToken` (a secret) travels separately for the dedicated
     * `lanSetToken` action — never inside the patch.
     */
    onCommit: (patch: org.json.JSONObject, lanToken: String?) -> Unit,
) {
    WindowSecureEffect(enabled = true)

    var partBytes by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(configToml, "part_bytes", section = "download") ?: "524288")
    }
    var workers by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(configToml, "workers", section = "download") ?: "4")
    }
    var timeoutSec by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(configToml, "timeout_seconds", section = "download") ?: "30")
    }
    var port by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(configToml, "port", section = "network") ?: "9750")
    }
    var advertiseHost by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlString(configToml, "advertise_host", section = "network") ?: "")
    }
    var lanEnabled by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "lan", section = "network")?.toBooleanStrictOrNull() ?: false
        )
    }
    var lanToken by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlString(configToml, "lan_token", section = "network") ?: "")
    }

    var targetBufferBytes by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "target_buffer_bytes", section = "playback") ?: "16777216"
        )
    }
    var sessionTtlHours by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "session_ttl_hours", section = "playback") ?: "12"
        )
    }

    var diskEnabled by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "disk_enabled", section = "cache")?.toBooleanStrictOrNull() ?: true
        )
    }
    var diskMib by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(configToml, "disk_mib", section = "cache") ?: "1024")
    }
    var memoryMib by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlScalar(configToml, "memory_mib", section = "cache") ?: "64")
    }

    var discoveryOrder by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlString(configToml, "order", section = "discovery") ?: "directory-first")
    }
    var acceptPublishers by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlString(configToml, "accept_publishers", section = "discovery") ?: "any"
        )
    }
    var directoryEnabled by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "enabled", section = "directory")?.toBooleanStrictOrNull() ?: false
        )
    }
    var directoryChannel by remember(configToml) {
        mutableStateOf(ConfigSecretCodec.readTomlString(configToml, "channel", section = "directory") ?: "")
    }
    var nostrEnabled by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "enabled", section = "nostr")?.toBooleanStrictOrNull() ?: true
        )
    }
    var eagerManifests by remember(configToml) {
        mutableStateOf(
            ConfigSecretCodec.readTomlScalar(configToml, "eager_manifests", section = "sync")?.toBooleanStrictOrNull() ?: false
        )
    }

    Card(Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Text("Download & transport", style = MaterialTheme.typography.titleSmall)
            Text("part_bytes (262144 or 524288 only)", style = MaterialTheme.typography.labelMedium)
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
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = workers,
                    onValueChange = { workers = it.filter { ch -> ch.isDigit() } },
                    label = { Text("workers (1..8)") },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("sb_cfg_workers"),
                )
                OutlinedTextField(
                    value = timeoutSec,
                    onValueChange = { timeoutSec = it.filter { ch -> ch.isDigit() } },
                    label = { Text("timeout_seconds") },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("sb_cfg_timeout"),
                )
            }

            HorizontalDivider()
            Text("Network & LAN access", style = MaterialTheme.typography.titleSmall)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = port,
                    onValueChange = { port = it.filter { ch -> ch.isDigit() } },
                    label = { Text("port (1..65535)") },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("sb_cfg_port"),
                )
                OutlinedTextField(
                    value = advertiseHost,
                    onValueChange = { advertiseHost = it },
                    label = { Text("advertise_host") },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("sb_cfg_advertise_host"),
                )
            }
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
                visualTransformation = if (revealSensitive) VisualTransformation.None else PasswordVisualTransformation(),
                modifier = Modifier.fillMaxWidth().testTag("sb_cfg_lan_token"),
            )
            OutlinedButton(
                onClick = {
                    val raw = ByteArray(24)
                    SecureRandom().nextBytes(raw)
                    lanToken = Base64.getUrlEncoder().withoutPadding().encodeToString(raw)
                },
                modifier = Modifier.heightIn(min = 48.dp).testTag("sb_cfg_gen_token"),
            ) {
                Text("Generate random lan_token")
            }

            HorizontalDivider()
            Text("Playback & cache budgets", style = MaterialTheme.typography.titleSmall)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = targetBufferBytes,
                    onValueChange = { targetBufferBytes = it.filter { ch -> ch.isDigit() } },
                    label = { Text("target_buffer_bytes (<=64 MiB)") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
                OutlinedTextField(
                    value = sessionTtlHours,
                    onValueChange = { sessionTtlHours = it.filter { ch -> ch.isDigit() } },
                    label = { Text("session_ttl_hours") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Encrypted disk cache", modifier = Modifier.weight(1f))
                Switch(checked = diskEnabled, onCheckedChange = { diskEnabled = it })
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = diskMib,
                    onValueChange = { diskMib = it.filter { ch -> ch.isDigit() } },
                    label = { Text("disk_mib") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
                OutlinedTextField(
                    value = memoryMib,
                    onValueChange = { memoryMib = it.filter { ch -> ch.isDigit() } },
                    label = { Text("memory_mib") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
            }

            HorizontalDivider()
            Text("Discovery & sync", style = MaterialTheme.typography.titleSmall)
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                listOf("directory-first", "nostr-first", "nostr-only").forEach { mode ->
                    FilterChip(
                        selected = discoveryOrder == mode,
                        onClick = { discoveryOrder = mode },
                        label = { Text(mode) },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                listOf("any", "allowlist").forEach { acc ->
                    FilterChip(
                        selected = acceptPublishers == acc,
                        onClick = { acceptPublishers = acc },
                        label = { Text("publishers: $acc") },
                        modifier = Modifier.heightIn(min = 48.dp),
                    )
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Nostr discovery enabled", modifier = Modifier.weight(1f))
                Switch(checked = nostrEnabled, onCheckedChange = { nostrEnabled = it })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Telegram directory enabled", modifier = Modifier.weight(1f))
                Switch(checked = directoryEnabled, onCheckedChange = { directoryEnabled = it })
            }
            if (directoryEnabled) {
                OutlinedTextField(
                    value = directoryChannel,
                    onValueChange = { directoryChannel = it },
                    label = { Text("[directory] channel") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Eager manifests during sync", modifier = Modifier.weight(1f))
                Switch(checked = eagerManifests, onCheckedChange = { eagerManifests = it })
            }

            Button(
                enabled = !busy,
                onClick = {
                    val pb = partBytes.toIntOrNull() ?: 0
                    val wk = workers.toIntOrNull() ?: 0
                    val pt = port.toIntOrNull() ?: 0
                    val buf = targetBufferBytes.toLongOrNull() ?: -1L
                    val overlapSec = ConfigSecretCodec
                        .readTomlScalar(configToml, "reconnect_overlap_seconds", section = "nostr")
                        ?.toIntOrNull() ?: 30
                    val errMsg = ConfigSecretCodec.validateStreamBridgeSettings(
                        partBytes = pb,
                        workers = wk,
                        port = pt,
                        lanEnabled = lanEnabled,
                        lanToken = lanToken,
                        targetBufferBytes = buf,
                        discoveryOrder = discoveryOrder,
                        acceptPublishers = acceptPublishers,
                        reconnectOverlapSec = overlapSec,
                    )
                    if (errMsg != null) {
                        onError(
                            MvException(
                                """{"domain":"config","code":"E_CONFIG_VALIDATE","kind":"invalid","detail":"$errMsg","retriable":false}"""
                            )
                        )
                        return@Button
                    }
                    // §6.1: typed patch — Rust merges, validates, persists atomically.
                    val patch = org.json.JSONObject()
                    patch.put("download.part_bytes", pb)
                    patch.put("download.workers", wk)
                    timeoutSec.toLongOrNull()?.let { patch.put("download.timeout_seconds", it) }
                    patch.put("network.port", pt)
                    patch.put("network.advertise_host", advertiseHost.trim())
                    patch.put("network.lan", lanEnabled)
                    patch.put("playback.target_buffer_bytes", buf)
                    sessionTtlHours.toLongOrNull()?.let { patch.put("playback.session_ttl_hours", it) }
                    patch.put("cache.disk_enabled", diskEnabled)
                    diskMib.toLongOrNull()?.let { patch.put("cache.disk_mib", it) }
                    memoryMib.toLongOrNull()?.let { patch.put("cache.memory_mib", it) }
                    patch.put("discovery.order", discoveryOrder)
                    patch.put("discovery.accept_publishers", acceptPublishers)
                    patch.put("nostr.enabled", nostrEnabled)
                    patch.put("directory.enabled", directoryEnabled)
                    patch.put("directory.channel", directoryChannel.trim())
                    patch.put("sync.eager_manifests", eagerManifests)
                    // Secret travels via the dedicated action, never the patch.
                    onCommit(patch, lanToken.trim().takeIf { it.isNotBlank() })
                },
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_cfg_save_keys"),
            ) {
                Text("Validate & save settings")
            }
        }
    }
}
