package com.transferencialocal.ui

import android.graphics.Bitmap
import android.graphics.Color
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.transferencialocal.ChatUiState
import com.transferencialocal.Deletion
import com.transferencialocal.ui.theme.LocalAppColors
import kotlinx.coroutines.delay
import uniffi.core_ffi.PairingPayloadDto
import uniffi.core_ffi.PeerDto
import java.util.Locale

@Composable
private fun Note(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, color = LocalAppColors.current.muted, fontSize = 13.sp, lineHeight = 18.sp)
}

/** The panel covers the notices of the chat, so what goes wrong here is said here too. */
@Composable
private fun PairingStatus(uiState: ChatUiState, actions: ChatActions) {
    val colors = LocalAppColors.current
    uiState.errorMessage?.let {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(it, Modifier.weight(1f), color = colors.error, fontSize = 14.sp)
            TextButton(onClick = actions.dismissError) { Text("Cerrar") }
        }
    }
    uiState.pairingStatusMessage?.let {
        Text(it, Modifier.padding(vertical = 8.dp), color = colors.ink, fontSize = 14.sp)
    }
}

@Composable
fun MainButton(label: String, enabled: Boolean = true, onClick: () -> Unit) {
    val colors = LocalAppColors.current
    Button(
        onClick = onClick,
        enabled = enabled,
        colors = ButtonDefaults.buttonColors(colors.accent, colors.onAccent),
        modifier = Modifier.fillMaxWidth().padding(vertical = 6.dp).heightIn(min = 48.dp)
    ) { Text(label) }
}

@Composable
fun DevicesPage(uiState: ChatUiState, actions: ChatActions, onOpenDeletions: () -> Unit, onAdd: () -> Unit) {
    val colors = LocalAppColors.current
    var removing by remember { mutableStateOf<PeerDto?>(null) }
    removing?.let { peer ->
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text("¿Quitar «${peer.displayName}»?") },
            text = {
                Text(
                    "Este equipo dejará de conectarse con él, pero no se borra lo que ya recibió.\n\n" +
                        "Solo afecta a este equipo: si lo perdiste, quítalo también en tus otros equipos.\n\n" +
                        "Si te equivocas, puedes volver a emparejarlo."
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    actions.revokePeer(peer.deviceIdHex)
                    removing = null
                }) { Text("Quitar", color = colors.error) }
            },
            dismissButton = { TextButton(onClick = { removing = null }) { Text("Cancelar") } }
        )
    }

    PairingStatus(uiState, actions)
    Section("Este equipo")
    MoreRow(uiState.localInfo?.displayName.orEmpty(), "Toca para cambiar el nombre que ven los otros") { actions.rename("") }

    Section("Tus otros equipos")
    if (uiState.peers.isEmpty()) Note("Aún no hay equipos emparejados.")
    for (peer in uiState.peers) {
        key(peer.deviceIdHex) {
            Fold(
                peer.displayName,
                if (peer.online) "En línea" else "Desconectado",
                dot = if (peer.online) colors.ok else colors.muted
            ) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(onClick = { actions.rename(peer.deviceIdHex) }) { Text("Cambiar nombre", color = colors.ink) }
                    OutlinedButton(onClick = { removing = peer }) { Text("Quitar", color = colors.error) }
                }
                val address = peer.lastAddr?.takeIf { it.isNotBlank() } ?: "sin dirección conocida"
                Note("Huella ${peer.certFpHex.take(16)}… · $address", Modifier.padding(top = 4.dp))
            }
        }
    }
    if (uiState.peers.size > 2) Note("Si reemplazaste alguno de estos equipos, quita el antiguo.")
    MainButton("Agregar un equipo", onClick = onAdd)

    Section("Mensajes borrados")
    MoreRow("Borrados pendientes", Deletion.summary(uiState.meta), onClick = onOpenDeletions)

    uiState.localInfo?.let { info ->
        Section("Detalles")
        Fold("Red de este equipo") {
            val address = if (info.localIps.isEmpty()) "Sin red local" else "Dirección ${info.localIps.joinToString()}"
            Note("$address · puerto UDP ${info.syncPort}")
        }
    }
}

@Composable
fun ColumnScope.AddDevicePage(uiState: ChatUiState, actions: ChatActions, onAdded: () -> Unit) {
    var scanning by rememberSaveable { mutableStateOf(false) }

    // Devices nearby that are showing their code.
    LaunchedEffect(Unit) {
        while (true) {
            actions.refreshPairingHosts()
            delay(2_000L)
        }
    }
    val before = rememberSaveable { uiState.peers.size }
    LaunchedEffect(uiState.peers.size) { if (uiState.peers.size > before) onAdded() }

    PairingStatus(uiState, actions)
    if (scanning) {
        QrScannerView(
            onQrDetected = {
                scanning = false
                actions.pairWithQr(it)
            },
            onCancel = { scanning = false },
            cancelLabel = "Cancelar"
        )
        return
    }
    Text(
        "En el otro equipo entra a Ajustes, Equipos, Agregar un equipo, y escanea el código que muestra.",
        color = LocalAppColors.current.ink
    )
    Note("El otro equipo recibirá todo el historial del chat.", Modifier.padding(vertical = 6.dp))
    MainButton("Escanear el código", uiState.isRunning) { scanning = true }

    Fold("Mostrar un código aquí", "Para que otro Android escanee este") {
        val payload = uiState.activePairingPayload
        if (payload == null) {
            Note("Sirve por 60 segundos. Un PC no puede escanear: con un PC, escanea desde aquí.")
            MainButton("Mostrar el código", uiState.isRunning, actions.startPairing)
        } else {
            OwnCode(payload, actions.cancelPairing)
        }
    }
    Fold("¿No puedes escanear?", "Escribe la dirección y el código del otro equipo") { WrittenCode(uiState, actions) }
}

@Composable
private fun OwnCode(payload: PairingPayloadDto, onCancel: () -> Unit) {
    val colors = LocalAppColors.current
    fun left() = ((payload.expiresAtMs.toLong() - System.currentTimeMillis()) / 1000L).coerceAtLeast(0L)
    var seconds by remember(payload.sessionId) { mutableLongStateOf(left()) }
    LaunchedEffect(payload.sessionId) {
        while (seconds > 0L) {
            delay(1_000L)
            seconds = left()
        }
    }
    val qr = remember(payload.qrUri) { generateQrBitmap(payload.qrUri, sizePx = 512) }
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
        if (qr != null) Image(qr, "Código QR de emparejamiento", Modifier.size(230.dp))
        Text("Vence en $seconds s", Modifier.padding(vertical = 6.dp), color = colors.ink)
        Note("Dirección")
        Text(payload.addr, color = colors.ink, fontFamily = FontFamily.Monospace)
        Note("Código", Modifier.padding(top = 4.dp))
        Text(payload.manualCode, color = colors.ink, fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Bold)
        TextButton(onClick = onCancel) { Text("Dejar de mostrar el código") }
    }
}

@Composable
private fun WrittenCode(uiState: ChatUiState, actions: ChatActions) {
    var address by rememberSaveable { mutableStateOf("") }
    var code by rememberSaveable { mutableStateOf("") }
    for (host in uiState.discoveredPairingHosts) {
        MoreRow(host.displayName, "Toca para usar su dirección, ${host.addr}") { address = host.addr }
    }
    OutlinedTextField(
        value = address,
        onValueChange = { address = it },
        label = { Text("Dirección") },
        placeholder = { Text("192.168.1.50:54321") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth()
    )
    OutlinedTextField(
        value = code,
        onValueChange = { code = it.uppercase(Locale.ROOT).take(12) },
        label = { Text("Código de 8 letras y números") },
        placeholder = { Text("ABCD-EFGH") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth().padding(top = 8.dp)
    )
    MainButton("Conectar", uiState.isRunning && address.isNotBlank() && code.isNotBlank()) {
        actions.pairWithManual(address, code)
    }
}

private fun generateQrBitmap(content: String, sizePx: Int): ImageBitmap? {
    return try {
        val hints = mapOf(EncodeHintType.MARGIN to 1)
        val matrix = QRCodeWriter().encode(content, BarcodeFormat.QR_CODE, sizePx, sizePx, hints)
        val width = matrix.width
        val height = matrix.height
        val pixels = IntArray(width * height)
        for (y in 0 until height) {
            val rowOffset = y * width
            for (x in 0 until width) {
                pixels[rowOffset + x] = if (matrix.get(x, y)) Color.BLACK else Color.WHITE
            }
        }
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        bitmap.setPixels(pixels, 0, width, 0, 0, width, height)
        bitmap.asImageBitmap()
    } catch (_: Exception) {
        null
    }
}
