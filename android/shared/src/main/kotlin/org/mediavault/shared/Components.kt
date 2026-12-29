package org.mediavault.shared

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.widget.Toast
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.util.Locale

/** Shared components (Section L): banners, error cards, empty states, chips,
 *  determinate progress with byte labels. Never fake percentages. */

fun formatBytes(bytes: Long): String {
    if (bytes < 1024L) return "$bytes B"
    val kib = bytes / 1024.0
    if (kib < 1024.0) return String.format(Locale.US, "%.1f KiB", kib)
    val mib = kib / 1024.0
    if (mib < 1024.0) return String.format(Locale.US, "%.1f MiB", mib)
    return String.format(Locale.US, "%.2f GiB", mib / 1024.0)
}

fun copyToClipboard(context: Context, label: String, text: String) {
    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    cm.setPrimaryClip(ClipData.newPlainText(label, text))
    Toast.makeText(context, "$label copied", Toast.LENGTH_SHORT).show()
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
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp),
        )
    }
}

/** Inline banner for retriable problems — Section L. */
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
                maxLines = 3,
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

/** Error card with expandable "Technical details" + working clipboard copy (B-30). */
@Composable
fun ErrorCard(
    headline: String,
    detail: String,
    retriable: Boolean,
    onRetry: (() -> Unit)? = null,
) {
    var expanded by remember { mutableStateOf(false) }
    val ctx = LocalContext.current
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
                    detail,
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 12,
                    overflow = TextOverflow.Ellipsis,
                )
                TextButton(
                    onClick = { copyToClipboard(ctx, "Technical detail", detail) },
                    modifier = Modifier.heightIn(min = 48.dp).testTag("copy_error_detail_button"),
                ) {
                    Text("Copy technical detail")
                }
            }
        }
    }
}

/** Empty state: one icon, one sentence, one action (Section C texts). */
@Composable
fun EmptyState(text: String, actionText: String?, onAction: (() -> Unit)? = null) {
    Column(
        Modifier
            .fillMaxSize()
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

/** Determinate progress with byte/part labels — never fake percentages. */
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
        Text(label, style = MaterialTheme.typography.labelSmall)
    }
}

/** Two-line list row with trailing chip and 48dp+ touch target (Section L lists). */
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
            .padding(horizontal = 16.dp, vertical = 8.dp)
    } else {
        Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .padding(horizontal = 16.dp, vertical = 8.dp)
    }
    Row(mod, verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(
                title,
                style = MaterialTheme.typography.bodyLarge,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                subtitle,
                style = MaterialTheme.typography.bodySmall,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (chip != null) {
            Spacer(Modifier.width(8.dp))
            StatusChip(chip, chipColor)
        }
    }
}

/** Confirmation dialog with the specific object named (Section B). */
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

