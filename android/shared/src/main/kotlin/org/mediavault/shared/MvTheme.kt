
package org.mediavault.shared

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

/**
 * Section L visual design: Material 3, no gradients, neutral surfaces.
 * Brand accents: MediaVault indigo #3F51B5, StreamBridge teal #00897B.
 * Light/dark follow the system; both palettes must pass AA (4.5:1 body).
 */
object MvColors {
    val MediaVaultAccent = Color(0xFF3F51B5)
    val StreamBridgeAccent = Color(0xFF00897B)
    val StatusOk = Color(0xFF2E7D32)      // green — confirmed ok only
    val StatusBusy = Color(0xFF1565C0)    // blue — in progress
    val StatusNeutral = Color(0xFF616161) // grey — staged/idle
    val StatusFail = Color(0xFFC62828)    // red — confirmed failure only
    val StatusWarn = Color(0xFFB26A00)    // amber — flood wait banner
}

private fun lightScheme(accent: Color) = lightColorScheme(
    primary = accent,
    onPrimary = Color.White,
    surfaceVariant = Color(0xFFF1F1F4),
    error = MvColors.StatusFail,
)

private fun darkScheme(accent: Color) = darkColorScheme(
    primary = accent,
    surfaceVariant = Color(0xFF26262B),
    error = Color(0xFFEF9A9A),
)

@Composable
fun MvTheme(accent: Color, darkTheme: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = if (darkTheme) darkScheme(accent) else lightScheme(accent),
        content = content,
    )
}

/** Fixed palette status chip (Section L): text is ALWAYS present — no
 *  color-only status encoding (AT1). */
enum class ChipStatus(val text: String) {
    STAGED("Staged"), PUBLISHING("Publishing"), PUBLISHED("Published"),
    WITHDRAWN("Withdrawn"), OK("ok"), STALE("stale"), FAILED("failed"),
    PENDING("pending"), UPLOADING("uploading"), VERIFIED("verified"),
    PAUSED("paused"), ERROR("error"),
}
