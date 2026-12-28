package org.mediavault.publisher

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.VideoLibrary
import androidx.compose.material.icons.filled.Work
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.navigation.NavController
import androidx.navigation.compose.*
import org.mediavault.publisher.screens.*
import org.mediavault.shared.MvColors
import org.mediavault.shared.MvTheme

/**
 * Single-activity Compose Navigation shell (Library / Jobs / Settings).
 * Handles `mediavault://job/{id}` deep links (B-24) and pops onboarding off
 * the back stack once completed (B-27).
 */
class MainActivity : ComponentActivity() {
    private val pendingDeepLink = mutableStateOf<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        pendingDeepLink.value = parseJobDeepLink(intent)
        val app = application as MvApp
        setContent {
            MvTheme(MvColors.MediaVaultAccent) {
                MvRoot(
                    app = app,
                    deepLinkJobId = pendingDeepLink.value,
                    onDeepLinkConsumed = { pendingDeepLink.value = null },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        pendingDeepLink.value = parseJobDeepLink(intent)
    }

    private fun parseJobDeepLink(intent: Intent?): String? {
        val data = intent?.data ?: return null
        if (data.scheme != "mediavault" || data.host != "job") return null
        val id = data.lastPathSegment?.takeIf { it.isNotBlank() } ?: return null
        return id
    }
}

@Composable
fun MvRoot(
    app: MvApp,
    deepLinkJobId: String?,
    onDeepLinkConsumed: () -> Unit,
) {
    val nav = rememberNavController()
    val backStack by nav.currentBackStackEntryAsState()
    val route = backStack?.destination?.route ?: "library"
    val showBottom = route in listOf("library", "jobs", "settings")

    LaunchedEffect(deepLinkJobId) {
        if (!deepLinkJobId.isNullOrBlank()) {
            nav.navigate("job/$deepLinkJobId") {
                launchSingleTop = true
            }
            onDeepLinkConsumed()
        }
    }

    Scaffold(
        bottomBar = {
            if (showBottom) {
                NavigationBar {
                    NavigationBarItem(
                        selected = route == "library",
                        onClick = { nav.navigateTab("library") },
                        icon = { Icon(Icons.Default.VideoLibrary, contentDescription = "Library") },
                        label = { Text("Library") },
                        modifier = Modifier.testTag("nav_library"),
                    )
                    NavigationBarItem(
                        selected = route == "jobs",
                        onClick = { nav.navigateTab("jobs") },
                        icon = { Icon(Icons.Default.Work, contentDescription = "Jobs") },
                        label = { Text("Jobs") },
                        modifier = Modifier.testTag("nav_jobs"),
                    )
                    NavigationBarItem(
                        selected = route == "settings",
                        onClick = { nav.navigateTab("settings") },
                        icon = { Icon(Icons.Default.Settings, contentDescription = "Settings") },
                        label = { Text("Settings") },
                        modifier = Modifier.testTag("nav_settings"),
                    )
                }
            }
        },
    ) { padding ->
        NavHost(
            navController = nav,
            startDestination = "onboarding",
            modifier = Modifier.padding(padding),
        ) {
            composable("onboarding") {
                OnboardingScreen(
                    core = app.core,
                    onDoneIdentity = { nav.navigate("identity") },
                    onRestoreBackup = { nav.navigate("identity/restore") },
                    onDoneLibrary = { nav.enterLibrary() },
                )
            }
            composable("identity") {
                IdentityScreen(app.core, onDone = { nav.enterLibrary() })
            }
            composable("identity/restore") {
                IdentityScreen(app.core, onDone = { nav.enterLibrary() }, startOnRestore = true)
            }
            composable("telegram") {
                TelegramSignInScreen(app.core, onDone = { nav.popBackStack() })
            }
            composable("channels") {
                ChannelsScreen(app.core)
            }
            composable("library") {
                LibraryScreen(
                    core = app.core,
                    onAddMedia = { nav.navigate("add") },
                    onOpenRelease = { rid -> nav.navigate("release/$rid") },
                    onOpenIdentity = { nav.navigate("identity") },
                    onOpenSettings = { nav.navigateTab("settings") },
                )
            }
            composable("release/{id}") { entry ->
                ReleaseDetailScreen(
                    core = app.core,
                    releaseId = entry.arguments?.getString("id") ?: "",
                    onBack = { nav.popBackStack() },
                    onOpenJob = { rid -> nav.navigate("job/$rid") },
                )
            }
            composable("add") {
                AddMediaScreen(
                    core = app.core,
                    onStaged = { nav.navigateTab("jobs") },
                    onPublishNow = { rid ->
                        nav.navigate("job/$rid?autostart=true") {
                            popUpTo("library") { inclusive = false }
                        }
                    },
                )
            }
            composable("jobs") {
                JobsScreen(app.core, onOpen = { nav.navigate("job/$it") })
            }
            composable("job/{id}?autostart={autostart}") { entry ->
                val rid = entry.arguments?.getString("id") ?: ""
                val autostart = entry.arguments?.getString("autostart") == "true"
                JobDetailScreen(app.core, rid, autoStart = autostart)
            }
            composable("job/{id}") { entry ->
                JobDetailScreen(app.core, entry.arguments?.getString("id") ?: "")
            }
            composable("nostr") {
                NostrScreen(app.core)
            }
            composable("staging") {
                StagingScreen(app.core)
            }
            composable("doctor") {
                DoctorScreen(app.core)
            }
            composable("settings") {
                SettingsScreen(
                    core = app.core,
                    onIdentity = { nav.navigate("identity") },
                    onTelegram = { nav.navigate("telegram") },
                    onChannels = { nav.navigate("channels") },
                    onNostr = { nav.navigate("nostr") },
                    onStaging = { nav.navigate("staging") },
                    onDoctor = { nav.navigate("doctor") },
                )
            }
        }
    }
}

private fun NavController.enterLibrary() {
    navigate("library") {
        popUpTo("onboarding") { inclusive = true }
        launchSingleTop = true
    }
}

private fun NavController.navigateTab(route: String) {
    navigate(route) {
        popUpTo("library") { saveState = true }
        launchSingleTop = true
        restoreState = true
    }
}
