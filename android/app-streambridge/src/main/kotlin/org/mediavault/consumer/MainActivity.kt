package org.mediavault.consumer

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Explore
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.VideoLibrary
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.navigation.NavType
import androidx.navigation.compose.*
import androidx.navigation.navArgument
import kotlinx.coroutines.flow.MutableStateFlow
import org.mediavault.consumer.screens.*
import org.mediavault.core.SbAndroidCore
import org.mediavault.shared.MvColors
import org.mediavault.shared.MvException
import org.mediavault.shared.MvTheme
import org.mediavault.shared.StartupErrorScreen

/** Deep-link actions parsed from `streambridge://title/{id}` and `streambridge://import?d=...`. */
sealed interface SbDeepLink {
    data class OpenTitle(val titleId: String) : SbDeepLink
    data class ImportPublisher(val payload: String) : SbDeepLink
}

/** B.2 navigation: bottom bar Library / Discover / Settings; player is a
 *  full-screen route; back from the player returns to Title detail. */
class MainActivity : ComponentActivity() {
    private val pendingDeepLink = MutableStateFlow<SbDeepLink?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        parseDeepLink(intent)?.let { pendingDeepLink.value = it }
        val app = application as SbApp
        setContent {
            MvTheme(MvColors.StreamBridgeAccent) {
                var retryToken by remember { mutableIntStateOf(0) }
                val core = remember(retryToken) { app.core ?: app.ensureInitialized() }
                if (core == null) {
                    val err = app.initError ?: MvException(
                        """{"domain":"mv","code":"E_INIT","kind":"runtime","detail":"StreamBridgeCore not initialized","retriable":true}"""
                    )
                    StartupErrorScreen(
                        appName = "StreamBridge",
                        error = err,
                        onRetry = {
                            app.ensureInitialized()
                            retryToken++
                        },
                    )
                } else {
                    SbRoot(
                        core = core,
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
        if (uri.scheme != "streambridge") return null
        return when (uri.host) {
            "title" -> {
                val id = uri.pathSegments.firstOrNull()?.takeIf { it.isNotBlank() }
                    ?: uri.getQueryParameter("id")?.takeIf { it.isNotBlank() }
                id?.let { SbDeepLink.OpenTitle(it) }
            }
            "import" -> {
                val payload = uri.getQueryParameter("d")?.takeIf { it.isNotBlank() }
                    ?: uri.getQueryParameter("code")?.takeIf { it.isNotBlank() }
                SbDeepLink.ImportPublisher(payload.orEmpty())
            }
            else -> null
        }
    }
}

@Composable
fun SbRoot(
    core: SbAndroidCore,
    deepLinkFlow: MutableStateFlow<SbDeepLink?>,
    onConsumeDeepLink: () -> Unit,
) {
    val nav = rememberNavController()
    val backStack by nav.currentBackStackEntryAsState()
    val route = backStack?.destination?.route ?: "library"
    val showBottom = route in listOf("library", "discover", "settings")
    var importPrefill by remember { mutableStateOf("") }
    val pendingLink by deepLinkFlow.collectAsState()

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

    Scaffold(
        bottomBar = {
            if (showBottom) {
                NavigationBar {
                    NavigationBarItem(
                        selected = route == "library",
                        onClick = { nav.navigateTop("library") },
                        icon = { Icon(Icons.Default.VideoLibrary, contentDescription = "Library") },
                        label = { Text("Library") },
                        modifier = Modifier.testTag("nav_library"),
                    )
                    NavigationBarItem(
                        selected = route == "discover",
                        onClick = { nav.navigateTop("discover") },
                        icon = { Icon(Icons.Default.Explore, contentDescription = "Discover") },
                        label = { Text("Discover") },
                        modifier = Modifier.testTag("nav_discover"),
                    )
                    NavigationBarItem(
                        selected = route == "settings",
                        onClick = { nav.navigateTop("settings") },
                        icon = { Icon(Icons.Default.Settings, contentDescription = "Settings") },
                        label = { Text("Settings") },
                        modifier = Modifier.testTag("nav_settings"),
                    )
                }
            }
        }
    ) { padding ->
        NavHost(
            navController = nav,
            startDestination = "onboarding",
            modifier = Modifier.padding(padding),
        ) {
            composable("onboarding") {
                OnboardingScreen(
                    core = core,
                    onSignIn = { nav.navigate("telegram") },
                    onDone = {
                        // Pop onboarding so back never returns to it (B-27)
                        nav.navigate("library") {
                            popUpTo("onboarding") { inclusive = true }
                            launchSingleTop = true
                        }
                    },
                )
            }
            composable("telegram") {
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
                    onOpenTitle = { id -> nav.navigate("title/${Uri.encode(id)}") },
                    onOpenDiscover = { nav.navigateTop("discover") },
                )
            }
            composable("discover") {
                DiscoverScreen(
                    core = core,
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
                    onDone = {
                        importPrefill = ""
                        nav.popBackStack()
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
                    onPlay = { kind, playId ->
                        nav.navigate(
                            "player/${Uri.encode(kind)}/${Uri.encode(playId)}"
                        )
                    },
                )
            }
            composable(
                route = "player/{kind}/{id}",
                arguments = listOf(
                    navArgument("kind") { type = NavType.StringType },
                    navArgument("id") { type = NavType.StringType },
                ),
            ) { entry ->
                val kind = Uri.decode(entry.arguments?.getString("kind") ?: "movie")
                val id = Uri.decode(entry.arguments?.getString("id") ?: "")
                PlayerScreen(
                    core = core,
                    kind = kind,
                    id = id,
                    onOpenStremio = { nav.navigate("stremio") },
                )
            }
            composable("stremio") {
                StremioScreen(core)
            }
            composable("doctor") {
                DiagnosticsScreen(core)
            }
            composable("cache") {
                CacheScreen(core)
            }
            composable("settings") {
                SettingsScreen(
                    core = core,
                    onTelegram = { nav.navigate("telegram") },
                    onImport = { nav.navigate("discover") },
                    onStremio = { nav.navigate("stremio") },
                    onCache = { nav.navigate("cache") },
                    onDoctor = { nav.navigate("doctor") },
                )
            }
        }
    }
}

private fun androidx.navigation.NavController.navigateTop(route: String) {
    navigate(route) {
        popUpTo("library") { saveState = true }
        launchSingleTop = true
        restoreState = true
    }
}
