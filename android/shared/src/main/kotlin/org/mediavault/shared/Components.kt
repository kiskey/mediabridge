package org.mediavault.shared

import android.app.Activity
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.view.WindowManager
import android.widget.Toast
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.RadioButtonUnchecked
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.util.Locale

private val clipboardHandler = Handler(Looper.getMainLooper())
private var pendingClearToken: Runnable? = null

fun formatBytes(bytes: Long): String {
    if (bytes < 0L) return "0 B"
    if (bytes < 1024L) return "$bytes B"
    val kib = bytes / 1024.0
    if (kib < 1024.0) return String.format(Locale.US, "%.1f KiB", kib)
    val mib = kib / 1024.0
    if (mib < 1024.0) return String.format(Locale.US, "%.1f MiB", mib)
    return String.format(Locale.US, "%.2f GiB", mib / 1024.0)
}

fun formatDuration(seconds: Long): String {
    if (seconds <= 0L) return "0s"
    val h = seconds / 3600
    val m = (seconds % 3600) / 60
    val s = seconds % 60
    return when {
        h > 0 -> "${h}h ${m}m"
        m > 0 -> "${m}m ${s}s"
        else -> "${s}s"
    }
}

/**
 * Reads up to [maxBytes] from [input] cleanly in chunks without unbounded readBytes().
 * Throws [MvException] with code E_TOO_LARGE if exceeded.
 */
fun readBoundedBytes(input: InputStream, maxBytes: Int = 1_048_576): ByteArray {
    val out = ByteArrayOutputStream()
    val buf = ByteArray(8192)
    var total = 0
    while (true) {
        val n = input.read(buf)
        if (n <= 0) break
        total += n
        if (total > maxBytes) {
            throw MvException(
                """{"domain":"mv","code":"E_TOO_LARGE","kind":"usage","detail":"Selected file exceeds the ${formatBytes(maxBytes.toLong())} limit.","retriable":false}"""
            )
        }
        out.write(buf, 0, n)
    }
    return out.toByteArray()
}

/**
 * Copy helper enforcing secret redaction & 60-second automatic clipboard clearing (P0.3).
 */
fun copyToClipboard(
    context: Context,
    label: String,
    text: String,
    allowSensitive: Boolean = false,
) {
    if (!allowSensitive && ConfigSecretCodec.containsSecretLiteral(text)) {
        Toast.makeText(context, "Refused to copy credential secret", Toast.LENGTH_SHORT).show()
        return
    }
    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    val clip = ClipData.newPlainText(label, text).apply {
        if (allowSensitive && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
            }
        }
    }
    cm.setPrimaryClip(clip)
    Toast.makeText(context, "$label copied (auto-clears in 60s)", Toast.LENGTH_SHORT).show()

    pendingClearToken?.let { clipboardHandler.removeCallbacks(it) }
    val clearTask = Runnable {
        runCatching {
            val currentText = cm.primaryClip?.getItemAt(0)?.text?.toString()
            if (currentText == text) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    cm.clearPrimaryClip()
                } else {
                    cm.setPrimaryClip(ClipData.newPlainText("", ""))
                }
            }
        }
    }
    pendingClearToken = clearTask
    clipboardHandler.postDelayed(clearTask, 60_000L)
}

/**
 * Scoped FLAG_SECURE window modifier: prevents screenshots and recent-apps
 * thumbnails while [enabled] is true, and restores cleanly on dispose.
 */
@Composable
fun WindowSecureEffect(enabled: Boolean) {
    val context = LocalContext.current
    DisposableEffect(context, enabled) {
        val window = (context as? Activity)?.window
        if (enabled) {
            window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        onDispose {
            if (enabled) {
                window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
        }
    }
}

@Composable
fun StatusChip(text: String, color: Color = MvColors.StatusNeutral) {
    Surface(
        shape = MaterialTheme.shapes.small,
        color = color.copy(alpha = 0.14f),
        modifier = Modifier.semantics { contentDescription = "Status: $text" },
    ) {
        Text(
            text,
            color = color,
            style = MaterialTheme.typography.labelSmall,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
        )
    }
}

/** Inline banner for retriable problems, warnings, or confirmation notices. */
@Composable
fun InfoBanner(
    text: String,
    tone: BannerTone = BannerTone.Info,
    action: (() -> Unit)? = null,
    actionText: String = "Retry",
) {
    val color = when (tone) {
        BannerTone.Info -> MvColors.StatusBusy
        BannerTone.Warn -> MvColors.StatusWarn
        BannerTone.Error -> MvColors.StatusFail
        BannerTone.Ok -> MvColors.StatusOk
    }
    Surface(shape = MaterialTheme.shapes.medium, color = color.copy(alpha = 0.10f)) {
        Row(
            Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text,
                style = MaterialTheme.typography.bodyMedium,
                color = color,
                modifier = Modifier.weight(1f),
                maxLines = 4,
                overflow = TextOverflow.Ellipsis,
            )
            if (action != null) {
                TextButton(
                    onClick = action,
                    modifier = Modifier
                        .heightIn(min = 48.dp)
                        .testTag("banner_action_button"),
                ) {
                    Text(actionText)
                }
            }
        }
    }
}

enum class BannerTone { Info, Warn, Error, Ok }

/** Error card with expandable "Technical details" + secret-safe clipboard copy. */
@Composable
fun ErrorCard(
    headline: String,
    detail: String,
    retriable: Boolean,
    onRetry: (() -> Unit)? = null,
) {
    var expanded by remember { mutableStateOf(false) }
    val ctx = LocalContext.current
    val safeDetail = remember(detail) {
        if (ConfigSecretCodec.containsSecretLiteral(detail)) ConfigSecretCodec.redactTomlForDisplay(detail) else detail
    }
    Card(Modifier.fillMaxWidth().testTag("error_card")) {
        Column(Modifier.padding(16.dp)) {
            Text(
                headline,
                style = MaterialTheme.typography.titleSmall,
                color = MaterialTheme.colorScheme.error,
            )
            Spacer(Modifier.height(4.dp))
            Row(verticalAlignment = Alignment.CenterVertically) {
                TextButton(
                    onClick = { expanded = !expanded },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("toggle_error_detail"),
                ) {
                    Text(if (expanded) "Hide technical details" else "Technical details")
                }
                if (retriable && onRetry != null) {
                    Spacer(Modifier.width(8.dp))
                    TextButton(
                        onClick = onRetry,
                        modifier = Modifier.heightIn(min = 48.dp).testTag("error_retry_button"),
                    ) {
                        Text("Retry")
                    }
                }
            }
            if (expanded) {
                Text(
                    safeDetail,
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 12,
                    overflow = TextOverflow.Ellipsis,
                )
                TextButton(
                    onClick = { copyToClipboard(ctx, "Technical detail", safeDetail, allowSensitive = false) },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("copy_error_detail_button"),
                ) {
                    Text("Copy technical detail")
                }
            }
        }
    }
}

/** Empty state with clear message and optional primary action. */
@Composable
fun EmptyState(text: String, actionText: String?, onAction: (() -> Unit)? = null) {
    Column(
        Modifier
            .fillMaxWidth()
            .padding(32.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text,
            style = MaterialTheme.typography.bodyLarge,
            textAlign = TextAlign.Center,
        )
        if (actionText != null && onAction != null) {
            Spacer(Modifier.height(16.dp))
            Button(
                onClick = onAction,
                modifier = Modifier.heightIn(min = 48.dp).testTag("empty_state_action"),
            ) {
                Text(actionText)
            }
        }
    }
}

/** Determinate progress with tabular numeric byte/part labels — never fake percentages. */
@Composable
fun DeterminateProgress(done: Long, total: Long, label: String) {
    Column(Modifier.fillMaxWidth()) {
        if (total > 0) {
            LinearProgressIndicator(
                progress = { (done.toDouble() / total).coerceIn(0.0, 1.0).toFloat() },
                modifier = Modifier
                    .fillMaxWidth()
                    .height(6.dp),
            )
        } else {
            LinearProgressIndicator(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(6.dp),
            )
        }
        Spacer(Modifier.height(4.dp))
        Text(label, style = tabularLabelSmall())
    }
}

/** Two-line list row with trailing chip and >=48dp touch target. */
@Composable
fun ListRow(
    title: String,
    subtitle: String,
    chip: String?,
    chipColor: Color = MvColors.StatusNeutral,
    onClick: (() -> Unit)? = null,
) {
    val mod = if (onClick != null) {
        Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 10.dp)
    } else {
        Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .padding(horizontal = 16.dp, vertical = 10.dp)
    }
    Row(mod, verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(
                title,
                style = MaterialTheme.typography.bodyLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (subtitle.isNotBlank()) {
                Text(
                    subtitle,
                    style = tabularBodySmall(),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (chip != null) {
            Spacer(Modifier.width(8.dp))
            StatusChip(chip, chipColor)
        }
    }
}

/** Confirmation dialog with the specific object named. */
@Composable
fun ConfirmDialog(
    title: String,
    body: String,
    confirmText: String,
    onConfirm: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = { Text(body) },
        confirmButton = {
            TextButton(
                onClick = onConfirm,
                modifier = Modifier.heightIn(min = 48.dp).testTag("dialog_confirm_button"),
            ) {
                Text(confirmText, color = MaterialTheme.colorScheme.error)
            }
        },
        dismissButton = {
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.heightIn(min = 48.dp).testTag("dialog_cancel_button"),
            ) {
                Text("Cancel")
            }
        },
    )
}

/** Non-blocking branded loading view rendered while Rust core initializes off the main thread (P0.1). */
@Composable
fun StartupLoadingScreen(appName: String, stage: String) {
    Surface(modifier = Modifier.fillMaxSize()) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .safeDrawingPadding()
                .padding(32.dp),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            CircularProgressIndicator(modifier = Modifier.testTag("startup_loading_indicator"))
            Spacer(Modifier.height(20.dp))
            Text(appName, style = MaterialTheme.typography.headlineMedium)
            Spacer(Modifier.height(8.dp))
            Text(
                stage,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        }
    }
}

/** Shown instead of crashing the process when the native core fails to initialize. */
@Composable
fun StartupErrorScreen(
    appName: String,
    error: MvException,
    onRetry: () -> Unit,
) {
    Surface(modifier = Modifier.fillMaxSize()) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .safeDrawingPadding()
                .padding(24.dp),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(
                "$appName couldn't start",
                style = MaterialTheme.typography.headlineSmall,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.height(12.dp))
            ErrorCard(
                headline = error.headline,
                detail = buildString {
                    if (error.code.isNotBlank()) append("[${error.code}] ")
                    append(error.detail.ifBlank { error.json })
                },
                retriable = true,
                onRetry = onRetry,
            )
            Spacer(Modifier.height(16.dp))
            Button(
                onClick = onRetry,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .testTag("startup_retry_button"),
            ) {
                Text("Retry startup")
            }
        }
    }
}

data class ChecklistStep(
    val id: String,
    val label: String,
    val done: Boolean,
    val detail: String,
    val actionLabel: String? = null,
    val onAction: (() -> Unit)? = null,
)

@Composable
fun SetupChecklistCard(
    title: String,
    steps: List<ChecklistStep>,
    onContinueSetup: (() -> Unit)? = null,
    continueLabel: String = "Continue setup",
) {
    val completed = steps.count { it.done }
    if (steps.isEmpty()) return
    ElevatedCard(Modifier.fillMaxWidth().testTag("setup_checklist_card")) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(title, style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                StatusChip(
                    "$completed / ${steps.size}",
                    if (completed == steps.size) MvColors.StatusOk else MvColors.StatusWarn,
                )
            }
            steps.forEach { step ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = if (step.done) Icons.Outlined.CheckCircle else Icons.Outlined.RadioButtonUnchecked,
                        contentDescription = if (step.done) "${step.label} complete" else "${step.label} pending",
                        tint = if (step.done) MvColors.StatusOk else MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.width(10.dp))
                    Column(Modifier.weight(1f)) {
                        Text(step.label, style = MaterialTheme.typography.bodyMedium)
                        Text(
                            step.detail,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (!step.done && step.actionLabel != null && step.onAction != null) {
                        TextButton(
                            onClick = step.onAction,
                            modifier = Modifier.heightIn(min = 48.dp),
                        ) {
                            Text(step.actionLabel)
                        }
                    }
                }
            }
            if (completed < steps.size && onContinueSetup != null) {
                Button(
                    onClick = onContinueSetup,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .testTag("continue_setup_button"),
                ) {
                    Text(continueLabel)
                }
            }
        }
    }
}

data class TopNavDestination(
    val route: String,
    val label: String,
    val icon: ImageVector,
    val testTag: String,
)

/**
 * Adaptive navigation container (P2.9): uses NavigationBar on compact width (<600dp)
 * and NavigationRail on medium/expanded widths (tablets/foldables).
 */
@Composable
fun AdaptiveAppScaffold(
    destinations: List<TopNavDestination>,
    currentRoute: String,
    showNavigation: Boolean,
    onNavigate: (String) -> Unit,
    snackbarHost: @Composable () -> Unit = {},
    content: @Composable (PaddingValues) -> Unit,
) {
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val useRail = showNavigation && maxWidth >= 600.dp
        if (useRail) {
            Scaffold(
                contentWindowInsets = WindowInsets.safeDrawing,
                snackbarHost = snackbarHost,
            ) { padding ->
                Row(
                    Modifier
                        .fillMaxSize()
                        .padding(padding),
                ) {
                    NavigationRail {
                        Spacer(Modifier.height(12.dp))
                        destinations.forEach { dest ->
                            NavigationRailItem(
                                selected = currentRoute == dest.route,
                                onClick = { onNavigate(dest.route) },
                                icon = { Icon(dest.icon, contentDescription = dest.label) },
                                label = { Text(dest.label) },
                                modifier = Modifier.testTag(dest.testTag),
                            )
                        }
                    }
                    Box(Modifier.weight(1f).fillMaxHeight()) {
                        content(PaddingValues(0.dp))
                    }
                }
            }
        } else {
            Scaffold(
                contentWindowInsets = WindowInsets.safeDrawing,
                snackbarHost = snackbarHost,
                bottomBar = {
                    if (showNavigation) {
                        NavigationBar {
                            destinations.forEach { dest ->
                                NavigationBarItem(
                                    selected = currentRoute == dest.route,
                                    onClick = { onNavigate(dest.route) },
                                    icon = { Icon(dest.icon, contentDescription = dest.label) },
                                    label = { Text(dest.label) },
                                    modifier = Modifier.testTag(dest.testTag),
                                )
                            }
                        }
                    }
                },
                content = content,
            )
        }
    }
}

