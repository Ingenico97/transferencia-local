package com.transferencialocal

import android.content.Context
import com.transferencialocal.ui.theme.Palettes
import com.transferencialocal.ui.theme.Seed
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

enum class ThemeMode(val key: String, val label: String) {
    SYSTEM("sistema", "Sistema"),
    LIGHT("claro", "Claro"),
    DARK("oscuro", "Oscuro")
}

/** Palette for the day or for the night, plus the person's own colors for it. */
data class PaletteSlot(val palette: String = Palettes.DEFAULT, val own: Seed? = null)

/** Appearance preferences of this device. */
data class Appearance(
    val mode: ThemeMode = ThemeMode.SYSTEM,
    val light: PaletteSlot = PaletteSlot(),
    val dark: PaletteSlot = PaletteSlot(),
    /** Reading size in percent. */
    val zoom: Int = 100
) {
    fun isDark(systemDark: Boolean): Boolean = when (mode) {
        ThemeMode.SYSTEM -> systemDark
        ThemeMode.LIGHT -> false
        ThemeMode.DARK -> true
    }

    fun slot(dark: Boolean): PaletteSlot = if (dark) this.dark else light

    fun withSlot(dark: Boolean, slot: PaletteSlot): Appearance =
        if (dark) copy(dark = slot) else copy(light = slot)

    fun withZoom(percent: Int): Appearance = copy(zoom = percent.coerceIn(ZOOM_MIN, ZOOM_MAX))

    fun seed(dark: Boolean): Seed {
        val slot = slot(dark)
        val own = slot.own.takeIf { slot.palette == Palettes.OWN }
        return own
            ?: Palettes.seed(slot.palette, dark)
            ?: Palettes.seed(Palettes.DEFAULT, dark)!!
    }

    fun toMap(): Map<String, String> = buildMap {
        put("tema", mode.key)
        put("paleta_dia", light.palette)
        put("paleta_noche", dark.palette)
        put("tamano", zoom.toString())
        light.own?.let { put("colores_dia", it.toText()) }
        dark.own?.let { put("colores_noche", it.toText()) }
    }

    companion object {
        const val ZOOM_MIN = 80
        const val ZOOM_MAX = 200

        /** Anything missing or unreadable falls back to its default. */
        fun fromMap(map: Map<String, *>): Appearance {
            fun text(key: String) = map[key] as? String
            fun slot(paletteKey: String, ownKey: String, dark: Boolean): PaletteSlot {
                val own = text(ownKey)?.let(::parseSeed)
                val id = text(paletteKey) ?: Palettes.DEFAULT
                val valid = if (id == Palettes.OWN) own != null else Palettes.seed(id, dark) != null
                return PaletteSlot(if (valid) id else Palettes.DEFAULT, own)
            }
            return Appearance(
                mode = ThemeMode.entries.firstOrNull { it.key == text("tema") } ?: ThemeMode.SYSTEM,
                light = slot("paleta_dia", "colores_dia", dark = false),
                dark = slot("paleta_noche", "colores_noche", dark = true)
            ).withZoom(text("tamano")?.toIntOrNull() ?: 100)
        }

        private fun Seed.toText() = listOf(bg, ink, accent).joinToString(" ") { "%06x".format(it) }

        private fun parseSeed(text: String): Seed? {
            val parts = text.split(' ').map { part ->
                part.takeIf { it.length == 6 }?.toIntOrNull(16)?.takeIf { it >= 0 } ?: return null
            }
            return if (parts.size == 3) Seed(parts[0], parts[1], parts[2]) else null
        }
    }
}

/** Keeps [Appearance] in the private preferences of the app. */
class AppearanceStore(context: Context) {
    private val prefs =
        context.applicationContext.getSharedPreferences("apariencia", Context.MODE_PRIVATE)
    private val _state = MutableStateFlow(Appearance.fromMap(prefs.all))
    val state: StateFlow<Appearance> = _state.asStateFlow()

    fun set(value: Appearance) {
        if (value == _state.value) return
        _state.value = value
        prefs.edit().clear().apply {
            value.toMap().forEach { (key, text) -> putString(key, text) }
        }.apply()
    }
}
