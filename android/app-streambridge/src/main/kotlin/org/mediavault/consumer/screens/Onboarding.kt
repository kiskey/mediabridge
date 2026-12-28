package org.mediavault.consumer.screens

import android.app.Activity
import android.view.WindowManager
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.mediavault.consumer.R
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

/**
 * SB-S1 Onboarding and SB-S2 Telegram sign-in (same staged FFI flow as the
 * publisher, separate session file). Copy NEVER mentions joining channels or
 * invite links (§0.2 / acceptance A4, R1).
 */
@Composable
fun OnboardingScreen(core: SbAndroidCore, onSignIn: () -> Unit, onDone: () -> Unit) {
    var checking by remember { mutableStateOf(true) }
    var signedIn by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            val authorized = try {
                val st = JSONObject(ffi { core.tgStatus() })
                st.optBoolean("authorized")
            } catch (_: MvException) {
                false
            }
            withContext(Dispatchers.Main) {
                signedIn = authorized
                checking = false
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
        Text(stringResource(R.string.app_name), style = MaterialTheme.typography.displaySmall)
        Spacer(Modifier.height(12.dp))
        Text(
            stringResource(R.string.onboarding_tagline),
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(24.dp))
        when {
            checking -> CircularProgressIndicator()
            signedIn -> Button(
                onClick = onDone,
                modifier = Modifier
                    .heightIn(min = 48.dp)
                    .testTag("start_browsing_button"),
            ) {
                Text("Start browsing")
            }
            else -> Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button(
                    onClick = onSignIn,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("onboarding_signin_button"),
                ) {
                    Text("Sign in to Telegram")
                }
                TextButton(
                    onClick = onDone,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("onboarding_skip_button"),
                ) {
                    Text("Browse later")
                }
            }
        }
    }
}

@Composable
fun TelegramSignInScreen(core: SbAndroidCore, onDone: () -> Unit) {
    val context = LocalContext.current
    // S2 / B-15: block screenshots/screen-share while entering Telegram credentials
    DisposableEffect(context) {
        val window = (context as? Activity)?.window
        window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose { window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE) }
    }

    val scope = rememberCoroutineScope()
    var step by remember { mutableIntStateOf(0) }
    var apiId by remember { mutableStateOf("") }
    var apiHash by remember { mutableStateOf("") }
    var phone by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<MvException?>(null) }
    var doneLine by remember { mutableStateOf<String?>(null) }
    var authorized by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        withContext(Dispatchers.IO) {
            val isAuth = try {
                JSONObject(ffi { core.tgStatus() }).optBoolean("authorized")
            } catch (_: MvException) {
                false
            }
            withContext(Dispatchers.Main) { authorized = isAuth }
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
            style = MaterialTheme.typography.labelMedium,
        )
        error?.let { ErrorCard(it.headline, it.detail, it.retriable, onRetry = { error = null }) }
        doneLine?.let { InfoBanner(it, BannerTone.Ok) }
        when (step) {
            0 -> {
                Text(
                    "Create an app at my.telegram.org, then enter the api_id and api_hash here.",
                    style = MaterialTheme.typography.bodyMedium,
                )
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
                    label = { Text("api_hash") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_api_hash"),
                )
                Button(
                    enabled = apiId.toLongOrNull() != null && apiHash.isNotBlank() && !busy,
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
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_continue"),
                ) {
                    Text("Continue")
                }
            }
            1 -> {
                OutlinedTextField(
                    value = phone,
                    onValueChange = { phone = it },
                    label = { Text("Phone number (+…)") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_phone"),
                )
                Button(
                    enabled = phone.isNotBlank() && !busy,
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
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_send_code"),
                ) {
                    Text("Send code")
                }
            }
            2 -> {
                OutlinedTextField(
                    value = code,
                    onValueChange = { code = it },
                    label = { Text("Login code") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().testTag("sb_tg_code"),
                )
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
                Button(
                    onClick = onDone,
                    modifier = Modifier.heightIn(min = 48.dp).testTag("sb_tg_done"),
                ) {
                    Text("Done — add a publisher")
                }
            }
        }
        if (busy) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        }
    }
}
