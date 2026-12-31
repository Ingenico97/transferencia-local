package com.transferencialocal.ui

import android.content.ActivityNotFoundException
import android.app.DownloadManager
import android.content.Intent
import android.widget.Toast
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.Switch
import androidx.lifecycle.compose.LifecycleResumeEffect
import android.net.Uri
import android.provider.Settings
import com.transferencialocal.Appearance
import com.transferencialocal.Notifier
import com.transferencialocal.PaletteSlot
import com.transferencialocal.ThemeMode
import com.transferencialocal.ui.theme.AppColors
import com.transferencialocal.ui.theme.LocalAppColors
import com.transferencialocal.ui.theme.Palettes
import com.transferencialocal.ui.theme.Seed
import com.transferencialocal.ui.theme.opaque
import uniffi.core_ffi.RelayStatusDto
import uniffi.core_ffi.RelayViewDto
import kotlin.math.roundToInt

@Composable
private fun Section(title: String) {
    Text(
        text = title,
        color = LocalAppColors.current.muted,
        fontSize = 14.sp,
        fontWeight = FontWeight.SemiBold,
        modifier = Modifier.padding(top = 18.dp, bottom = 8.dp)
    )
}

/** Every setting in a single list. The chat stays visible as the preview. */
@Composable
fun SettingsPanel(
    appearance: Appearance,
    dark: Boolean,
    peersLabel: String,
    deletionsLabel: String,
    aboutLabel: String,
    deviceName: String,
    keepConnected: Boolean,
    onKeepConnected: (Boolean) -> Unit,
    relay: RelayViewDto?,
    onLinkRelay: (String) -> Unit,
    onUnlinkRelay: () -> Unit,
    onRename: () -> Unit,
    onChange: (Appearance) -> Unit,
    onOpenDevices: () -> Unit,
    onOpenDeletions: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalAppColors.current
    val context = LocalContext.current
    Column(modifier.background(colors.surface)) {
        Row(
            Modifier.fillMaxWidth().padding(start = 18.dp, end = 6.dp, top = 6.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text("Ajustes", color = colors.ink, fontSize = 20.sp, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            IconButton(onClick = onClose) {
                Icon(Icons.Filled.Close, "Cerrar ajustes", tint = colors.ink)
            }
        }
        Column(
            Modifier
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp)
                .padding(bottom = 20.dp)
        ) {
            Section("General")
            MoreRow("Equipos", peersLabel, onOpenDevices)
            MoreRow("Borrados pendientes", deletionsLabel, onOpenDeletions)
            MoreRow("Nombre de este equipo", deviceName, onRename)
            ConnectionRows(keepConnected, onKeepConnected)
            MoreRow("Archivos recibidos", "Carpeta Descargas") {
                try {
                    context.startActivity(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS))
                } catch (_: ActivityNotFoundException) {
                    Toast.makeText(context, "Abre la app Archivos y entra a Descargas.", Toast.LENGTH_LONG).show()
                }
            }

            RelayRows(relay, keepConnected, onLinkRelay, onUnlinkRelay)

            ZoomRow(appearance, onChange)

            Section("Tema")
            Row(
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(colors.other)
                    .padding(3.dp)
                    .selectableGroup()
            ) {
                for (mode in ThemeMode.entries) {
                    val on = appearance.mode == mode
                    Box(
                        Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(10.dp))
                            .background(if (on) colors.accent else Color.Transparent)
                            .selectable(on, role = Role.RadioButton) { onChange(appearance.copy(mode = mode)) }
                            .heightIn(min = 44.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(mode.label, color = if (on) colors.onAccent else colors.ink, fontWeight = FontWeight.SemiBold)
                    }
                }
            }

            if (appearance.mode == ThemeMode.SYSTEM) {
                Section("Paleta de día")
                PaletteGrid(appearance, false, onChange)
                Section("Paleta de noche")
                PaletteGrid(appearance, true, onChange)
            } else {
                Section("Paleta")
                PaletteGrid(appearance, dark, onChange)
            }

            Section(
                when {
                    appearance.mode != ThemeMode.SYSTEM -> "Ajustar colores"
                    dark -> "Ajustar colores de noche"
                    else -> "Ajustar colores de día"
                }
            )
            OwnColors(appearance, dark, onChange)

            Section("Más")
            MoreRow("Acerca de", aboutLabel, null)
        }
    }
}

@Composable
private fun ConnectionRows(keepConnected: Boolean, onChange: (Boolean) -> Unit) {
    val colors = LocalAppColors.current
    val context = LocalContext.current
    fun open(intent: Intent) {
        try {
            context.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(context, "Búscalo en los ajustes de Android, en Aplicaciones.", Toast.LENGTH_LONG).show()
        }
    }
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(keepConnected, role = Role.Switch, onValueChange = onChange)
            .heightIn(min = 56.dp)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Column(Modifier.weight(1f).padding(end = 12.dp)) {
            Text("Seguir conectado en segundo plano", color = colors.ink)
            Text(
                "Recibe y avisa con la app cerrada. Muestra una notificación fija y usa algo más de batería.",
                color = colors.muted,
                fontSize = 13.sp
            )
        }
        Switch(checked = keepConnected, onCheckedChange = null)
    }
    HorizontalDivider(color = colors.line)
    if (!keepConnected) return
    // Asked again on coming back from the settings of Android.
    var canNotify by remember { mutableStateOf(Notifier.canShow(context)) }
    LifecycleResumeEffect(Unit) {
        canNotify = Notifier.canShow(context)
        onPauseOrDispose {}
    }
    if (!canNotify) {
        MoreRow("Avisos apagados en Android", "Toca para permitir las notificaciones") {
            open(
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            )
        }
    }
    MoreRow("Si deja de recibir con la pantalla apagada", "En Batería, elige «Sin restricciones»") {
        open(
            Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
                .setData(Uri.fromParts("package", context.packageName, null))
        )
    }
}

/** What the assistants of the person send, also away from home and with the PC off. */
@Composable
private fun RelayRows(
    relay: RelayViewDto?,
    keepConnected: Boolean,
    onLink: (String) -> Unit,
    onUnlink: () -> Unit
) {
    val colors = LocalAppColors.current
    var scanning by remember { mutableStateOf(false) }
    var unlinking by remember { mutableStateOf(false) }
    Section("Acceso remoto")
    if (relay == null) return
    if (scanning) {
        QrScannerView(
            onQrDetected = {
                scanning = false
                onLink(it)
            },
            onCancel = { scanning = false },
            cancelLabel = "Cancelar"
        )
        return
    }
    val status = when (relay.status) {
        RelayStatusDto.OFF -> "Apagado"
        RelayStatusDto.NOT_LINKED -> "Recibe lo que envían tus asistentes también fuera de casa o con el PC apagado."
        RelayStatusDto.CONNECTING -> "Conectando…"
        RelayStatusDto.ON -> if (relay.assistants.isEmpty()) "Conectado" else "Conectado · ${relay.assistants.joinToString()}"
        RelayStatusDto.RETRYING -> "${relay.reason.orEmpty()} Reintentando…"
        RelayStatusDto.STOPPED -> relay.reason.orEmpty()
    }
    Text(status, color = if (relay.status == RelayStatusDto.STOPPED) colors.error else colors.muted, fontSize = 13.sp)
    relay.problem?.let {
        Text("Hay algo que llegó y no se pudo guardar. $it", color = colors.error, fontSize = 13.sp)
    }
    if (!relay.linked || relay.status == RelayStatusDto.STOPPED) {
        MoreRow("Escanear el código del PC", "En el PC: Ajustes, Acceso remoto, Vincular un Android") { scanning = true }
    }
    if (relay.linked) {
        if (!keepConnected) {
            Text(
                "Con «Seguir conectado en segundo plano» apagado, solo recibe con la app abierta.",
                color = colors.muted,
                fontSize = 13.sp
            )
        }
        MoreRow("Desvincular", "Este equipo deja de recibir fuera de casa") { unlinking = true }
    }
    if (unlinking) {
        AlertDialog(
            onDismissRequest = { unlinking = false },
            title = { Text("¿Desvincular este equipo?") },
            text = { Text("Lo que tus asistentes envíen llegará solo desde tus otros equipos, en el mismo Wi-Fi. El chat no se borra.") },
            confirmButton = {
                TextButton(onClick = {
                    unlinking = false
                    onUnlink()
                }) { Text("Desvincular") }
            },
            dismissButton = { TextButton(onClick = { unlinking = false }) { Text("Cancelar") } }
        )
    }
}

@Composable
private fun ZoomRow(appearance: Appearance, onChange: (Appearance) -> Unit) {
    val colors = LocalAppColors.current
    Section("Tamaño de lectura")
    Row(verticalAlignment = Alignment.CenterVertically) {
        TextButton(onClick = { onChange(appearance.withZoom(appearance.zoom - 10)) }) {
            Text("A−", Modifier.semantics { contentDescription = "Achicar" }, fontSize = 15.sp)
        }
        Slider(
            value = appearance.zoom.toFloat(),
            onValueChange = { onChange(appearance.withZoom((it / 5).roundToInt() * 5)) },
            valueRange = Appearance.ZOOM_MIN.toFloat()..Appearance.ZOOM_MAX.toFloat(),
            modifier = Modifier.weight(1f).semantics { contentDescription = "Tamaño de lectura" }
        )
        TextButton(onClick = { onChange(appearance.withZoom(appearance.zoom + 10)) }) {
            Text("A+", Modifier.semantics { contentDescription = "Agrandar" }, fontSize = 18.sp)
        }
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text("${appearance.zoom} %", color = colors.ink, modifier = Modifier.weight(1f))
        if (appearance.zoom != 100) {
            SmallLink("Volver a 100 %", { onChange(appearance.withZoom(100)) })
        }
    }
}

@Composable
private fun PaletteGrid(appearance: Appearance, dark: Boolean, onChange: (Appearance) -> Unit) {
    val slot = appearance.slot(dark)
    val items = Palettes.all.mapNotNull { p ->
        Palettes.seed(p.id, dark)?.let { Triple(p.id, if (dark) p.name else p.lightName, it) }
    } + listOfNotNull(slot.own?.let { Triple(Palettes.OWN, "Mis colores", it) })

    Column(Modifier.selectableGroup(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (row in items.chunked(3)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for ((id, name, seed) in row) {
                    Swatch(name, seed, slot.palette == id, Modifier.weight(1f)) {
                        onChange(appearance.withSlot(dark, slot.copy(palette = id)))
                    }
                }
                repeat(3 - row.size) { Spacer(Modifier.weight(1f)) }
            }
        }
    }
}

@Composable
private fun Swatch(name: String, seed: Seed, on: Boolean, modifier: Modifier, onClick: () -> Unit) {
    val current = LocalAppColors.current
    val c = remember(seed) { AppColors(Palettes.derive(seed)) }
    val shape = RoundedCornerShape(12.dp)
    Column(
        modifier
            .clip(shape)
            .background(c.bg)
            .border(if (on) 3.dp else 1.dp, if (on) current.link else current.line, shape)
            .selectable(on, role = Role.RadioButton, onClick = onClick)
            .heightIn(min = 74.dp)
            .padding(9.dp),
        verticalArrangement = Arrangement.SpaceBetween
    ) {
        Text(name, color = c.ink, fontSize = 13.sp, lineHeight = 16.sp, fontWeight = FontWeight.SemiBold, minLines = 2)
        Row(Modifier.padding(top = 6.dp), horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            Spacer(Modifier.weight(1f).height(8.dp).clip(RoundedCornerShape(4.dp)).background(c.accent))
            Spacer(Modifier.weight(2f).height(8.dp).clip(RoundedCornerShape(4.dp)).background(c.mine))
        }
    }
}

@Composable
private fun OwnColors(appearance: Appearance, dark: Boolean, onChange: (Appearance) -> Unit) {
    val colors = LocalAppColors.current
    val seed = appearance.seed(dark)
    val slot = appearance.slot(dark)
    var editing by remember { mutableStateOf<Int?>(null) }
    val parts = listOf("Fondo" to seed.bg, "Texto" to seed.ink, "Acento" to seed.accent)

    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        parts.forEachIndexed { index, (label, value) ->
            Column(
                Modifier
                    .weight(1f)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable(onClickLabel = "Cambiar", role = Role.Button) { editing = index }
            ) {
                Text(label, color = colors.ink, fontSize = 13.sp)
                Spacer(
                    Modifier
                        .padding(top = 4.dp)
                        .fillMaxWidth()
                        .height(44.dp)
                        .background(opaque(value), RoundedCornerShape(10.dp))
                        .border(1.dp, colors.muted, RoundedCornerShape(10.dp))
                )
            }
        }
    }
    Text(
        text = if (Palettes.contrast(seed.bg, seed.ink) < 4.5) {
            "Ese texto cuesta leerlo sobre ese fondo, así que la app lo refuerza."
        } else {
            "El texto se lee bien sobre este fondo."
        },
        color = colors.muted,
        fontSize = 13.sp,
        modifier = Modifier.padding(top = 8.dp)
    )
    if (slot.palette == Palettes.OWN) {
        SmallLink("Descartar mis colores", { onChange(appearance.withSlot(dark, PaletteSlot())) })
    }

    editing?.let { index ->
        ColorDialog(
            title = parts[index].first,
            initial = parts[index].second,
            onDismiss = { editing = null },
            onAccept = { rgb ->
                val own = when (index) {
                    0 -> seed.copy(bg = rgb)
                    1 -> seed.copy(ink = rgb)
                    else -> seed.copy(accent = rgb)
                }
                onChange(appearance.withSlot(dark, PaletteSlot(Palettes.OWN, own)))
                editing = null
            }
        )
    }
}

private fun hsvToRgb(h: Float, s: Float, v: Float): Int =
    android.graphics.Color.HSVToColor(floatArrayOf(h, s, v)) and 0xffffff

@Composable
private fun ColorDialog(title: String, initial: Int, onDismiss: () -> Unit, onAccept: (Int) -> Unit) {
    val start = remember(initial) {
        FloatArray(3).also { android.graphics.Color.colorToHSV(initial or (0xff shl 24), it) }
    }
    var hue by remember { mutableFloatStateOf(start[0]) }
    var saturation by remember { mutableFloatStateOf(start[1]) }
    var value by remember { mutableFloatStateOf(start[2]) }
    var hex by remember { mutableStateOf("%06x".format(initial)) }
    // Moving a slider writes the code, and writing a valid code moves the sliders.
    val rgb = hex.takeIf { it.length == 6 }?.toIntOrNull(16)?.takeIf { it >= 0 }
    fun fromSliders() {
        hex = "%06x".format(hsvToRgb(hue, saturation, value))
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Spacer(
                    Modifier
                        .fillMaxWidth()
                        .height(52.dp)
                        .background(
                            rgb?.let(::opaque) ?: Color.Transparent,
                            RoundedCornerShape(12.dp)
                        )
                        .border(1.dp, LocalAppColors.current.muted, RoundedCornerShape(12.dp))
                )
                GradientSlider("Tono", hue / 360f, (0..6).map { opaque(hsvToRgb(it * 60f % 360f, 1f, 1f)) }) {
                    hue = (it * 360f).coerceAtMost(359.9f)
                    fromSliders()
                }
                GradientSlider(
                    "Intensidad",
                    saturation,
                    listOf(opaque(hsvToRgb(hue, 0f, value)), opaque(hsvToRgb(hue, 1f, value)))
                ) {
                    saturation = it
                    fromSliders()
                }
                GradientSlider("Brillo", value, listOf(Color.Black, opaque(hsvToRgb(hue, saturation, 1f)))) {
                    value = it
                    fromSliders()
                }
                OutlinedTextField(
                    value = hex,
                    onValueChange = { input ->
                        hex = input.lowercase().filter { it in '0'..'9' || it in 'a'..'f' }.take(6)
                        hex.takeIf { it.length == 6 }?.toIntOrNull(16)?.let {
                            val hsv = FloatArray(3)
                            android.graphics.Color.colorToHSV(it or (0xff shl 24), hsv)
                            hue = hsv[0]
                            saturation = hsv[1]
                            value = hsv[2]
                        }
                    },
                    label = { Text("Código") },
                    prefix = { Text("#") },
                    singleLine = true,
                    isError = rgb == null,
                    keyboardOptions = KeyboardOptions(
                        capitalization = KeyboardCapitalization.None,
                        autoCorrectEnabled = false
                    )
                )
            }
        },
        confirmButton = {
            Button(onClick = { rgb?.let(onAccept) }, enabled = rgb != null) { Text("Usar color") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancelar") } }
    )
}

@Composable
private fun GradientSlider(label: String, value: Float, stops: List<Color>, onChange: (Float) -> Unit) {
    Column {
        Text(label, fontSize = 13.sp)
        Canvas(
            Modifier
                .fillMaxWidth()
                .height(40.dp)
                .semantics {
                    contentDescription = label
                    progressBarRangeInfo = ProgressBarRangeInfo(value, 0f..1f)
                    setProgress { target ->
                        onChange(target.coerceIn(0f, 1f))
                        true
                    }
                }
                .pointerInput(Unit) {
                    awaitEachGesture {
                        val pad = 14.dp.toPx()
                        fun report(x: Float) = onChange(((x - pad) / (size.width - 2 * pad)).coerceIn(0f, 1f))
                        val down = awaitFirstDown()
                        down.consume()
                        report(down.position.x)
                        drag(down.id) {
                            it.consume()
                            report(it.position.x)
                        }
                    }
                }
        ) {
            val pad = 14.dp.toPx()
            val y = size.height / 2
            drawLine(
                brush = Brush.horizontalGradient(stops, startX = pad, endX = size.width - pad),
                start = Offset(pad, y),
                end = Offset(size.width - pad, y),
                strokeWidth = 16.dp.toPx(),
                cap = androidx.compose.ui.graphics.StrokeCap.Round
            )
            val center = Offset(pad + value * (size.width - 2 * pad), y)
            drawCircle(Color.Black, 13.dp.toPx(), center, style = Stroke(2.dp.toPx()))
            drawCircle(Color.White, 11.dp.toPx(), center, style = Stroke(3.dp.toPx()))
        }
    }
}

@Composable
private fun MoreRow(title: String, detail: String, onClick: (() -> Unit)?) {
    val colors = LocalAppColors.current
    Row(
        Modifier
            .fillMaxWidth()
            .then(if (onClick != null) Modifier.clickable(role = Role.Button, onClick = onClick) else Modifier)
            .heightIn(min = 56.dp)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, color = colors.ink)
            Text(detail, color = colors.muted, fontSize = 13.sp)
        }
        if (onClick != null) Text("›", color = colors.muted, fontSize = 22.sp)
    }
    HorizontalDivider(color = colors.line)
}
