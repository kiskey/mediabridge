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
    /**
     * Follow-up2 audit §4 P1.1/P1.5: typed values come from the SAFE
     * `SettingsSnapshot` (raw config.toml is NOT loaded into Kotlin for the
     * normal settings path). [snapshot] carries the revision used by
     * [onCommit]; `secretConfigured` tells the UI a token is saved without
     * revealing it.
     */
    values: org.json.JSONObject,
    revision: Long,
    lanTokenConfigured: Boolean,
    busy: Boolean,
    onError: (MvException) -> Unit,
    /** Typed `{section.key: value}` patch; `lanToken` = explicit Set (null = keep). */
    onCommit: (patch: org.json.JSONObject, revision: Long, lanToken: String?) -> Unit,
    /** Follow-up2 audit §4 P1.4: explicit Remove-saved-token action. */
    onRemoveLanToken: () -> Unit,
) {
    WindowSecureEffect(enabled = true)

    // Snapshot-driven initial values (typed JSON, no TOML text parsing).
    fun sec(name: String): org.json.JSONObject? =
        values.optJSONObject(name)

    fun str(name: String, key: String, def: String): String {
        val v = sec(name)?.opt(key) ?: return def
        return if (v == org.json.JSONObject.NULL) def else v.toString()
    }
    fun long(name: String, key: String, def: Long): Long =
        (sec(name)?.opt(key) as? Number)?.toLong() ?: def
    fun bool(name: String, key: String, def: Boolean): Boolean =
        when (sec(name)?.opt(key)) { true -> true; false -> false; else -> def }

    var partBytes by remember(values) { mutableStateOf(str("download", "part_bytes", "524288")) }
    var workers by remember(values) { mutableStateOf(str("download", "workers", "4")) }
    var timeoutSec by remember(values) { mutableStateOf(str("download", "timeout_seconds", "30")) }
    var port by remember(values) { mutableStateOf(str("network", "port", "9750")) }
    var advertiseHost by remember(values) { mutableStateOf(str("network", "advertise_host", "")) }
    var lanEnabled by remember(values) { mutableStateOf(bool("network", "lan", false)) }
    // §4 P1.4/P1.5: the saved token never crosses into Kotlin; the field is
    // a REPLACEMENT field (blank = keep). Removal is an explicit action.
    var lanToken by remember(values) { mutableStateOf("") }

    var targetBufferBytes by remember(values) { mutableStateOf(str("playback", "target_buffer_bytes", "16777216")) }
    var sessionTtlHours by remember(values) { mutableStateOf(str("playback", "session_ttl_hours", "12")) }

    var diskEnabled by remember(values) { mutableStateOf(bool("cache", "disk_enabled", true)) }
    var diskMib by remember(values) { mutableStateOf(str("cache", "disk_mib", "1024")) }
    var memoryMib by remember(values) { mutableStateOf(str("cache", "memory_mib", "64")) }

    var discoveryOrder by remember(values) { mutableStateOf(str("discovery", "order", "directory-first")) }
    var acceptPublishers by remember(values) { mutableStateOf(str("discovery", "accept_publishers", "any")) }
    var directoryEnabled by remember(values) { mutableStateOf(bool("directory", "enabled", false)) }
    var directoryChannel by remember(values) { mutableStateOf(str("directory", "channel", "")) }
    var nostrEnabled by remember(values) { mutableStateOf(bool("nostr", "enabled", true)) }
    var eagerManifests by remember(values) { mutableStateOf(bool("sync", "eager_manifests", false)) }
    // Follow-up2 audit §4 P2.1: expose the sync controls the discovery
    // engine consumes (interval + bounded publisher parallelism).
    var syncIntervalSec by remember(values) { mutableStateOf(str("sync", "interval_seconds", "900")) }
    var syncParallelism by remember(values) { mutableStateOf(str("sync", "max_publishers_parallel", "4")) }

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
            if (lanTokenConfigured) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        "LAN token: saved (masked)",
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.weight(1f),
                    )
                    // Follow-up2 audit §4 P1.4: explicit removal — blank field
                    // means KEEP; this button is the only way to clear it.
                    TextButton(
                        enabled = !busy,
                        onClick = onRemoveLanToken,
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_cfg_remove_lan_token"),
                    ) { Text("Remove saved token", color = MaterialTheme.colorScheme.error) }
                }
            }
            var revealToken by remember { mutableStateOf(false) }
            OutlinedTextField(
                value = lanToken,
                onValueChange = { lanToken = it },
                label = { Text("lan_token (replacement — leave empty to keep saved)") },
                singleLine = true,
                visualTransformation = if (revealToken) VisualTransformation.None else PasswordVisualTransformation(),
                trailingIcon = {
                    TextButton(
                        onClick = { revealToken = !revealToken },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text(if (revealToken) "Hide" else "Show") }
                },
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
            // Follow-up2 audit §4 P2.1: sync controls the incremental engine uses.
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = syncIntervalSec,
                    onValueChange = { syncIntervalSec = it.filter { c -> c.isDigit() } },
                    label = { Text("sync.interval_seconds") },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("sb_cfg_sync_interval"),
                )
                OutlinedTextField(
                    value = syncParallelism,
                    onValueChange = { syncParallelism = it.filter { c -> c.isDigit() } },
                    label = { Text("sync.max_publishers_parallel") },
                    singleLine = true,
                    modifier = Modifier.weight(1f).testTag("sb_cfg_sync_parallelism"),
                )
            }

            Button(
                enabled = !busy,
                onClick = {
                    val pb = partBytes.toIntOrNull() ?: 0
                    val wk = workers.toIntOrNull() ?: 0
                    val pt = port.toIntOrNull() ?: 0
                    val buf = targetBufferBytes.toLongOrNull() ?: -1L
                    // §4 P1.5: no TOML text is loaded in the typed path — the
                    // reconnect overlap validation input uses the field default.
                    val overlapSec = 30
                    val errMsg = ConfigSecretCodec.validateStreamBridgeSettings(
                        partBytes = pb,
                        workers = wk,
                        port = pt,
                        lanEnabled = lanEnabled,
                        // A saved token satisfies the LAN requirement even when
                        // the replacement field is left empty (§4 P1.4).
                        lanToken = if (lanToken.isBlank() && lanTokenConfigured) "saved" else lanToken,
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
                    syncIntervalSec.toLongOrNull()?.let { patch.put("sync.interval_seconds", it) }
                    syncParallelism.toLongOrNull()?.let { patch.put("sync.max_publishers_parallel", it) }
                    // Secret travels via the dedicated action, never the patch
                    // (blank field = keep saved value; removal is explicit).
                    onCommit(patch, revision, lanToken.trim().takeIf { it.isNotBlank() })
                },
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_cfg_save_keys"),
            ) {
                Text("Validate & save settings")
            }
        }
    }
}

