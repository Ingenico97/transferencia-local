package com.transferencialocal.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color

@Immutable
class AppColors(d: DerivedColors) {
    val bg = opaque(d.bg)
    val ink = opaque(d.ink)
    val accent = opaque(d.accent)
    val onAccent = opaque(d.onAccent)
    val mine = opaque(d.mine)
    val other = opaque(d.other)
    val surface = opaque(d.surface)
    val line = opaque(d.line)
    val muted = opaque(d.muted)
    val link = opaque(d.link)
    val code = opaque(d.code)
    val ok = opaque(d.ok)
    val warn = opaque(d.warn)
    val error = opaque(d.error)
}

fun opaque(rgb: Int): Color = Color(0xff000000L or rgb.toLong())

val LocalAppColors = staticCompositionLocalOf<AppColors> { error("Falta AppTheme") }

@Composable
fun AppTheme(seed: Seed, dark: Boolean, content: @Composable () -> Unit) {
    val c = remember(seed) { AppColors(Palettes.derive(seed)) }
    val scheme = remember(seed, dark) {
        val base = if (dark) darkColorScheme() else lightColorScheme()
        base.copy(
            primary = c.link,
            onPrimary = c.bg,
            primaryContainer = c.mine,
            onPrimaryContainer = c.ink,
            secondary = c.link,
            onSecondary = c.bg,
            secondaryContainer = c.other,
            onSecondaryContainer = c.ink,
            tertiary = c.warn,
            onTertiary = c.bg,
            tertiaryContainer = c.other,
            onTertiaryContainer = c.ink,
            background = c.bg,
            onBackground = c.ink,
            surface = c.surface,
            onSurface = c.ink,
            surfaceVariant = c.other,
            onSurfaceVariant = c.muted,
            surfaceTint = c.surface,
            surfaceBright = c.surface,
            surfaceDim = c.bg,
            surfaceContainerLowest = c.bg,
            surfaceContainerLow = c.surface,
            surfaceContainer = c.surface,
            surfaceContainerHigh = c.other,
            surfaceContainerHighest = c.other,
            error = c.error,
            onError = c.bg,
            errorContainer = c.other,
            onErrorContainer = c.error,
            outline = c.muted,
            outlineVariant = c.line
        )
    }
    CompositionLocalProvider(LocalAppColors provides c) {
        MaterialTheme(colorScheme = scheme, content = content)
    }
}
