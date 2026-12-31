package com.transferencialocal.ui

import android.app.DownloadManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.Settings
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
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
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
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.transferencialocal.Appearance
import com.transferencialocal.ChatUiState
import com.transferencialocal.Notifier
import com.transferencialocal.PaletteSlot
import com.transferencialocal.ThemeMode
import com.transferencialocal.ui.theme.AppColors
import com.transferencialocal.ui.theme.LocalAppColors
import com.transferencialocal.ui.theme.Palettes
import com.transferencialocal.ui.theme.Seed
import com.transferencialocal.ui.theme.opaque
import kotlin.math.roundToInt
import uniffi.core_ffi.RelayStatusDto
import uniffi.core_ffi.RelayViewDto

enum class SettingsPage(val title: String) {
    HOME("Ajustes"),
    DEVICES("Equipos"),
    ADD_DEVICE("Agregar un equipo"),
    RECEIVE("Recibir y avisos"),
    APPEARANCE("Apariencia"),
    ASSISTANTS("Asistentes");

    /** Where "back" goes; `null` closes the settings. */
    val parent: SettingsPage?
        get() = when (this) {
            HOME -> null
            ADD_DEVICE -> DEVICES
            else -> HOME
        }
}

@Composable
internal fun Section(title: String) {
    Text(
        text = title,
        color = LocalAppColors.current.link,
        fontSize = 14.sp,
        fontWeight = FontWeight.SemiBold,
        modifier = Modifier.padding(top = 20.dp, bottom = 6.dp)
    )
}

/** A short list, and one page for each part. */
@Composable
fun SettingsPanel(
    page: SettingsPage,
    onPage: (SettingsPage?) -> Unit,
    uiState: ChatUiState,
    appearance: Appearance,
    dark: Boolean,
    versionName: String,
    actions: ChatActions,
    onOpenDeletions: () -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalAppColors.current
    Column(modifier.background(colors.surface)) {
        Row(
            Modifier.fillMaxWidth().padding(start = if (page.parent == null) 18.dp else 4.dp, end = 6.dp, top = 6.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            page.parent?.let { parent ->
                IconButton(onClick = { onPage(parent) }) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, "Volver", tint = colors.ink)
                }
            }
            Text(page.title, color = colors.ink, fontSize = 20.sp, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
            IconButton(onClick = { onPage(null) }) {
                Icon(Icons.Filled.Close, "Cerrar ajustes", tint = colors.ink)
            }
        }
        // Each page starts from its top.
        key(page) {
            Column(
                Modifier
                    .weight(1f)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 18.dp)
                    .padding(bottom = 20.dp)
            ) {
                when (page) {
                    SettingsPage.HOME -> Home(uiState, appearance, versionName, onPage)
                    SettingsPage.DEVICES -> DevicesPage(uiState, actions, onOpenDeletions) { onPage(SettingsPage.ADD_DEVICE) }
                    SettingsPage.ADD_DEVICE -> AddDevicePage(uiState, actions) { onPage(SettingsPage.DEVICES) }
                    SettingsPage.RECEIVE -> ReceivePage(uiState.keepConnected, actions.setKeepConnected)
                    SettingsPage.APPEARANCE -> AppearancePage(appearance, dark, actions.setAppearance)
                    SettingsPage.ASSISTANTS ->
                        RelayRows(uiState.relay, uiState.keepConnected, actions.linkRelay, actions.unlinkRelay)
                }
            }
        }
    }
}

/** Asked again on coming back from the settings of Android. */
@Composable
private fun rememberCanNotify(): Boolean {
    val context = LocalContext.current
    var canNotify by remember { mutableStateOf(Notifier.canShow(context)) }
    LifecycleResumeEffect(Unit) {
        canNotify = Notifier.canShow(context)
        onPauseOrDispose {}
    }
    return canNotify
}

@Composable
private fun Home(uiState: ChatUiState, appearance: Appearance, versionName: String, onPage: (SettingsPage) -> Unit) {
    val colors = LocalAppColors.current
    val devices = if (uiState.peers.isEmpty()) {
        "Ninguno emparejado"
    } else {
        "${uiState.peers.count { it.online }} de ${uiState.peers.size} en línea"
    }
    HomeRow(DevicesIcon, SettingsPage.DEVICES.title, devices) { onPage(SettingsPage.DEVICES) }

    val blocked = uiState.keepConnected && !rememberCanNotify()
    HomeRow(
        Icons.Outlined.Notifications,
        SettingsPage.RECEIVE.title,
        when {
            blocked -> "Android tiene apagados los avisos"
            uiState.keepConnected -> "También con la app cerrada"
            else -> "Solo con la app abierta"
        },
        if (blocked) colors.warn else colors.muted
    ) { onPage(SettingsPage.RECEIVE) }

    val theme = if (appearance.mode == ThemeMode.SYSTEM) "Según el sistema" else appearance.mode.label
    HomeRow(LookIcon, SettingsPage.APPEARANCE.title, "$theme · letra al ${appearance.zoom} %") {
        onPage(SettingsPage.APPEARANCE)
    }

    val relay = uiState.relay
    val (text, tone) = when {
        relay?.problem != null -> "Algo llegó y no se pudo guardar" to colors.error
        else -> when (relay?.status) {
            null, RelayStatusDto.OFF -> "Apagado" to colors.muted
            RelayStatusDto.NOT_LINKED -> "Sin vincular" to colors.muted
            RelayStatusDto.CONNECTING -> "Conectando…" to colors.muted
            RelayStatusDto.ON ->
                (if (relay.assistants.isEmpty()) "Conectado" else "Conectado: ${relay.assistants.joinToString()}") to colors.muted
            RelayStatusDto.RETRYING -> "Sin conexión, reintentando…" to colors.warn
            RelayStatusDto.STOPPED -> "Detenido. Entra para ver por qué" to colors.error
        }
    }
    HomeRow(AssistantIcon, SettingsPage.ASSISTANTS.title, text, tone) { onPage(SettingsPage.ASSISTANTS) }

    Text(
        "Transferencia Local, versión $versionName",
        color = colors.muted,
        fontSize = 13.sp,
        modifier = Modifier.padding(top = 18.dp)
    )
}

@Composable
private fun AppearancePage(appearance: Appearance, dark: Boolean, onChange: (Appearance) -> Unit) {
    val colors = LocalAppColors.current
    ZoomRow(appearance, onChange)
    Section("Tema")
    Segmented(ThemeMode.entries.map { it to it.label }, appearance.mode) { onChange(appearance.copy(mode = it)) }

    Section("Paleta")
    // One at a time; the first is the one in use now.
    var night by rememberSaveable { mutableStateOf(dark) }
    val half = if (appearance.mode == ThemeMode.SYSTEM) night else dark
    if (appearance.mode == ThemeMode.SYSTEM) {
        Segmented(listOf(false to "De día", true to "De noche"), night) { night = it }
        Spacer(Modifier.height(10.dp))
    }
    PaletteGrid(appearance, half, onChange)
    Fold("Crear mis colores", "Elegir fondo, texto y acento") { OwnColors(appearance, half, onChange) }
}

@Composable
private fun <T> Segmented(options: List<Pair<T, String>>, selected: T, onSelect: (T) -> Unit) {
    val colors = LocalAppColors.current
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(colors.other)
            .padding(3.dp)
            .selectableGroup()
    ) {
        for ((value, label) in options) {
            val on = value == selected
            Box(
                Modifier
                    .weight(1f)
                    .clip(RoundedCornerShape(10.dp))
                    .background(if (on) colors.accent else Color.Transparent)
                    .selectable(on, role = Role.RadioButton) { onSelect(value) }
                    .heightIn(min = 44.dp),
                contentAlignment = Alignment.Center
            ) {
                Text(label, color = if (on) colors.onAccent else colors.ink, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}

@Composable
private fun ReceivePage(keepConnected: Boolean, onChange: (Boolean) -> Unit) {
    val colors = LocalAppColors.current
    val context = LocalContext.current
    fun open(intent: Intent, otherwise: String) {
        try {
            context.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(context, otherwise, Toast.LENGTH_LONG).show()
        }
    }
    val inSettings = "Búscalo en los ajustes de Android, en Aplicaciones."
    Section("Con la app cerrada")
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(keepConnected, role = Role.Switch, onValueChange = onChange)
            .heightIn(min = 56.dp)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Column(Modifier.weight(1f).padding(end = 12.dp)) {
            Text("Seguir recibiendo y avisando", color = colors.ink)
            Text(
                "Muestra una notificación fija y usa algo más de batería.",
                color = colors.muted,
                fontSize = 13.sp
            )
        }
        Switch(checked = keepConnected, onCheckedChange = null)
    }
    val canNotify = rememberCanNotify()
    if (keepConnected) {
        if (!canNotify) {
            MoreRow("Avisos apagados en Android", "Toca para permitir las notificaciones", colors.warn) {
                open(
                    Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                        .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName),
                    inSettings
                )
            }
        }
        MoreRow("¿Deja de recibir con la pantalla apagada?", "En Batería, elige «Sin restricciones»") {
            open(
                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
                    .setData(Uri.fromParts("package", context.packageName, null)),
                inSettings
            )
        }
    }
    Section("Archivos recibidos")
    MoreRow("Carpeta Descargas", "Ahí queda todo lo que llega") {
        open(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS), "Abre la app Archivos y entra a Descargas.")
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
    Section("Este equipo")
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
        MoreRow("Escanear el código del PC", "En el PC: Ajustes, Asistentes, Vincular un Android") { scanning = true }
    }
    if (relay.linked) {
        if (!keepConnected) {
            Text(
                "Con «Seguir recibiendo y avisando» apagado, solo recibe con la app abierta.",
                color = colors.muted,
                fontSize = 13.sp
            )
        }
        MoreRow("Desvincular", "Este equipo deja de recibir fuera de casa") { unlinking = true }
    }
    Fold("Por dónde pasa la información") {
        Text(
            "Lo que envían tus asistentes pasa por tu cuenta de Cloudflare, que técnicamente podría verlo al " +
                "llegar. Lo que espera a un equipo apagado se guarda cifrado, hasta 7 días.",
            color = colors.muted,
            fontSize = 13.sp
        )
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
                cap = StrokeCap.Round
            )
            val center = Offset(pad + value * (size.width - 2 * pad), y)
            drawCircle(Color.Black, 13.dp.toPx(), center, style = Stroke(2.dp.toPx()))
            drawCircle(Color.White, 11.dp.toPx(), center, style = Stroke(3.dp.toPx()))
        }
    }
}

/** Row that opens something else. */
@Composable
internal fun MoreRow(title: String, detail: String, tone: Color = LocalAppColors.current.muted, onClick: () -> Unit) {
    val colors = LocalAppColors.current
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = 56.dp)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, color = colors.ink)
            if (detail.isNotEmpty()) Text(detail, color = tone, fontSize = 13.sp)
        }
        Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = colors.muted)
    }
}

@Composable
private fun HomeRow(
    icon: ImageVector,
    title: String,
    detail: String,
    tone: Color = LocalAppColors.current.muted,
    onClick: () -> Unit
) {
    val colors = LocalAppColors.current
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = 70.dp)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Box(
            Modifier.size(42.dp).background(colors.mine, RoundedCornerShape(12.dp)),
            contentAlignment = Alignment.Center
        ) { Icon(icon, null, Modifier.size(22.dp), tint = colors.ink) }
        Column(Modifier.weight(1f).padding(horizontal = 14.dp)) {
            Text(title, color = colors.ink)
            Text(detail, color = tone, fontSize = 13.sp)
        }
        Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = colors.muted)
    }
}

/** Row that opens in place what is seldom needed. */
@Composable
internal fun Fold(title: String, detail: String = "", dot: Color? = null, body: @Composable () -> Unit) {
    val colors = LocalAppColors.current
    var open by rememberSaveable { mutableStateOf(false) }
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .clickable(
                onClickLabel = if (open) "Ocultar" else "Mostrar",
                role = Role.Button
            ) { open = !open }
            .heightIn(min = 56.dp)
            .padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Column(Modifier.weight(1f)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (dot != null) {
                    Spacer(Modifier.size(8.dp).background(dot, CircleShape))
                    Spacer(Modifier.width(8.dp))
                }
                Text(title, color = colors.ink)
            }
            if (detail.isNotEmpty()) Text(detail, color = colors.muted, fontSize = 13.sp)
        }
        Icon(if (open) Icons.Filled.KeyboardArrowUp else Icons.Filled.KeyboardArrowDown, null, tint = colors.muted)
    }
    if (open) Column(Modifier.fillMaxWidth().padding(bottom = 10.dp)) { body() }
}

private fun lineIcon(name: String, path: String): ImageVector =
    ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f).addPath(
        pathData = PathParser().parsePathString(path).toNodes(),
        stroke = SolidColor(Color.Black),
        strokeLineWidth = 1.8f,
        strokeLineCap = StrokeCap.Round,
        strokeLineJoin = StrokeJoin.Round
    ).build()

private val DevicesIcon by lazy { lineIcon("Equipos", "M3,5h12v9H3zM6,18h6M17,9h4v10h-4z") }
private val LookIcon by lazy { lineIcon("Apariencia", "M3.5,18.5L8.5,5.5l5,13M5.4,14h6.2M15,18.5l3,-7.5l3,7.5M16.1,16h3.8") }
private val AssistantIcon by lazy { lineIcon("Asistentes", "M4.5,8.5h15V19h-15zM12,8.5V4M9,12.5V15M15,12.5V15") }
