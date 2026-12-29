package org.mediavault.consumer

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
import androidx.compose.material.icons.filled.Explore
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.VideoLibrary
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import androidx.navigation.NavController
import androidx.navigation.NavType
import androidx.navigation.compose.*
import androidx.navigation.navArgument
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mediavault.consumer.screens.*
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.*

/**
 * Single-activity Compose Navigation shell (Library / Discover / Settings).
 * Observes [CoreInitCoordinator] off the main thread (P0.1), uses adaptive
 * NavigationBar / NavigationRail (P2.9), reconciles [ServeService] truth on startup,
 * and handles `streambridge://title/{id}` & `streambridge://import?d=...` deep links.
 */
class MainActivity : ComponentActivity() {
    private val pendingDeepLink = MutableStateFlow<SbDeepLink?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        parseDeepLink(intent)?.let { pendingDeepLink.value = it }
        val app = application as SbApp

        setContent {
            val initState by app.coordinator.state.collectAsStateWithLifecycle()
            MvTheme(MvColors.StreamBridgeAccent) {
                when (val s = initState) {
                    is CoreInitState.NotStarted ->
                        StartupLoadingScreen("StreamBridge", "Preparing startup…")
                    is CoreInitState.Initializing ->
                        StartupLoadingScreen("StreamBridge", s.stage)
                    is CoreInitState.Error ->
                        StartupErrorScreen(
                            appName = "StreamBridge",
                            error = s.error,
                            onRetry = { app.coordinator.retry() },
                        )
                    is CoreInitState.Ready ->
                        SbRoot(
                            core = s.core,
                            deepLinkFlow = pendingDeepLink,
                            onConsumeDeepLink = { pendingDeepLink.value = null },
                        )
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        parseDeepLink(intent)?.let { pendingDeepLink.value = it }
    }

    private fun parseDeepLink(intent: Intent?): SbDeepLink? {
        val uri = intent?.data ?: return null
        return StreamBridgeHelper.parseDeepLinkUri(
            scheme = uri.scheme,
            host = uri.host,
            pathSegments = uri.pathSegments.orEmpty(),
            dParam = uri.getQueryParameter("d"),
            codeParam = uri.getQueryParameter("code"),
            idParam = uri.getQueryParameter("id"),
        )
    }
}

@Composable
fun SbRoot(
    core: SbAndroidCore,
    deepLinkFlow: MutableStateFlow<SbDeepLink?>,
    onConsumeDeepLink: () -> Unit,
) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val nav = rememberNavController()
    val backStack by nav.currentBackStackEntryAsState()
    val route = backStack?.destination?.route ?: "library"
    // Review 3.0 §4.1: Settings stays the selected tab while a child page
    // (settings/...) is open.
    val showTopNav = route in listOf("library", "discover", "settings") || route.startsWith("settings/")

    val prefs = remember { context.getSharedPreferences("sb_ui", Activity.MODE_PRIVATE) }
    val discoverVm: DiscoverViewModel = viewModel()
    val libraryVm: SbLibraryViewModel = viewModel()
    val snackbarHostState = remember { SnackbarHostState() }
    val uiScope = rememberCoroutineScope()

    var importPrefill by remember { mutableStateOf("") }
    val pendingLink by deepLinkFlow.collectAsStateWithLifecycle()

    // Review 3.0 §10.1 (P0): the start destination comes ONLY from the local
    // persisted onboarding preference. Never call tgStatus()/publisherList()
    // (or any FFI that may connect the Telegram transport) during composition —
    // account/publisher status is loaded asynchronously after the first frame.
    val startDestination = remember {
        val dismissed = prefs.getBoolean("onboarding_completed", false)
        if (dismissed) "library" else "onboarding"
    }

    // Reconcile persisted local-server preference against engine truth off main thread (P0.5)
    LaunchedEffect(core) {
        withContext(Dispatchers.IO) {
            ServeService.reconcileOnStartup(context, core)
        }
    }

    LaunchedEffect(pendingLink) {
        val link = pendingLink ?: return@LaunchedEffect
        when (link) {
            is SbDeepLink.OpenTitle -> {
                nav.navigate("title/${Uri.encode(link.titleId)}") {
                    launchSingleTop = true
                }
            }
            is SbDeepLink.ImportPublisher -> {
                importPrefill = link.payload
                nav.navigate("import") {
                    launchSingleTop = true
                }
            }
        }
        onConsumeDeepLink()
    }

    val destinations = remember {
        listOf(
            TopNavDestination("library", "Library", Icons.Default.VideoLibrary, "nav_library"),
            TopNavDestination("discover", "Discover", Icons.Default.Explore, "nav_discover"),
            TopNavDestination("settings", "Settings", Icons.Default.Settings, "nav_settings"),
        )
    }

    fun openPlayer(kind: String, playId: String, releaseId: String) {
        val encodedRel = Uri.encode(releaseId.ifBlank { "_" })
        nav.navigate("player/${Uri.encode(kind)}/${Uri.encode(playId)}/$encodedRel")
    }

    AdaptiveAppScaffold(
        destinations = destinations,
        currentRoute = route,
        showNavigation = showTopNav,
        onNavigate = { target -> nav.navigateTab(target) },
        snackbarHost = { SnackbarHost(snackbarHostState) },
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
                        onSignIn = { nav.navigate("settings/telegram") },
                        onAddPublisher = {
                            importPrefill = ""
                            nav.navigate("import")
                        },
                        onDiscover = {
                            prefs.edit().putBoolean("onboarding_completed", true).apply()
                            nav.navigateTab("discover")
                        },
                        onDone = {
                            prefs.edit().putBoolean("onboarding_completed", true).apply()
                            nav.navigate("library") {
                                popUpTo("onboarding") { inclusive = true }
                                launchSingleTop = true
                            }
                        },
                    )
                }
                composable("settings/telegram") {
                    TelegramSignInScreen(
                        core = core,
                        onDone = {
                            val popped = nav.popBackStack()
                            if (!popped) {
                                nav.navigate("discover") {
                                    popUpTo("onboarding") { inclusive = true }
                                    launchSingleTop = true
                                }
                            }
                        },
                    )
                }
                composable("library") {
                    LibraryScreen(
                        core = core,
                        viewModel = libraryVm,
                        onOpenTitle = { id -> nav.navigate("title/${Uri.encode(id)}") },
                        onOpenDiscover = { nav.navigateTab("discover") },
                        onPlay = { kind, playId, rid -> openPlayer(kind, playId, rid) },
                    )
                }
                composable("discover") {
                    DiscoverScreen(
                        core = core,
                        viewModel = discoverVm,
                        onAddPublisher = {
                            importPrefill = ""
                            nav.navigate("import")
                        },
                    )
                }
                composable("import") {
                    ImportScreen(
                        core = core,
                        initialPayload = importPrefill,
                        onImported = { displayName, pid ->
                            importPrefill = ""
                            prefs.edit().putBoolean("onboarding_completed", true).apply()
                            discoverVm.refreshPublishers(core)
                            discoverVm.setStatusBanner("Imported $displayName ($pid) — signature verified.")
                            if (!nav.popBackStack()) {
                                nav.navigate("discover") { launchSingleTop = true }
                            }
                            uiScope.launch {
                                val res = snackbarHostState.showSnackbar(
                                    message = "Imported $displayName (Signature verified)",
                                    actionLabel = "Check now",
                                    duration = SnackbarDuration.Long,
                                )
                                if (res == SnackbarResult.ActionPerformed) {
                                    discoverVm.checkNow(core, prefs)
                                    nav.navigateTab("discover")
                                }
                            }
                        },
                    )
                }
                composable(
                    route = "title/{id}",
                    arguments = listOf(navArgument("id") { type = NavType.StringType }),
                ) { entry ->
                    val id = Uri.decode(entry.arguments?.getString("id") ?: "")
                    TitleDetailScreen(
                        core = core,
                        titleId = id,
                        onPlay = { kind, playId, rid -> openPlayer(kind, playId, rid) },
                    )
                }
                composable(
                    route = "player/{kind}/{id}/{releaseId}",
                    arguments = listOf(
                        navArgument("kind") { type = NavType.StringType },
                        navArgument("id") { type = NavType.StringType },
                        navArgument("releaseId") { type = NavType.StringType },
                    ),
                ) { entry ->
                    val kind = Uri.decode(entry.arguments?.getString("kind") ?: "movie")
                    val id = Uri.decode(entry.arguments?.getString("id") ?: "")
                    val rawRid = Uri.decode(entry.arguments?.getString("releaseId") ?: "_")
                    val releaseId = if (rawRid == "_") "" else rawRid
                    PlayerScreen(
                        core = core,
                        kind = kind,
                        id = id,
                        releaseId = releaseId,
                        onOpenStremio = { nav.navigate("settings/stremio") },
                        onOpenDiagnostics = { nav.navigate("settings/doctor") },
                        onSwitchRelease = { nextRid ->
                            val enc = Uri.encode(nextRid.ifBlank { "_" })
                            nav.navigate("player/${Uri.encode(kind)}/${Uri.encode(id)}/$enc") {
                                popUpTo("player/{kind}/{id}/{releaseId}") { inclusive = true }
                            }
                        },
                    )
                }
                // Review 3.0 §4: configuration routes live under Settings.
                composable("settings/stremio") {
                    StremioScreen(core)
                }
                composable("settings/doctor") {
                    DiagnosticsScreen(core)
                }
                composable("settings/cache") {
                    CacheScreen(core)
                }
                composable("settings/nostr") {
                    SbNostrDirectoryScreen(core)
                }
                composable("settings") {
                    SettingsScreen(
                        core = core,
                        onTelegram = { nav.navigate("settings/telegram") },
                        onImport = { nav.navigate("discover") },
                        onStremio = { nav.navigate("settings/stremio") },
                        onCache = { nav.navigate("settings/cache") },
                        onNostrDirectory = { nav.navigate("settings/nostr") },
                        onDoctor = { nav.navigate("settings/doctor") },
                    )
                }
            }
        }
    }
}

private fun NavController.navigateTab(route: String) {
    navigate(route) {
        popUpTo("library") { saveState = true }
        launchSingleTop = true
        restoreState = true
    }
}

