package org.mediavault.shared

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle

/**
 * Section L + v2.0 (P2.10) Material 3 theme:
 * - Dynamic color on Android 12+ with high-contrast Indigo (MediaVault) /
 *   Teal (StreamBridge) brand fallbacks on older versions.
 * - Semantic status colors guaranteed with accompanying text labels (never color-only).
 * - Tabular numeral support (`tnum`) for progress counters, bytes, parts, and timers.
 */
object MvColors {
    val MediaVaultAccent = Color(0xFF3F51B5)
    val StreamBridgeAccent = Color(0xFF00897B)
    val StatusOk = Color(0xFF2E7D32)      // green — confirmed ok / pass
    val StatusBusy = Color(0xFF1565C0)    // blue — in progress / active
    val StatusNeutral = Color(0xFF616161) // grey — staged / idle
    val StatusFail = Color(0xFFC62828)    // red — confirmed failure only
    val StatusWarn = Color(0xFFB26A00)    // amber — cooldown / needs setup
}

private fun lightScheme(accent: Color) = lightColorScheme(
    primary = accent,
    onPrimary = Color.White,
    primaryContainer = accent.copy(alpha = 0.14f),
    onPrimaryContainer = accent,
    secondary = if (accent == MvColors.MediaVaultAccent) Color(0xFF5C6BC0) else Color(0xFF26A69A),
    surfaceVariant = Color(0xFFF1F2F6),
    error = MvColors.StatusFail,
)

private fun darkScheme(accent: Color) = darkColorScheme(
    primary = if (accent == MvColors.MediaVaultAccent) Color(0xFF9FA8DA) else Color(0xFF80CBC4),
    onPrimary = Color(0xFF0E1428),
    primaryContainer = accent.copy(alpha = 0.28f),
    onPrimaryContainer = Color.White,
    surfaceVariant = Color(0xFF23252C),
    error = Color(0xFFEF9A9A),
)

@Composable
fun MvTheme(
    accent: Color,
    darkTheme: Boolean = isSystemInDarkTheme(),
    dynamicColor: Boolean = true,
    content: @Composable () -> Unit,
) {
    val context = LocalContext.current
    val scheme = when {
        dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
            if (darkTheme) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        }
        darkTheme -> darkScheme(accent)
        else -> lightScheme(accent)
    }
    MaterialTheme(
        colorScheme = scheme,
        typography = Typography(),
        content = content,
    )
}

@Composable
fun tabularBodySmall(): TextStyle =
    MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum")

@Composable
fun tabularLabelSmall(): TextStyle =
    MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum")

@Composable
fun tabularLabelMedium(): TextStyle =
    MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum")

@Composable
fun tabularBodyMedium(): TextStyle =
    MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum")

/** Fixed palette status chip (Section L): text is ALWAYS present. */
enum class ChipStatus(val text: String) {
    STAGED("Staged"), PUBLISHING("Publishing"), PUBLISHED("Published"),
    WITHDRAWN("Withdrawn"), OK("ok"), STALE("stale"), FAILED("failed"),
    PENDING("pending"), UPLOADING("uploading"), VERIFIED("verified"),
    PAUSED("paused"), ERROR("error"),
}

