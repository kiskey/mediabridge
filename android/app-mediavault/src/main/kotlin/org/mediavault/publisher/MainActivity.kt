package org.mediavault.publisher

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.VideoLibrary
import androidx.compose.material.icons.filled.Work
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.navigation.NavController
import androidx.navigation.NavType
import androidx.navigation.compose.*
import androidx.navigation.navArgument
import org.mediavault.core.MvAndroidCore
import org.mediavault.publisher.screens.*
import org.mediavault.shared.*

/**
 * Single-activity Compose Navigation shell (Library / Jobs / Settings).
 * Observes [CoreInitCoordinator] off the main thread (P0.1), uses adaptive
 * NavigationBar / NavigationRail (P2.9), and handles `mediavault://job/{id}` deep links.
 */
class MainActivity : ComponentActivity() {
    private val pendingDeepLink = mutableStateOf<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        pendingDeepLink.value = parseJobDeepLink(intent)
        val app = application as MvApp

        setContent {
            val initState by app.coordinator.state.collectAsStateWithLifecycle()
            MvTheme(MvColors.MediaVaultAccent) {
                when (val s = initState) {
                    is CoreInitState.NotStarted ->
                        StartupLoadingScreen("MediaVault", "Preparing startup…")
                    is CoreInitState.Initializing ->
                        StartupLoadingScreen("MediaVault", s.stage)
                    is CoreInitState.Error ->
                        StartupErrorScreen(
                            appName = "MediaVault",
                            error = s.error,
                            onRetry = { app.coordinator.retry() },
                        )
                    is CoreInitState.Ready ->
                        MvRoot(
                            core = s.core,
                            deepLinkJobId = pendingDeepLink.value,
                            onDeepLinkConsumed = { pendingDeepLink.value = null },
                        )
                }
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
        return data.lastPathSegment?.takeIf { it.isNotBlank() }
    }
}

@Composable
fun MvRoot(
    core: MvAndroidCore,
    deepLinkJobId: String?,
    onDeepLinkConsumed: () -> Unit,
) {
    val context = LocalContext.current
    val nav = rememberNavController()
    val backStack by nav.currentBackStackEntryAsState()
    val route = backStack?.destination?.route ?: "library"
    // Review 3.0 §4.1: Settings stays the selected tab while a child page
    // (settings/...) is open.
    val showTopNav = route in listOf("library", "jobs", "settings") || route.startsWith("settings/")

    val prefs = remember { context.getSharedPreferences("mv_ui", Activity.MODE_PRIVATE) }
    // Review 3.0 §10.1 (P0): navigation state comes ONLY from the persisted
    // onboarding preference — no FFI (even the cheap identityExists()) during
    // composition. Identity/account status refreshes asynchronously on screens.
    val startDestination = remember {
        val dismissed = prefs.getBoolean("onboarding_completed", false)
        if (dismissed) "library" else "onboarding"
    }

    LaunchedEffect(deepLinkJobId) {
        if (!deepLinkJobId.isNullOrBlank()) {
            nav.navigate("job/${Uri.encode(deepLinkJobId)}") {
                launchSingleTop = true
            }
            onDeepLinkConsumed()
        }
    }

    val destinations = remember {
        listOf(
            TopNavDestination("library", "Library", Icons.Default.VideoLibrary, "nav_library"),
            TopNavDestination("jobs", "Jobs", Icons.Default.Work, "nav_jobs"),
            TopNavDestination("settings", "Settings", Icons.Default.Settings, "nav_settings"),
        )
    }

    AdaptiveAppScaffold(
        destinations = destinations,
        currentRoute = route,
        showNavigation = showTopNav,
        onNavigate = { target -> nav.navigateTab(target) },
    ) { padding ->
        Box(
            Modifier
                .fillMaxSize()
                .padding(padding),
        ) {
            NavHost(
                navController = nav,
                startDestination = startDestination,
            ) {
                composable("onboarding") {
                    OnboardingScreen(
                        core = core,
                        onOpenIdentity = { nav.navigate("settings/identity") },
                        onRestoreBackup = { nav.navigate("settings/identity/restore") },
                        onOpenTelegram = { nav.navigate("settings/telegram") },
                        onOpenChannels = { nav.navigate("settings/channels") },
                        onOpenAddMedia = { nav.navigate("add") },
                        onDoneLibrary = {
                            prefs.edit().putBoolean("onboarding_completed", true).apply()
                            nav.enterLibrary()
                        },
                    )
                }
                // Review 3.0 §4: ALL configuration/account routes live under
                // the Settings navigation graph (settings/...), never as
                // second top-level destinations.
                composable("settings/identity") {
                    IdentityScreen(
                        core = core,
                        onDone = {
                            prefs.edit().putBoolean("onboarding_completed", true).apply()
                            if (!nav.popBackStack()) nav.enterLibrary()
                        },
                    )
                }
                composable("settings/identity/restore") {
                    IdentityScreen(
                        core = core,
                        onDone = {
                            prefs.edit().putBoolean("onboarding_completed", true).apply()
                            nav.enterLibrary()
                        },
                        startOnRestore = true,
                    )
                }
                composable("settings/telegram") {
                    TelegramSignInScreen(core = core, onDone = { nav.popBackStack() })
                }
                composable("settings/channels") {
                    ChannelsScreen(core = core)
                }
                composable("library") {
                    LibraryScreen(
                        core = core,
                        onAddMedia = { nav.navigate("add") },
                        onOpenRelease = { rid -> nav.navigate("release/${Uri.encode(rid)}") },
                        // §4.1: contextual warnings open the Settings child page.
                        onOpenIdentity = { nav.navigate("settings/identity") },
                        onOpenTelegram = { nav.navigate("settings/telegram") },
                        onOpenChannels = { nav.navigate("settings/channels") },
                        onOpenJob = { rid -> nav.navigate("job/${Uri.encode(rid)}") },
                        onOpenSettings = { nav.navigateTab("settings") },
                    )
                }
                composable(
                    route = "release/{id}",
                    arguments = listOf(navArgument("id") { type = NavType.StringType }),
                ) { entry ->
                    ReleaseDetailScreen(
                        core = core,
                        releaseId = Uri.decode(entry.arguments?.getString("id") ?: ""),
                        onBack = { nav.popBackStack() },
                        onOpenJob = { rid -> nav.navigate("job/${Uri.encode(rid)}") },
                    )
                }
                composable("add") {
                    AddMediaScreen(
                        core = core,
                        onOpenTelegram = { nav.navigate("settings/telegram") },
                        onOpenChannels = { nav.navigate("settings/channels") },
                        onOpenIdentity = { nav.navigate("settings/identity") },
                        onOpenSettings = { nav.navigateTab("settings") },
                        onStaged = { nav.navigateTab("jobs") },
                        onPublishNow = { rid ->
                            nav.navigate("job/${Uri.encode(rid)}?autostart=true") {
                                popUpTo("library") { inclusive = false }
                            }
                        },
                    )
                }
                composable("jobs") {
                    JobsScreen(core = core, onOpen = { nav.navigate("job/${Uri.encode(it)}") })
                }
                composable(
                    route = "job/{id}?autostart={autostart}",
                    arguments = listOf(
                        navArgument("id") { type = NavType.StringType },
                        navArgument("autostart") {
                            type = NavType.StringType
                            defaultValue = "false"
                        },
                    ),
                ) { entry ->
                    val rid = Uri.decode(entry.arguments?.getString("id") ?: "")
                    val autostart = entry.arguments?.getString("autostart") == "true"
                    JobDetailScreen(
                        core = core,
                        releaseId = rid,
                        autoStart = autostart,
                        onBack = { nav.popBackStack() },
                        onBackToLibrary = { nav.enterLibrary() },
                    )
                }
                composable(
                    route = "job/{id}",
                    arguments = listOf(navArgument("id") { type = NavType.StringType }),
                ) { entry ->
                    JobDetailScreen(
                        core = core,
                        releaseId = Uri.decode(entry.arguments?.getString("id") ?: ""),
                        onBack = { nav.popBackStack() },
                        onBackToLibrary = { nav.enterLibrary() },
                    )
                }
                composable("settings/nostr") {
                    NostrScreen(core = core)
                }
                composable("settings/staging") {
                    StagingScreen(core = core)
                }
                composable("settings/doctor") {
                    DoctorScreen(core = core)
                }
                composable("settings") {
                    SettingsScreen(
                        core = core,
                        onIdentity = { nav.navigate("settings/identity") },
                        onTelegram = { nav.navigate("settings/telegram") },
                        onChannels = { nav.navigate("settings/channels") },
                        onNostr = { nav.navigate("settings/nostr") },
                        onStaging = { nav.navigate("settings/staging") },
                        onDoctor = { nav.navigate("settings/doctor") },
                    )
                }
            }
        }
    }
}

private fun NavController.enterLibrary() {
    navigate("library") {
        popUpTo(0) { inclusive = true }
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

