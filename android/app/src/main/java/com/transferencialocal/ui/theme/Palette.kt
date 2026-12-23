package com.transferencialocal.ui.theme

import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.roundToInt

/**
 * Color palettes. Each one is three colors (background, text, accent); the rest is derived here.
 *
 * `crates/desktop-app/src/theme.rs` has the same table and formulas; both are tested against
 * `testdata/paletas.txt`. Colors are `0xRRGGBB`.
 */
data class Seed(val bg: Int, val ink: Int, val accent: Int)

data class Palette(
    val id: String,
    val name: String,
    /** Name of the light variant, where its project gives it another one. */
    val lightName: String,
    val light: Seed?,
    val dark: Seed?
)

/** Every color the interface uses. */
data class DerivedColors(
    val bg: Int,
    val ink: Int,
    val accent: Int,
    val onAccent: Int,
    val mine: Int,
    val other: Int,
    val surface: Int,
    val line: Int,
    val muted: Int,
    val link: Int,
    val code: Int,
    val ok: Int,
    val warn: Int,
    val error: Int
)

object Palettes {
    /** Id of the palette with the person's own colors. */
    const val OWN = "propia"
    const val DEFAULT = "original"

    private fun p(id: String, name: String, light: Seed?, dark: Seed?, lightName: String = name) =
        Palette(id, name, lightName, light, dark)

    val all: List<Palette> = listOf(
        p("original", "Original", Seed(0xf7f9fb, 0x17212b, 0x1a5276), Seed(0x12181e, 0xe3e9ee, 0x7fb8dc)),
        p("catppuccin", "Catppuccin", Seed(0xeff1f5, 0x4c4f69, 0x8839ef), Seed(0x1e1e2e, 0xcdd6f4, 0xcba6f7)),
        p("dracula", "Dracula", Seed(0xfffbeb, 0x1f1f1f, 0x644ac9), Seed(0x282a36, 0xf8f8f2, 0xbd93f9)),
        p("everforest", "Everforest", Seed(0xfdf6e3, 0x5c6a72, 0x8da101), Seed(0x2d353b, 0xd3c6aa, 0xa7c080)),
        p("gruvbox", "Gruvbox Material", Seed(0xfbf1c7, 0x654735, 0x45707a), Seed(0x282828, 0xd4be98, 0xa9b665)),
        p("monokai", "Monokai", null, Seed(0x272822, 0xf8f8f2, 0xa6e22e)),
        p("nord", "Nord", null, Seed(0x2e3440, 0xd8dee9, 0x88c0d0)),
        p("one", "One Dark Pro", Seed(0xfafafa, 0x383a42, 0x4078f2), Seed(0x282c34, 0xabb2bf, 0x61afef), "One Light"),
        p("tokyo", "Tokyo Night", Seed(0xe1e2e7, 0x3760bf, 0x2e7de9), Seed(0x1a1b26, 0xc0caf5, 0x7aa2f7)),
        p("solarized", "Solarized", Seed(0xfdf6e3, 0x586e75, 0x268bd2), Seed(0x002b36, 0x93a1a1, 0x268bd2)),
        p("vesper", "Vesper", null, Seed(0x101010, 0xffffff, 0xffc799))
    )

    fun seed(id: String, dark: Boolean): Seed? =
        all.firstOrNull { it.id == id }?.let { if (dark) it.dark else it.light }

    private fun channels(c: Int) = intArrayOf(c shr 16 and 0xff, c shr 8 and 0xff, c and 0xff)

    fun mix(a: Int, b: Int, t: Double): Int {
        val x = channels(a)
        val y = channels(b)
        var out = 0
        for (i in 0..2) out = (out shl 8) or (x[i] + (y[i] - x[i]) * t).roundToInt()
        return out
    }

    private fun luminance(c: Int): Double {
        val (r, g, b) = channels(c).map {
            val v = it / 255.0
            if (v <= 0.03928) v / 12.92 else ((v + 0.055) / 1.055).pow(2.4)
        }
        return 0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /** WCAG contrast ratio, from 1 to 21. */
    fun contrast(a: Int, b: Int): Double {
        val x = luminance(a)
        val y = luminance(b)
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    fun derive(s: Seed): DerivedColors {
        val pole = if (luminance(s.bg) > 0.18) 0x000000 else 0xffffff
        val mine = mix(s.bg, s.accent, 0.20)
        val other = mix(s.bg, s.ink, 0.08)
        val surface = mix(s.bg, s.ink, 0.03)
        val code = mix(s.bg, s.ink, 0.14)
        val all = listOf(s.bg, surface, other, mine, code)

        // Moves a color towards black or white until it reads well over every background.
        fun readable(color: Int): Int = (0..20)
            .map { mix(color, pole, it / 20.0) }
            .firstOrNull { c -> all.all { contrast(c, it) >= 4.5 } }
            ?: pole

        return DerivedColors(
            bg = s.bg,
            ink = readable(s.ink),
            accent = s.accent,
            onAccent = if (contrast(0xffffff, s.accent) >= contrast(0x101010, s.accent)) 0xffffff else 0x101010,
            mine = mine,
            other = other,
            surface = surface,
            line = mix(s.bg, s.ink, 0.20),
            muted = readable(mix(s.ink, s.bg, 0.30)),
            link = readable(s.accent),
            code = code,
            ok = readable(0x2eaf50),
            warn = readable(0xd08a1e),
            error = readable(0xd64545)
        )
    }
}
