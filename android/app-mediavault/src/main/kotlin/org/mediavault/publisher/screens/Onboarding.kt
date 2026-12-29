package org.mediavault.publisher.screens

import android.app.Activity
import android.view.WindowManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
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
 * MV-S1 Onboarding (with live checklist badges), MV-S2 Identity create,
 * MV-S3 Backup/Restore/Rotate (Section C.1).
 *
 * Security fixes:
 * - B-9: Removed hardcoded "mediavault-local" fallback passphrase; backup
 *   always requires a user-entered passphrase with >=8 char warning.
 * - B-14: Wired identity rotation with double confirmation + signed statement copy.
 * - B-15: FLAG_SECURE applied via DisposableEffect (set on enter, cleared on exit).
 */
@Composable
fun OnboardingScreen(
    core: MvAndroidCore,
    onDoneIdentity: () -> Unit,
    onRestoreBackup: () -> Unit,
    onDoneLibrary: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var started by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var hasIdentity by remember { mutableStateOf(false) }
    var hasTelegram by remember { mutableStateOf(false) }
    var hasChannels by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            runCatching { hasIdentity = core.identityExists() }
            runCatching {
                val tg = JSONObject(core.tgStatus())
                hasTelegram = tg.optBoolean("authorized", false)
            }
            runCatching {
                hasChannels = JSONArray(core.channelList()).length() > 0
            }
        }
    }

    Column(
        Modifier
            .fillMaxSize()
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text("MediaVault", style = MaterialTheme.typography.displaySmall)
        Spacer(Modifier.height(12.dp))
        Text(
            "Publish your media to your own Telegram storage. Local encryption. You keep the keys.",
            style = MaterialTheme.typography.bodyLarge,
        )
        Spacer(Modifier.height(16.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            StatusChip(
                if (hasIdentity) "Identity ✓" else "Identity",
                if (hasIdentity) MvColors.StatusOk else MvColors.StatusNeutral,
            )
            StatusChip(
                if (hasTelegram) "Telegram ✓" else "Telegram",
                if (hasTelegram) MvColors.StatusOk else MvColors.StatusNeutral,
            )
            StatusChip(
                if (hasChannels) "Channels ✓" else "Channels",
                if (hasChannels) MvColors.StatusOk else MvColors.StatusNeutral,
            )
        }
        Spacer(Modifier.height(24.dp))
        if (started) CircularProgressIndicator()
        Button(
            enabled = !started,
            modifier = Modifier.heightIn(min = 48.dp).testTag("onboarding_get_started"),
            onClick = {
                started = true
                error = null
                scope.launch(Dispatchers.IO) {
                    try {
                        val has = ffi { core.identityExists() }
                        withContext(Dispatchers.Main) {
                            started = false
                            if (has) onDoneLibrary() else onDoneIdentity()
                        }
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) {
                            started = false
                            error = e
                        }
                    }
                }
            },
        ) { Text("Get started") }
        TextButton(
            onClick = onRestoreBackup,
            modifier = Modifier.heightIn(min = 48.dp).testTag("onboarding_restore_backup"),
        ) { Text("I have a publisher backup") }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable) }
    }
}

@Composable
fun IdentityScreen(core: MvAndroidCore, onDone: () -> Unit, startOnRestore: Boolean = false) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var info by remember { mutableStateOf<JSONObject?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var okLine by remember { mutableStateOf<String?>(null) }
    var passphrase by remember { mutableStateOf("") }
    var showRestore by remember { mutableStateOf(startOnRestore) }
    var rotationStep by remember { mutableStateOf(0) } // 0 idle, 1 confirm, 2 final confirm
    var rotationStatementB64 by remember { mutableStateOf<String?>(null) }

    // FLAG_SECURE scoped to this credential screen (S2)
    DisposableEffect(context) {
        val window = (context as? Activity)?.window
        window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose {
            window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
    }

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

    // Backup → SAF CreateDocument with the user-chosen passphrase bytes
    val pendingBackup = remember { mutableStateOf<ByteArray?>(null) }
    val saveBackup = rememberLauncherForActivityResult(
        ActivityResultContracts.CreateDocument("application/json"),
    ) { uri ->
        val data = pendingBackup.value
        if (uri != null && data != null) {
            scope.launch(Dispatchers.IO) {
                try {
                    context.contentResolver.openOutputStream(uri)?.use { it.write(data) }
                    pendingBackup.value = null
                    context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE)
                        .edit().putBoolean("identity_backed_up", true).apply()
                    withContext(Dispatchers.Main) {
                        error = null
                        okLine = "Encrypted backup saved."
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
                val data = context.contentResolver.openInputStream(uri)?.use { it.readBytes() } ?: ByteArray(0)
                if (data.isEmpty()) {
                    throw MvException("""{"domain":"mv","code":"E_IO","kind":"usage","detail":"Selected backup file is empty or unreadable.","retriable":false}""")
                }
                val json = ffi { core.identityRestore(data, passphrase) }
                withContext(Dispatchers.Main) {
                    info = JSONObject(json)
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
            .padding(24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            if (showRestore) "Restore publisher identity" else "Publisher identity",
            style = MaterialTheme.typography.headlineSmall,
        )
        okLine?.let { InfoBanner(it, BannerTone.Ok) }
        error?.let { ErrorCard(it.headline, it.detail, it.retriable) }

        if (!showRestore) {
            if (info == null) {
                Text("This ID signs everything you publish. Back it up.", style = MaterialTheme.typography.bodyMedium)
                Button(
                    enabled = !busy,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("create_identity_button"),
                    onClick = {
                        busy = true
                        scope.launch(Dispatchers.IO) {
                            try {
                                val json = ffi { core.identityCreate() }
                                withContext(Dispatchers.Main) {
                                    info = JSONObject(json)
                                    busy = false
                                    okLine = "Identity created. Choose a passphrase and back it up now."
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                ) { Text("Create publisher") }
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
                modifier = Modifier.fillMaxWidth().testTag("restore_passphrase_input"),
            )
            Button(
                enabled = passphrase.isNotBlank() && !busy,
                modifier = Modifier.heightIn(min = 48.dp).testTag("pick_backup_button"),
                onClick = { pickBackup.launch(arrayOf("application/json", "*/*")) },
            ) { Text("Choose backup file") }
            TextButton(
                onClick = { showRestore = false },
                modifier = Modifier.heightIn(min = 48.dp),
            ) { Text("Back to publisher identity") }
        }

        info?.let { i ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("publisher_id = ${i.optString("publisher_id")}", style = MaterialTheme.typography.bodyMedium)
                    Text("fingerprint  = ${i.optString("fingerprint")}", style = MaterialTheme.typography.bodyMedium)
                    Text("key history  = ${i.optInt("key_history")} rotation(s)", style = MaterialTheme.typography.bodySmall)
                    Spacer(Modifier.height(4.dp))
                    // B-9: require explicit user-entered passphrase before backup (NO default fallback!)
                    OutlinedTextField(
                        value = passphrase,
                        onValueChange = { passphrase = it },
                        label = { Text("Backup passphrase (required)") },
                        visualTransformation = PasswordVisualTransformation(),
                        modifier = Modifier.fillMaxWidth().testTag("backup_passphrase_input"),
                    )
                    if (passphrase.isNotEmpty() && passphrase.length < 8) {
                        Text(
                            "Warning: passphrases shorter than 8 characters are weak.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MvColors.StatusWarn,
                        )
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(
                            onClick = onDone,
                            modifier = Modifier.heightIn(min = 48.dp).testTag("identity_continue_button"),
                        ) { Text("Continue") }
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
                    }
                    HorizontalDivider(Modifier.padding(vertical = 8.dp))
                    // B-14: identity rotation (double confirmation)
                    OutlinedButton(
                        enabled = !busy,
                        modifier = Modifier.heightIn(min = 48.dp).testTag("identity_rotate_button"),
                        onClick = { rotationStep = 1 },
                    ) { Text("Rotate signing key") }
                    if (!showRestore) {
                        TextButton(
                            onClick = { showRestore = true },
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) { Text("Restore from backup instead") }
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
                    Text(stmt, style = MaterialTheme.typography.bodySmall, maxLines = 4)
                    TextButton(
                        onClick = { copyToClipboard(context, "Rotation statement", stmt) },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Copy statement (base64)") }
                }
            }
        }
    }

    if (rotationStep == 1) {
        ConfirmDialog(
            title = "Rotate publisher signing key?",
            body = "Rotating generates a new Ed25519 key and a signed statement that must be published to your metadata channel.",
            confirmText = "Continue",
            onConfirm = { rotationStep = 2 },
            onDismiss = { rotationStep = 0 },
        )
    } else if (rotationStep == 2) {
        ConfirmDialog(
            title = "Confirm key rotation",
            body = "Make sure you have a current backup. Proceed with rotating your signing key now?",
            confirmText = "Rotate now",
            onConfirm = {
                rotationStep = 0
                busy = true
                scope.launch(Dispatchers.IO) {
                    try {
                        val obj = JSONObject(ffi { core.identityRotate() })
                        withContext(Dispatchers.Main) {
                            busy = false
                            info = obj.optJSONObject("identity") ?: info
                            rotationStatementB64 = obj.optString("statement_b64").takeIf { it.isNotBlank() }
                            okLine = "Key rotated. Back up your identity again and publish the signed statement."
                        }
                    } catch (e: MvException) {
                        withContext(Dispatchers.Main) { busy = false; error = e }
                    }
                }
            },
            onDismiss = { rotationStep = 0 },
        )
    }
}
