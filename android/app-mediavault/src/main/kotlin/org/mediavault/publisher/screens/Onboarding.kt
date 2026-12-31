package org.mediavault.publisher.screens

import android.app.Activity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Key
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.core.MvAndroidCore
import org.mediavault.publisher.MetaReviewHelper
import org.mediavault.publisher.R
import org.mediavault.shared.*

/**
 * MV-S1 Onboarding with persistent live Setup Checklist (P1.10), MV-S2 Identity create,
 * and MV-S3 Backup/Restore/Rotate with FLAG_SECURE + bounded SAF reads.
 */
@Composable
fun OnboardingScreen(
    core: MvAndroidCore,
    onOpenIdentity: () -> Unit,
    onRestoreBackup: () -> Unit,
    onOpenTelegram: () -> Unit,
    onOpenChannels: () -> Unit,
    onOpenAddMedia: () -> Unit,
    onDoneLibrary: () -> Unit,
) {
    val context = LocalContext.current
    val prefs = remember { context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE) }
    var hasIdentity by remember { mutableStateOf(false) }
    var hasTelegram by remember { mutableStateOf(false) }
    var hasMetaChannel by remember { mutableStateOf(false) }
    var hasStorageChannel by remember { mutableStateOf(false) }
    var hasConfirmedChannel by remember { mutableStateOf(false) }
    var hasRelease by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(true) }
    val backedUp = remember(hasIdentity) { prefs.getBoolean("identity_backed_up", false) }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching { hasIdentity = core.identityExists() }
            runCatching {
                hasTelegram = JSONObject(core.tgStatus()).optBoolean("authorized", false)
            }
            runCatching {
                val arr = JSONArray(core.channelList())
                val chs = (0 until arr.length()).map { arr.getJSONObject(it) }
                hasMetaChannel = chs.any { it.optString("kind") == "metadata" }
                hasStorageChannel = chs.any { it.optString("kind") == "storage" }
                hasConfirmedChannel = chs.any { it.optString("kind") == "storage" && it.optBoolean("verified") }
            }
            runCatching {
                hasRelease = JSONArray(core.libraryList()).length() > 0
            }
            withContext(Dispatchers.Main) { loading = false }
        }
    }

    val steps = remember(hasIdentity, backedUp, hasTelegram, hasMetaChannel, hasStorageChannel, hasConfirmedChannel, hasRelease) {
        MetaReviewHelper.buildSetupChecklist(
            hasIdentity = hasIdentity,
            backedUp = backedUp,
            hasTelegram = hasTelegram,
            hasMetadataChannel = hasMetaChannel,
            hasStorageChannel = hasStorageChannel,
            hasConfirmedChannel = hasConfirmedChannel,
            hasRelease = hasRelease,
            onOpenIdentity = onOpenIdentity,
            onOpenTelegram = onOpenTelegram,
            onOpenChannels = onOpenChannels,
            onOpenAddMedia = onOpenAddMedia,
        )
    }

    val nextAction: () -> Unit = {
        when {
            !hasIdentity -> onOpenIdentity()
            !hasTelegram -> onOpenTelegram()
            !hasStorageChannel || !hasMetaChannel -> onOpenChannels()
            else -> onDoneLibrary()
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp)
            .widthIn(max = 600.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Spacer(Modifier.height(12.dp))
        Icon(
            Icons.Outlined.Key,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.primary,
            modifier = Modifier.size(48.dp),
        )
        Text("MediaVault", style = MaterialTheme.typography.displaySmall)
        Text(
            stringResource(R.string.onboarding_body),
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )

        if (loading) {
            CircularProgressIndicator()
        } else {
            SetupChecklistCard(
                title = "Setup checklist",
                steps = steps,
                onContinueSetup = nextAction,
                continueLabel = if (!hasIdentity) "Create publisher identity" else "Continue setup",
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedButton(
                onClick = onRestoreBackup,
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp)
                    .testTag("onboarding_restore_backup"),
            ) { Text("Restore backup") }
            TextButton(
                onClick = onDoneLibrary,
                modifier = Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp)
                    .testTag("onboarding_get_started"),
            ) { Text("Open library") }
        }
    }
}

@Composable
fun IdentityScreen(
    core: MvAndroidCore,
    onDone: () -> Unit,
    startOnRestore: Boolean = false,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var info by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var okLine by remember { mutableStateOf<String?>(null) }
    var passphrase by remember { mutableStateOf("") }
    var showRestore by remember { mutableStateOf(startOnRestore) }
    var showRotationSection by remember { mutableStateOf(false) }
    var rotationStep by remember { mutableIntStateOf(0) } // unused while rotation publish is disabled
    var rotationStatementB64 by remember { mutableStateOf<String?>(null) }
    var pendingRestoreConfirm by remember { mutableStateOf<Pair<ByteArray, String>?>(null) }

    WindowSecureEffect(true)

    LaunchedEffect(startOnRestore) {
        if (!startOnRestore) {
            withContext(Dispatchers.IO) {
                runCatching {
                    if (core.identityExists()) JSONObject(core.identityShow()) else null
                }.onSuccess { loaded ->
                    withContext(Dispatchers.Main) { info = loaded }
                }
            }
        }
    }

    val pendingBackup = remember { mutableStateOf<ByteArray?>(null) }
    val saveBackup = rememberLauncherForActivityResult(
        ActivityResultContracts.CreateDocument("application/json"),
    ) { uri ->
        val data = pendingBackup.value
        if (uri != null && data != null) {
            scope.launch(Dispatchers.IO) {
                try {
                    val out = context.contentResolver.openOutputStream(uri)
                        ?: throw java.io.IOException("Unable to open output stream for selected backup destination.")
                    out.use { it.write(data) }
                    pendingBackup.value = null
                    context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE)
                        .edit().putBoolean("identity_backed_up", true).apply()
                    withContext(Dispatchers.Main) {
                        error = null
                        okLine = "Encrypted backup exported. Keep both this file and your passphrase safe."
                    }
                } catch (e: Exception) {
                    val detail = escapeJsonString(e.message ?: "backup write failed")
                    withContext(Dispatchers.Main) {
                        error = MvException("""{"code":"E_IO","kind":"runtime","detail":$detail,"retriable":false}""")
                    }
                }
            }
        }
    }

    val pickBackup = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) scope.launch(Dispatchers.IO) {
            try {
                val data = context.contentResolver.openInputStream(uri)?.use {
                    readBoundedBytes(it, maxBytes = 1_048_576)
                } ?: ByteArray(0)
                if (data.isEmpty()) {
                    throw MvException("""{"domain":"mv","code":"E_IO","kind":"usage","detail":"Selected backup file is empty or unreadable.","retriable":false}""")
                }
                val exists = runCatching { core.identityExists() }.getOrDefault(false)
                if (exists) {
                    withContext(Dispatchers.Main) {
                        pendingRestoreConfirm = data to passphrase
                    }
                    return@launch
                }
                val json = ffi { core.identityRestore(data, passphrase, confirmOverwrite = false) }
                context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE)
                    .edit().putBoolean("identity_backed_up", true).apply()
                withContext(Dispatchers.Main) {
                    info = JSONObject(json)
                    showRestore = false
                    okLine = "Identity restored."
                    error = null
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
            .padding(24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            if (showRestore) "Restore publisher identity" else "Publisher identity",
            style = MaterialTheme.typography.headlineSmall,
        )
        okLine?.let { InfoBanner(it, BannerTone.Ok) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }

        if (!showRestore) {
            if (info == null) {
                Text(
                    "Your Ed25519 publisher identity signs every release, catalog update, and discovery notice. Losing this key permanently ends signing control for this publisher ID.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Button(
                    enabled = !busy,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("create_identity_button"),
                    onClick = {
                        busy = true
                        scope.launch(Dispatchers.IO) {
                            try {
                                val json = ffi { core.identityCreate() }
                                withContext(Dispatchers.Main) {
                                    info = JSONObject(json)
                                    busy = false
                                    okLine = "Identity created. Export an encrypted backup right below."
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Create publisher identity") }
                TextButton(
                    onClick = { showRestore = true },
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text("Restore from backup instead") }
            }
        } else {
            OutlinedTextField(
                value = passphrase,
                onValueChange = { passphrase = it },
                label = { Text("Backup passphrase") },
                visualTransformation = PasswordVisualTransformation(),
                singleLine = true,
                modifier = Modifier.fillMaxWidth().testTag("restore_passphrase_input"),
            )
            Button(
                enabled = passphrase.isNotBlank() && !busy,
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("pick_backup_button"),
                onClick = { pickBackup.launch(arrayOf("application/json", "*/*")) },
            ) { Text("Choose backup file") }
            TextButton(
                onClick = { showRestore = false },
                modifier = Modifier.heightIn(min = 48.dp),
            ) { Text("Back to publisher identity") }
        }

        info?.let { i ->
            val pubId = i.optString("publisher_id")
            val fp = i.optString("fingerprint")
            ElevatedCard(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Publisher ID", style = MaterialTheme.typography.labelMedium)
                    Text(pubId, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("Fingerprint", style = MaterialTheme.typography.labelMedium)
                    Text(fp, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                    Text("Key rotations: ${i.optInt("key_history")}", style = tabularBodySmall())
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        TextButton(
                            onClick = { copyToClipboard(context, "Publisher ID", pubId) },
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) { Text("Copy ID") }
                        TextButton(
                            onClick = { copyToClipboard(context, "Fingerprint", fp) },
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) { Text("Copy fingerprint") }
                    }
                    HorizontalDivider()
                    Text("Encrypted backup", style = MaterialTheme.typography.titleSmall)
                    Text(
                        "Choose a strong passphrase to encrypt your backup file. MediaVault never stores your backup passphrase.",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    OutlinedTextField(
                        value = passphrase,
                        onValueChange = { passphrase = it },
                        label = { Text("Backup passphrase") },
                        visualTransformation = PasswordVisualTransformation(),
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth().testTag("backup_passphrase_input"),
                    )
                    val strengthLabel = when {
                        passphrase.isEmpty() -> null
                        passphrase.length < 8 -> "Weak passphrase (use at least 8 characters)" to MvColors.StatusFail
                        passphrase.length < 14 -> "Fair passphrase (14+ characters recommended)" to MvColors.StatusWarn
                        else -> "Strong passphrase" to MvColors.StatusOk
                    }
                    strengthLabel?.let { (msg, col) ->
                        Text(msg, style = MaterialTheme.typography.bodySmall, color = col)
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedButton(
                            enabled = passphrase.isNotEmpty() && !busy,
                            modifier = Modifier.heightIn(min = 48.dp).testTag("identity_backup_button"),
                            onClick = {
                                busy = true
                                error = null
                                scope.launch(Dispatchers.IO) {
                                    try {
                                        val bytes = ffi { core.identityBackup(passphrase) }
                                        withContext(Dispatchers.Main) {
                                            pendingBackup.value = bytes
                                            busy = false
                                            saveBackup.launch("identity-backup.json")
                                        }
                                    } catch (e: MvException) {
                                        withContext(Dispatchers.Main) { busy = false; error = e }
                                    }
                                }
                            },
                        ) { Text("Back up now") }
                        Button(
                            onClick = onDone,
                            modifier = Modifier.heightIn(min = 48.dp).testTag("identity_continue_button"),
                        ) { Text("Continue") }
                    }
                    HorizontalDivider()
                    TextButton(
                        onClick = { showRotationSection = !showRotationSection },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text(if (showRotationSection) "Hide key maintenance" else "Advanced key maintenance") }

                    if (showRotationSection) {
                        Text(
                            "Key rotation is disabled in this build until signed rotation statement publishing is available.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        val historyCount = i.optInt("key_history", 0)
                        if (historyCount > 0) {
                            OutlinedButton(
                                enabled = !busy,
                                modifier = Modifier.heightIn(min = 48.dp).testTag("identity_view_rotation_button"),
                                onClick = {
                                    busy = true
                                    scope.launch(Dispatchers.IO) {
                                        try {
                                            val stmt = ffi { core.identityRotationStatement((historyCount - 1).toLong()) }
                                            withContext(Dispatchers.Main) {
                                                busy = false
                                                rotationStatementB64 = stmt.takeIf { it.isNotBlank() }
                                            }
                                        } catch (e: MvException) {
                                            withContext(Dispatchers.Main) { busy = false; error = e }
                                        }
                                    }
                                },
                            ) { Text("Show latest rotation statement") }
                        }
                        if (!showRestore) {
                            TextButton(
                                onClick = { showRestore = true },
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) { Text("Restore another backup instead") }
                        }
                    }
                }
            }
        }

        rotationStatementB64?.let { stmt ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("Signed rotation statement", style = MaterialTheme.typography.titleSmall)
                    Text(
                        "Publish this rotation statement to your metadata channel so followers accept the new signing key.",
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Text(stmt, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace, maxLines = 4)
                    TextButton(
                        onClick = { copyToClipboard(context, "Rotation statement", stmt) },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Copy statement (base64)") }
                }
            }
        }
    }

    val restoreConfirm = pendingRestoreConfirm
    if (restoreConfirm != null) {
        ConfirmDialog(
            title = "Replace existing publisher identity?",
            body = "An identity already exists on this device. Replacing it permanently overwrites your current signing key unless you exported a backup first.",
            confirmText = "Overwrite identity",
            onConfirm = {
                pendingRestoreConfirm = null
                busy = true
                val (data, pw) = restoreConfirm
                scope.launch(Dispatchers.IO) {
                    try {
                        val json = ffi { core.identityRestore(data, pw, confirmOverwrite = true) }
                        context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE)
                            .edit().putBoolean("identity_backed_up", true).apply()
                        withContext(Dispatchers.Main) {
                            busy = false
                            info = JSONObject(json)
                            showRestore = false
                            okLine = "Identity restored."
                            error = null
                        }
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { busy = false; error = e }
                    }
                }
            },
            onDismiss = { pendingRestoreConfirm = null },
        )
    }
    if (rotationStep < 0) { /* rotation disabled until publish step exists (A8) */ }
}
