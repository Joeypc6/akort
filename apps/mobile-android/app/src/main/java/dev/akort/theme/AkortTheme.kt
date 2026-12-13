package dev.akort.theme

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.AccountTree
import androidx.compose.material.icons.outlined.Cancel
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material.icons.outlined.Diamond
import androidx.compose.material.icons.outlined.Pause
import androidx.compose.material.icons.outlined.Refresh
import androidx.compose.material.icons.outlined.Stop
import androidx.compose.material.icons.outlined.Sync
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

object AkortColors {
    // 7-level OLED elevation ladder (opaque sRGB at rest, flat surfaces)
    val Bg = Color(0xFF000000)
    val Nav = Color(0xFF0A0A0B)
    val Panel = Color(0xFF121214)
    val Composer = Color(0xFF121214)
    val Raised = Color(0xFF18181B)
    val Tray = Color(0xFF1C1D21)
    val Menu = Color(0xFF1F2024)
    val Palette = Color(0xFF232428)

    // Boundaries
    val Hairline = Color(0xFF19191A)
    val Line = Color(0xFF262629)
    val CardEdge = Color(0xFF2A2A2C)
    val HoverEdge = Color(0xFF3D3D3F)
    val InputEdge = Color(0xFF666770)

    // Graph and overlays
    val EdgeIdle = Color(0xFF747682)
    val PathLine = Color(0xFF7A7B8A)
    val Lip = Color(0xFF36373B)
    val Highlight = Color(0xFF303136)
    val PaletteScrim = Color(0xA3000000)

    // Type
    val Ink = Color(0xFFF4F4F5)
    val Body = Color(0xFFD4D4DC)
    val Muted = Color(0xFFA1A1AA)
    val Tertiary = Color(0xFF8E8E98)
    val Disabled = Color(0xFF71717A)

    // Actions (max 1 filled primary CTA per screen)
    val Primary = Color(0xFF3064E8)
    val OnPrimary = Color(0xFFFFFFFF)
    val Accent = Color(0xFFAD8DFD)
    val Focus = Color(0xFFA689F1)
    val Tint = Color(0xFF222F4A)
    val Danger = Color(0xFFF89CA8)

    // Identity and recovery (brand belongs exclusively to the Pin Block square pin)
    val BrandPin = Color(0xFFE5A93B)
    val Reconnect = Color(0xFFF0A85B)
    val Warn = Color(0xFF271F13)

    // 7 exact agent states
    val StateRunning = Color(0xFF72E0B0)
    val StateWaiting = Color(0xFF93BBFF)
    val StateNeedsYou = Color(0xFFFFCA6A)
    val StateQueued = Color(0xFFC3ACFF)
    val StateDone = Color(0xFFA9BBCF)
    val StateFailed = Color(0xFFFF9292)
    val StateStopped = Color(0xFFBCC3CC)
}

object AkortDimens {
    val ReferenceWidth = 390.dp
    val ReferenceHeight = 844.dp
    val SideGutter = 16.dp
    val ContentWidth = 358.dp

    val MinTarget = 48.dp
    val TopAppBarHeight = 96.dp
    val TopAppContentHeight = 64.dp
    val NavBarHeight = 80.dp
    val NavPillWidth = 64.dp
    val NavPillHeight = 32.dp
    val NavPillRadius = 16.dp

    val CardRadius = 16.dp
    val MissionCardHeight = 72.dp
    val StatusBedSize = 40.dp
    val TreeRowHeight = 56.dp
    val TreeIndentPerLevel = 16.dp
    const val TreeMaxVisibleDepth = 4
    val TreeSheetHeight = 152.dp

    val ComposerRadius = 28.dp
    val SheetRadius = 28.dp
    val SearchRadius = 28.dp
    val ComposerFieldHeight = 56.dp
    val ActionBandHeight = 48.dp
    val FilterChipHeight = 48.dp

    val ExtendedFabWidth = 152.dp
    val ExtendedFabHeight = 56.dp
    val ExtendedFabRadius = 16.dp
}

enum class AgentState(
    val accessibleName: String,
    val color: Color,
    val icon: ImageVector,
    val supportsReconnectingOverlay: Boolean
) {
    Running("Running", AkortColors.StateRunning, Icons.Outlined.Sync, true),
    Waiting("Waiting", AkortColors.StateWaiting, Icons.Outlined.AccountTree, true),
    NeedsYou("Needs you", AkortColors.StateNeedsYou, Icons.Outlined.Diamond, false),
    Queued("Queued", AkortColors.StateQueued, Icons.Outlined.Pause, true),
    Done("Done", AkortColors.StateDone, Icons.Outlined.CheckCircle, false),
    Failed("Failed", AkortColors.StateFailed, Icons.Outlined.Cancel, false),
    Stopped("Stopped", AkortColors.StateStopped, Icons.Outlined.Stop, false)
}

data class ReconnectingOverlay(
    val attempt: Int,
    val probeFailingSecondsAgo: Long? = null
) {
    val label: String
        get() = if (probeFailingSecondsAgo != null) {
            "Reconnecting · attempt $attempt · Probe failing · last ok ${probeFailingSecondsAgo}s ago"
        } else {
            "Reconnecting · attempt $attempt"
        }
}

private val AkortDarkColorScheme = darkColorScheme(
    primary = AkortColors.Primary,
    onPrimary = AkortColors.OnPrimary,
    secondary = AkortColors.Accent,
    onSecondary = AkortColors.Bg,
    background = AkortColors.Bg,
    onBackground = AkortColors.Ink,
    surface = AkortColors.Panel,
    onSurface = AkortColors.Ink,
    surfaceVariant = AkortColors.Raised,
    onSurfaceVariant = AkortColors.Muted,
    surfaceTint = Color.Transparent,
    outline = AkortColors.Line,
    error = AkortColors.Danger,
    onError = AkortColors.Bg
)

private val AkortTypography = Typography(
    titleLarge = TextStyle(fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.Medium, color = AkortColors.Ink),
    titleMedium = TextStyle(fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold, color = AkortColors.Ink),
    bodyLarge = TextStyle(fontSize = 16.sp, lineHeight = 22.sp, fontWeight = FontWeight.Normal, color = AkortColors.Ink),
    bodyMedium = TextStyle(fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.Normal, color = AkortColors.Body),
    labelMedium = TextStyle(fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.Normal, fontFeatureSettings = "tnum", color = AkortColors.Muted),
    labelSmall = TextStyle(fontSize = 12.sp, lineHeight = 16.sp, fontWeight = FontWeight.Medium, fontFamily = FontFamily.Monospace, color = AkortColors.Muted)
)

@Composable
fun AkortTheme(content: @Composable () -> Unit) {
    // Dynamic color and tonal elevation overrides are intentionally disabled
    MaterialTheme(
        colorScheme = AkortDarkColorScheme,
        typography = AkortTypography,
        content = content
    )
}

@Composable
fun AgentStateBadge(
    state: AgentState,
    overlay: ReconnectingOverlay? = null,
    modifier: Modifier = Modifier
) {
    Row(
        modifier = modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        Row(
            modifier = Modifier.semantics { contentDescription = state.accessibleName },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Icon(
                imageVector = state.icon,
                contentDescription = null,
                tint = state.color,
                modifier = Modifier.size(14.dp)
            )
            Text(
                text = state.accessibleName,
                style = MaterialTheme.typography.labelMedium,
                color = state.color
            )
        }

        if (overlay != null && state.supportsReconnectingOverlay) {
            Row(
                modifier = Modifier
                    .background(AkortColors.Warn, RoundedCornerShape(6.dp))
                    .padding(horizontal = 6.dp, vertical = 2.dp)
                    .semantics { contentDescription = overlay.label },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                Icon(
                    imageVector = Icons.Outlined.Refresh,
                    contentDescription = null,
                    tint = AkortColors.Reconnect,
                    modifier = Modifier.size(12.dp)
                )
                Text(
                    text = "Reconnecting · attempt ${overlay.attempt}",
                    style = MaterialTheme.typography.labelMedium,
                    color = AkortColors.Reconnect
                )
            }
        }
    }
}

@Composable
fun PinBlockMark(size: Dp = 24.dp, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier.size(size)) {
        val scale = minOf(this.size.width, this.size.height) / 64f
        val arcRect = Rect(
            offset = Offset(8f * scale, 8f * scale),
            size = Size(48f * scale, 48f * scale)
        )

        val upper = Path().apply {
            moveTo(32f * scale, 8f * scale)
            lineTo(56f * scale, 8f * scale)
            lineTo(56f * scale, 32f * scale)
            lineTo(44f * scale, 32f * scale)
            lineTo(44f * scale, 20f * scale)
            lineTo(20f * scale, 20f * scale)
            lineTo(20f * scale, 24f * scale)
            lineTo(9.373f * scale, 24f * scale)
            arcTo(arcRect, startAngleDegrees = 199.471f, sweepAngleDegrees = 70.529f, forceMoveTo = false)
            close()
        }

        val lower = Path().apply {
            moveTo(32f * scale, 56f * scale)
            lineTo(8f * scale, 56f * scale)
            lineTo(8f * scale, 32f * scale)
            lineTo(20f * scale, 32f * scale)
            lineTo(20f * scale, 44f * scale)
            lineTo(44f * scale, 44f * scale)
            lineTo(44f * scale, 40f * scale)
            lineTo(54.627f * scale, 40f * scale)
            arcTo(arcRect, startAngleDegrees = 19.471f, sweepAngleDegrees = 70.529f, forceMoveTo = false)
            close()
        }

        drawPath(upper, color = AkortColors.Ink)
        drawPath(lower, color = AkortColors.Ink)
        drawRect(
            color = AkortColors.BrandPin,
            topLeft = Offset(28f * scale, 28f * scale),
            size = Size(8f * scale, 8f * scale)
        )
    }
}
