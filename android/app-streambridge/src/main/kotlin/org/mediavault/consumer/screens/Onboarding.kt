package org.mediavault.consumer.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import org.mediavault.consumer.R
import org.mediavault.consumer.StreamBridgeHelper
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

/**
 * SB-S1 Onboarding & Setup Checklist + SB-S2 Telegram sign-in.
 * Copy obeys StreamBridge policy (no channel-join / invite-link wording).
 */
@Composable
fun OnboardingScreen(
    core: SbAndroidCore,
    onSignIn: () -> Unit,
    onAddPublisher: () -> Unit,
    onDiscover: () -> Unit,
    onDone: () -> Unit,
) {
    var checking by remember { mutableStateOf(true) }
    var signedIn by remember { mutableStateOf(false) }
    var publisherCount by remember { mutableIntStateOf(0) }
    var hasCatalog by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            val authorized = runCatching {
                JSONObject(ffi { core.tgStatus() }).optBoolean("authorized")
            }.getOrDefault(false)
            val pubs = runCatching {
                JSONArray(ffi { core.publisherList() }).length()
            }.getOrDefault(0)
            val entries = runCatching {
                JSONObject(ffi { core.cacheStatus() }).optLong("catalog_entries", 0L) > 0L
            }.getOrDefault(false)
            withContext(Dispatchers.Main) {
                signedIn = authorized
                publisherCount = pubs
                hasCatalog = entries
                checking = false
            }
        }
    }

    val steps = remember(signedIn, publisherCount, hasCatalog) {
        listOf(
            ChecklistStep(
                id = "tg",
                label = "Sign in to Telegram",
                done = signedIn,
                detail = if (signedIn) {
                    "Session saved locally on this device."
                } else {
                    "Needed only for reading synced catalogs and streaming video parts."
                },
                actionLabel = "Sign in",
                onAction = onSignIn,
            ),
            ChecklistStep(
                id = "pub",
                label = "Add a publisher",
                done = publisherCount > 0,
                detail = if (publisherCount > 0) {
                    "$publisherCount verified publisher(s) added."
                } else {
                    "Import an exported code, QR, file, or URL shared by your publisher."
                },
                actionLabel = "Add",
                onAction = onAddPublisher,
            ),
            ChecklistStep(
                id = "sync",
                label = "Check for updates",
                done = hasCatalog,
                detail = if (hasCatalog) {
                    "Catalog titles are synced and ready offline."
                } else {
                    "Fetch signed manifests from your added publishers."
                },
                actionLabel = "Discover",
                onAction = onDiscover,
            ),
        )
    }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Spacer(Modifier.height(12.dp))
        Text(stringResource(R.string.app_name), style = MaterialTheme.typography.displaySmall)
        Text(
            stringResource(R.string.onboarding_tagline),
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
        )
        if (checking) {
            CircularProgressIndicator()
        } else {
            SetupChecklistCard(
                title = "Setup checklist",
                steps = steps,
                onContinueSetup = when {
                    !signedIn -> onSignIn
                    publisherCount == 0 -> onAddPublisher
                    !hasCatalog -> onDiscover
                    else -> null
                },
                continueLabel = when {
                    !signedIn -> "Sign in to Telegram"
                    publisherCount == 0 -> "Add first publisher"
                    else -> "Open Discover"
                },
            )
            Button(
                onClick = onDone,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .testTag(if (signedIn || publisherCount > 0) "start_browsing_button" else "onboarding_skip_button"),
            ) {
                Text(if (signedIn && publisherCount > 0) "Open Library" else "Browse later (offline)")
            }
        }
    }
}

@Composable
fun TelegramSignInScreen(core: SbAndroidCore, onDone: () -> Unit) {
    // S2 / P0.3: block screenshots/screen-share while entering Telegram credentials
    WindowSecureEffect(enabled = true)

    val scope = rememberCoroutineScope()
    var step by remember { mutableIntStateOf(0) }
    var apiId by remember { mutableStateOf("") }
    var apiHash by remember { mutableStateOf("") }
    // Review 3.0 §5: credential-state management (replace / remove, blank hash keeps saved secret).
    var replacing by remember { mutableStateOf(false) }
    var hashSaved by remember { mutableStateOf(false) }
    var confirmRemoveCredentials by remember { mutableStateOf(false) }
    var phone by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var doneLine by remember { mutableStateOf<String?>(null) }
    var authorized by remember { mutableStateOf(false) }
    var resendSeconds by remember { mutableIntStateOf(0) }

    LaunchedEffect(resendSeconds) {
        if (resendSeconds > 0) {
            delay(1000L)
            resendSeconds -= 1
        }
    }

    BackHandler(enabled = step in 1..3 && !busy) {
        error = null
        doneLine = null
        step -= 1
    }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            // §5.2: hydrate saved api_id / credential state from the typed
            // snapshot (no transport construction, no network).
            val snap = runCatching { core.telegramSettingsSnapshot() }.getOrNull()
            withContext(Dispatchers.Main) {
                if (snap != null && snap.sessionState != "not_configured") {
                    apiId = snap.apiId.takeIf { it != 0L }?.toString().orEmpty()
                    hashSaved = snap.apiHashConfigured
                }
            }
            // Follow-up audit §5.1: the SAFE SNAPSHOT is the authority for
            // whether credentials are configured. Live tgStatus() is only a
            // reachability/authorization signal — a temporary outage must
            // never send the user back to a blank credential form.
            val status = runCatching {
                JSONObject(ffi { core.tgStatus() })
            }
            val isAuth = status.getOrNull()?.optBoolean("authorized", false) == true
            val snapshotConfigured = snap != null && snap.sessionState != "not_configured"
            withContext(Dispatchers.Main) {
                authorized = isAuth
                when {
                    isAuth -> {
                        step = 4
                        doneLine = "Telegram connected. Your session stays on this device."
                    }
                    snapshotConfigured -> {
                        step = 1
                        doneLine = if (status.isSuccess) {
                            "API credentials saved" +
                                (snap?.apiId?.takeIf { it != 0L }?.let { " (api_id $it)" } ?: "") +
                                ". Sign in to activate the session."
                        } else {
                            "Credentials saved — Telegram status unavailable (network unreachable?). " +
                                "Sign in will retry the connection; Replace API credentials is available below."
                        }
                    }
                    else -> {
                        step = 0
                    }
                }
            }
        }
    }

    fun requestLoginCode() {
        val cleanPhone = StreamBridgeHelper.normalizePhoneNumber(phone)
        if (cleanPhone.trimStart('+').length < 5) {
            error = MvException(
                """{"domain":"mv","code":"E_PHONE","kind":"usage","detail":"Enter a valid international phone number (for example +15551234567).","retriable":false}"""
            )
            return
        }
        busy = true
        error = null
        doneLine = null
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
                        authorized = true
                        doneLine = "Signed in. Session active."
                        step = 4
                    } else {
                        resendSeconds = 60
                        doneLine = "Verification code requested for $cleanPhone. Check your Telegram app's official Telegram chat first (SMS is secondary)."
                        step = 2
                    }
                }
            } catch (e: MvException) {
                val floodWait = StreamBridgeHelper.parseFloodWaitSeconds(e.detail)
                withContext(Dispatchers.Main) {
                    busy = false
                    if (floodWait != null && floodWait > 0) {
                        resendSeconds = floodWait.coerceAtMost(3600L).toInt()
                    }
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
        Text(
            stringResource(R.string.signin_privacy_note),
            style = MaterialTheme.typography.bodyMedium,
        )
        if (authorized && step < 4) {
            InfoBanner("A Telegram session is already active on this device.", BannerTone.Ok)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(
                    enabled = !busy,
                    onClick = {
                        busy = true
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.tgLogout() }
                                withContext(Dispatchers.Main) {
                                    authorized = false
                                    busy = false
                                    doneLine = "Signed out."
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_logout_button"),
                ) {
                    Text("Sign out")
                }
                TextButton(
                    onClick = onDone,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("tg_keep_session_button"),
                ) {
                    Text("Done")
                }
            }
        }
        Text(
            "Step ${(step + 1).coerceAtMost(3)} of 3",
            style = tabularLabelMedium(),
        )
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
        doneLine?.let { InfoBanner(it, BannerTone.Ok) }
        when (step) {
            0 -> {
                Text(
                    if (replacing) {
                        "Replace API credentials. Leave the api_hash field empty to keep the saved API hash."
                    } else {
                        "Register an app at my.telegram.org (API development tools), then enter api_id and api_hash below."
                    },
                    style = MaterialTheme.typography.bodyMedium,
                )
                if (replacing && hashSaved) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("API hash: saved (masked)", style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                        StatusChip("Saved", MvColors.StatusOk)
                    }
                }
                OutlinedTextField(
                    value = apiId,
                    onValueChange = { apiId = it.filter { ch -> ch.isDigit() } },
                    label = { Text("api_id (number)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_api_id"),
                )
                OutlinedTextField(
                    value = apiHash,
                    onValueChange = { apiHash = it },
                    label = { Text(if (replacing && hashSaved) "api_hash (leave empty to keep saved)" else "api_hash") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_api_hash"),
                )
                Button(
                    enabled = apiId.toLongOrNull() != null &&
                        (apiHash.isNotBlank() || (replacing && hashSaved)) && !busy,
                    onClick = {
                        val parsedId = apiId.trim().toLongOrNull() ?: return@Button
                        busy = true
                        error = null
                        doneLine = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                if (replacing) {
                                    // §5.2: blank hash preserves the stored secret.
                                    ffi { core.tgUpdateCredentials(parsedId, apiHash.trim()) }
                                    withContext(Dispatchers.Main) {
                                        busy = false
                                        replacing = false
                                        hashSaved = true
                                        doneLine = "API credentials updated."
                                        step = 1
                                    }
                                } else {
                                    ffi { core.tgSetup(parsedId, apiHash.trim()) }
                                    withContext(Dispatchers.Main) {
                                        busy = false
                                        hashSaved = true
                                        step = 1
                                    }
                                }
                            } catch (e: MvException) {
                                // §5.2: never clear saved credentials on failure.
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_tg_continue"),
                ) {
                    Text(if (replacing) "Save credentials" else "Continue")
                }
                if (replacing) {
                    TextButton(
                        enabled = !busy,
                        onClick = { replacing = false; apiHash = "" },
                        modifier = Modifier.heightIn(min = 48.dp),
                    ) { Text("Cancel") }
                }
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
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_phone"),
                )
                Button(
                    enabled = phone.isNotBlank() && resendSeconds == 0 && !busy,
                    onClick = { requestLoginCode() },
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).testTag("sb_tg_send_code"),
                ) {
                    Text(
                        if (resendSeconds > 0) "Wait ${resendSeconds}s" else "Send code"
                    )
                }
                TextButton(
                    enabled = !busy,
                    onClick = {
                        error = null; doneLine = null
                        // §5.2: editing saved credentials = replace flow.
                        replacing = true
                        apiHash = ""
                        step = 0
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_change_api"),
                ) {
                    Text("Replace API credentials")
                }
            }
            2 -> {
                Text(
                    "Enter the verification code sent to your Telegram app or phone.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                OutlinedTextField(
                    value = code,
                    onValueChange = { code = it },
                    label = { Text("Login code") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_code"),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        enabled = code.isNotBlank() && !busy,
                        onClick = {
                            busy = true
                            error = null
                            scope.launch(Dispatchers.IO) {
                                try {
                                    val nextStep = ffi { core.tgSignIn(code.trim()) }
                                    val needsPw = nextStep.equals("PasswordRequired", ignoreCase = true) ||
                                        nextStep.contains("PasswordRequired")
                                    withContext(Dispatchers.Main) {
                                        busy = false
                                        if (needsPw) {
                                            step = 3
                                        } else {
                                            authorized = true
                                            doneLine = "Signed in. Session saved."
                                            step = 4
                                        }
                                    }
                                } catch (e: MvException) {
                                    withContext(Dispatchers.Main) { busy = false; error = e }
                                }
                            }
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_signin"),
                    ) {
                        Text("Sign in")
                    }
                    OutlinedButton(
                        enabled = resendSeconds == 0 && !busy && phone.isNotBlank(),
                        onClick = { requestLoginCode() },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_resend_code"),
                    ) {
                        Text(if (resendSeconds > 0) "Resend in ${resendSeconds}s" else "Resend code")
                    }
                }
                TextButton(
                    enabled = !busy,
                    onClick = { error = null; doneLine = null; code = ""; step = 1 },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_change_phone"),
                ) {
                    Text("Change phone number")
                }
            }
            3 -> {
                OutlinedTextField(
                    value = password,
                    onValueChange = { password = it },
                    label = { Text("Two-factor password") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_2fa"),
                )
                Button(
                    enabled = password.isNotBlank() && !busy,
                    onClick = {
                        busy = true
                        error = null
                        scope.launch(Dispatchers.IO) {
                            try {
                                ffi { core.tgCheckPassword(password) }
                                withContext(Dispatchers.Main) {
                                    busy = false
                                    authorized = true
                                    doneLine = "Signed in. Session saved."
                                    step = 4
                                }
                            } catch (e: MvException) {
                                withContext(Dispatchers.Main) { busy = false; error = e }
                            }
                        }
                    },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_verify_pw"),
                ) {
                    Text("Verify password")
                }
            }
            4 -> {
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text("Telegram session", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                            StatusChip("Connected", MvColors.StatusOk)
                        }
                        Text(
                            "api_id ${apiId.ifBlank { "—" }} • API hash saved (masked)",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                Button(
                    onClick = onDone,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_done"),
                ) {
                    Text("Done — add a publisher")
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TextButton(
                        enabled = !busy,
                        onClick = {
                            replacing = true
                            apiHash = ""
                            step = 0
                        },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_replace_credentials"),
                    ) { Text("Replace API credentials") }
                    TextButton(
                        enabled = !busy,
                        onClick = { confirmRemoveCredentials = true },
                        modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_remove_credentials"),
                    ) { Text("Remove saved API credentials", color = MaterialTheme.colorScheme.error) }
                }
            }
        }
        if (busy) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        }
    }

    if (confirmRemoveCredentials) {
        ConfirmDialog(
            title = "Remove saved API credentials?",
            body = "Signs out, deletes the local Telegram session and clears api_id/api_hash from this device. Catalog syncing and playback require credentials and a session.",
            confirmText = "Remove credentials",
            onConfirm = {
                confirmRemoveCredentials = false
                busy = true
                error = null
                scope.launch(Dispatchers.IO) {
                    // Follow-up audit §5.2: never claim removal unless Rust
                    // confirms success; on failure keep the previous state.
                    val result = runCatching { ffi { core.tgClearCredentials() } }
                    withContext(Dispatchers.Main) {
                        busy = false
                        result
                            .onSuccess {
                                authorized = false
                                apiId = ""
                                apiHash = ""
                                hashSaved = false
                                replacing = false
                                doneLine = "API credentials removed."
                                step = 0
                            }
                            .onFailure { e ->
                                error = (e as? MvException) ?: MvException(
                                    """{"domain":"mv","code":"E_REMOVE","kind":"runtime","detail":"Removing credentials failed (config write or session removal).","retriable":true}"""
                                )
                            }
                    }
                }
            },
            onDismiss = { confirmRemoveCredentials = false },
        )
    }
}

