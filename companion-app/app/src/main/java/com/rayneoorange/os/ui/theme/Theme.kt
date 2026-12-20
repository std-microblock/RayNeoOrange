package com.rayneoorange.os.ui.theme

import android.app.Activity
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsControllerCompat

/**
 * Unified Official RayNeo Monochrome x Atmospheric Emerald design system.
 *
 * Surface hierarchy (STRICT zero card-in-card nesting, zero rainbow clutter):
 * - Canvas: Pure OLED black `#000000`
 * - Hero atmospheric header glow (Glasses tab top only): `#0E342A` -> `#071A15` -> `#000000`
 * - Surfaces / Cards: Uniform matte charcoal `#141416`, borderless against `#000000`
 * - Interactive controls / secondary pills: `#1E1E22` (lifted `#2A2A30`)
 * - Iconography: 100% crisp monochrome white `#F2F5F4` (bare or inside uniform `#232327` well)
 * - ONE signature restrained accent: Deep Optical Emerald `#144A3C` with soft emerald ink `#5CE0B0` / `#E8F6F0`
 */
object OrangeColors {
    // Core OLED Black & Matte Charcoal Surfaces
    val Canvas = Color(0xFF000000)
    val NavBar = Color(0xF217171A)
    val NavBarBorder = Color(0xFF28282E)
    val NavBarActivePill = Color(0xFF2B2B31)

    val SurfaceCard = Color(0xFF141416)
    val SurfaceSubtle = SurfaceCard
    val SurfaceSheet = Color(0xFF141416)
    val SurfaceRaised = Color(0xFF1E1E22)
    val SurfaceRaisedActive = Color(0xFF2A2A30)
    val IconWell = Color(0xFF232327)
    val SurfaceConsole = Color(0xFF0A0A0C)

    val BorderSubtle = Color(0xFF24242A)
    val Hairline = Color(0xFF1F1F23)

    // Hero Atmospheric Emerald Gradient (Glasses tab top only)
    val HeroGlowTop = Color(0xFF0E342A)
    val HeroGlowMid = Color(0xFF071A15)
    val HeroGlowFade = Color(0xFF020806)
    val HeroCardTop = Color(0xFF13332B)
    val HeroCardMid = Color(0xFF0A1F1A)
    val HeroCardBottom = Color(0xFF050E0C)
    val HeroDotMatrix = Color(0xFF5FA690)

    // Single Restrained Signature Accent — Deep Optical Emerald
    val EmeraldFill = Color(0xFF144A3C)
    val EmeraldFillLifted = Color(0xFF195D4C)
    val Emerald = Color(0xFF5CE0B0)
    val EmeraldInk = Color(0xFFE8F6F0)
    val EmeraldTint = Color(0xFF102A23)
    val EmeraldSoft = Color(0xFF0A1C17)
    val OnEmerald = Color(0xFF04140F)

    // Monochrome Icon & Text Hierarchy
    val IconMono = Color(0xFFF2F5F4)
    val InkPrimary = Color(0xFFF3F5F4)
    val InkSecondary = Color(0xFF8E9296)
    val InkTertiary = Color(0xFF5A5E63)

    // Restrained destructive / error ink (used sparingly for disconnect / delete / rollback / errors)
    val Crimson = Color(0xFFE56B73)
    val CrimsonSoft = Color(0x20E56B73)
}

private val OrangeDarkColorScheme = darkColorScheme(
    primary = OrangeColors.Emerald,
    onPrimary = OrangeColors.OnEmerald,
    primaryContainer = OrangeColors.EmeraldFill,
    onPrimaryContainer = OrangeColors.EmeraldInk,
    secondary = OrangeColors.InkPrimary,
    onSecondary = OrangeColors.Canvas,
    secondaryContainer = OrangeColors.SurfaceRaised,
    onSecondaryContainer = OrangeColors.InkPrimary,
    tertiary = OrangeColors.Emerald,
    onTertiary = OrangeColors.OnEmerald,
    background = OrangeColors.Canvas,
    onBackground = OrangeColors.InkPrimary,
    surface = OrangeColors.SurfaceCard,
    onSurface = OrangeColors.InkPrimary,
    surfaceVariant = OrangeColors.SurfaceRaised,
    onSurfaceVariant = OrangeColors.InkSecondary,
    outline = OrangeColors.BorderSubtle,
    outlineVariant = OrangeColors.Hairline,
    error = OrangeColors.Crimson,
    onError = Color(0xFF28060A),
    errorContainer = OrangeColors.CrimsonSoft,
    onErrorContainer = OrangeColors.Crimson,
)

private val OrangeTypography = Typography(
    headlineMedium = TextStyle(
        fontSize = 28.sp,
        lineHeight = 34.sp,
        fontWeight = FontWeight.Normal,
        letterSpacing = (-0.4).sp,
    ),
    titleLarge = TextStyle(
        fontSize = 20.sp,
        lineHeight = 26.sp,
        fontWeight = FontWeight.Medium,
        letterSpacing = (-0.2).sp,
    ),
    titleMedium = TextStyle(
        fontSize = 16.sp,
        lineHeight = 22.sp,
        fontWeight = FontWeight.Medium,
        letterSpacing = (-0.1).sp,
    ),
    titleSmall = TextStyle(
        fontSize = 15.sp,
        lineHeight = 20.sp,
        fontWeight = FontWeight.Medium,
    ),
    bodyLarge = TextStyle(
        fontSize = 15.sp,
        lineHeight = 21.sp,
        fontWeight = FontWeight.Normal,
    ),
    bodyMedium = TextStyle(
        fontSize = 13.5.sp,
        lineHeight = 19.sp,
        fontWeight = FontWeight.Normal,
    ),
    bodySmall = TextStyle(
        fontSize = 12.sp,
        lineHeight = 17.sp,
        fontWeight = FontWeight.Normal,
    ),
    labelLarge = TextStyle(
        fontSize = 14.sp,
        lineHeight = 18.sp,
        fontWeight = FontWeight.Medium,
    ),
    labelMedium = TextStyle(
        fontSize = 12.5.sp,
        lineHeight = 16.sp,
        fontWeight = FontWeight.Medium,
    ),
    labelSmall = TextStyle(
        fontSize = 11.sp,
        lineHeight = 14.sp,
        fontWeight = FontWeight.Normal,
        letterSpacing = 0.1.sp,
    ),
)

@Composable
fun OrangeTheme(content: @Composable () -> Unit) {
    val view = LocalView.current
    if (!view.isInEditMode) {
        SideEffect {
            val window = (view.context as? Activity)?.window
            if (window != null) {
                WindowCompat.setDecorFitsSystemWindows(window, false)
                WindowInsetsControllerCompat(window, view).apply {
                    isAppearanceLightStatusBars = false
                    isAppearanceLightNavigationBars = false
                }
            }
        }
    }

    MaterialTheme(
        colorScheme = OrangeDarkColorScheme,
        typography = OrangeTypography,
        content = content,
    )
}
