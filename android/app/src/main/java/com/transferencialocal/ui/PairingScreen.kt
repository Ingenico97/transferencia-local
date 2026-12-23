package com.transferencialocal.ui

import android.graphics.Bitmap
import android.graphics.Color
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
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
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.transferencialocal.ChatUiState
import kotlinx.coroutines.delay
import uniffi.core_ffi.PeerDto
import java.util.Locale

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PairingScreen(
    uiState: ChatUiState,
    onBack: () -> Unit,
    onStartPairing: () -> Unit,
    onCancelPairing: () -> Unit,
    onPairWithQr: (String) -> Unit,
    onPairWithManual: (addr: String, manualCode: String) -> Unit,
    onRefreshPairingHosts: () -> Unit,
    onRevokePeer: (deviceIdHex: String) -> Unit,
    onRenamePeer: (String) -> Unit,
    onDismissError: () -> Unit,
    onClearPairingStatus: () -> Unit
) {
    var showScanner by rememberSaveable { mutableStateOf(false) }
    var manualAddr by rememberSaveable { mutableStateOf("") }
    var manualCode by rememberSaveable { mutableStateOf("") }
    var peerToRevoke by remember { mutableStateOf<PeerDto?>(null) }

    // Poll mDNS-discovered pairing hosts while this screen is visible.
    LaunchedEffect(Unit) {
        while (true) {
            onRefreshPairingHosts()
            delay(2_000L)
        }
    }

    // Confirmation dialog before revoking a trusted peer.
    val revokeCandidate = peerToRevoke
    if (revokeCandidate != null) {
        AlertDialog(
            onDismissRequest = { peerToRevoke = null },
            title = { Text("Revocar dispositivo") },
            text = {
                Text(
                    "Este equipo dejará de conectarse con \"${revokeCandidate.displayName}\", pero no se " +
                        "borra lo que ese dispositivo ya recibió.\n\nRevocar solo afecta a este equipo: si " +
                        "perdiste el dispositivo, revócalo también en tus otros equipos.\n\nSi te equivocas, " +
                        "puedes volver a emparejarlo."
                )
            },
            confirmButton = {
                Button(
                    colors = ButtonDefaults.buttonColors(
                        containerColor = MaterialTheme.colorScheme.error,
                        contentColor = MaterialTheme.colorScheme.onError
                    ),
                    onClick = {
                        onRevokePeer(revokeCandidate.deviceIdHex)
                        peerToRevoke = null
                    }
                ) {
                    Text("Revocar dispositivo")
                }
            },
            dismissButton = {
                TextButton(onClick = { peerToRevoke = null }) {
                    Text("Cancelar")
                }
            }
        )
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Emparejar y equipos") },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                            contentDescription = "Volver al chat"
                        )
                    }
                }
            )
        }
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp)
        ) {
            if (uiState.errorMessage != null) {
                Card(
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.errorContainer,
                        contentColor = MaterialTheme.colorScheme.onErrorContainer
                    )
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = uiState.errorMessage,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f)
                        )
                        TextButton(onClick = onDismissError) { Text("OK") }
                    }
                }
            }

            if (uiState.pairingStatusMessage != null) {
                Card(
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.secondaryContainer
                    )
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = uiState.pairingStatusMessage,
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f)
                        )
                        TextButton(onClick = onClearPairingStatus) { Text("OK") }
                    }
                }
            }

            // Local device info card
            uiState.localInfo?.let { info ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp)
                    ) {
                        Text(
                            text = "Este dispositivo: ${info.displayName}",
                            style = MaterialTheme.typography.titleSmall
                        )
                        Text(
                            text = "IPs LAN: ${info.localIps.joinToString(", ").ifEmpty { "sin red LAN" }} · Puerto UDP: ${info.syncPort}",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            }

            // Section 1: Host pairing (QR + short manual code, 60s ephemeral port)
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Text(
                        text = "1. Mostrar QR desde este dispositivo",
                        style = MaterialTheme.typography.titleMedium
                    )

                    val payload = uiState.activePairingPayload
                    if (payload == null) {
                        Text(
                            text = "Tendrás 60 segundos para escanear el código desde otro Android. Un PC no puede " +
                                "escanear: para conectar con un PC, muestra el QR en el PC y escanéalo aquí abajo.",
                            style = MaterialTheme.typography.bodySmall
                        )
                        Button(onClick = onStartPairing, enabled = uiState.isRunning) {
                            Text("Generar QR y código (60 s)")
                        }
                    } else {
                        var remainingSec by remember(payload.sessionId) {
                            mutableLongStateOf(
                                ((payload.expiresAtMs.toLong() - System.currentTimeMillis()) / 1000L)
                                    .coerceAtLeast(0L)
                            )
                        }
                        LaunchedEffect(payload.sessionId) {
                            while (remainingSec > 0L) {
                                delay(1_000L)
                                remainingSec =
                                    ((payload.expiresAtMs.toLong() - System.currentTimeMillis()) / 1000L)
                                        .coerceAtLeast(0L)
                            }
                        }

                        val qrBitmap = remember(payload.qrUri) {
                            generateQrBitmap(payload.qrUri, sizePx = 512)
                        }

                        if (qrBitmap != null) {
                            Image(
                                bitmap = qrBitmap,
                                contentDescription = "Código QR de emparejamiento",
                                modifier = Modifier
                                    .size(220.dp)
                                    .align(Alignment.CenterHorizontally)
                            )
                        }

                        Text(
                            text = "Dirección: ${payload.addr}",
                            style = MaterialTheme.typography.bodyMedium,
                            fontFamily = FontFamily.Monospace
                        )
                        Text(
                            text = "Código manual: ${payload.manualCode}",
                            style = MaterialTheme.typography.titleMedium,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold
                        )
                        Text(
                            text = "Expira en ${remainingSec} s",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        OutlinedButton(onClick = onCancelPairing) {
                            Text("Cancelar ventana de emparejamiento")
                        }
                    }
                }
            }

            // Section 2: Connect to another device (QR scan, mDNS host list, or short manual form)
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Text(
                        text = "2. Conectar a otro equipo",
                        style = MaterialTheme.typography.titleMedium
                    )
                    Text(
                        text = "Recomendado: en el otro equipo abre esta misma sección y pulsa el botón de 60 segundos, " +
                            "y escanea aquí el código QR. Emparejar comparte todo el historial del chat.",
                        style = MaterialTheme.typography.bodySmall
                    )

                    if (showScanner) {
                        QrScannerView(
                            onQrDetected = { scanned ->
                                showScanner = false
                                onPairWithQr(scanned)
                            },
                            onCancel = { showScanner = false }
                        )
                    } else {
                        Button(
                            onClick = { showScanner = true },
                            enabled = uiState.isRunning
                        ) {
                            Text("Escanear código QR")
                        }
                    }

                    HorizontalDivider()

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween
                    ) {
                        Text(
                            text = "Equipos listos para emparejar",
                            style = MaterialTheme.typography.titleSmall
                        )
                        IconButton(onClick = onRefreshPairingHosts) {
                            Icon(
                                imageVector = Icons.Filled.Refresh,
                                contentDescription = "Actualizar anfitriones"
                            )
                        }
                    }

                    if (uiState.discoveredPairingHosts.isEmpty()) {
                        Text(
                            text = "Ningún equipo cercano está mostrando su código en este momento.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    } else {
                        for (host in uiState.discoveredPairingHosts) {
                            Card(
                                colors = CardDefaults.cardColors(
                                    containerColor = MaterialTheme.colorScheme.surfaceVariant
                                ),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable { manualAddr = host.addr }
                            ) {
                                Column(modifier = Modifier.padding(10.dp)) {
                                    Text(
                                        text = host.displayName,
                                        style = MaterialTheme.typography.bodyMedium,
                                        fontWeight = FontWeight.Medium
                                    )
                                    Text(
                                        text = "${host.addr} (toca para completar dirección)",
                                        style = MaterialTheme.typography.bodySmall,
                                        fontFamily = FontFamily.Monospace
                                    )
                                }
                            }
                        }
                    }

                    HorizontalDivider()

                    Text(
                        text = "Solo si no puedes escanear: código manual",
                        style = MaterialTheme.typography.titleSmall
                    )
                    OutlinedTextField(
                        value = manualAddr,
                        onValueChange = { manualAddr = it },
                        label = { Text("Dirección (IP:puerto)") },
                        placeholder = { Text("192.168.1.50:54321") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )
                    OutlinedTextField(
                        value = manualCode,
                        onValueChange = { input ->
                            manualCode = input.uppercase(Locale.ROOT).take(12)
                        },
                        label = { Text("Código manual (8 caracteres)") },
                        placeholder = { Text("ABCDEFGH") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth()
                    )
                    Button(
                        onClick = { onPairWithManual(manualAddr, manualCode) },
                        enabled = uiState.isRunning && manualAddr.isNotBlank() && manualCode.isNotBlank()
                    ) {
                        Text("Conectar manualmente")
                    }
                }
            }

            // Section 3: Trusted peers list + Revoke
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = "3. Equipos emparejados (${uiState.peers.size})",
                        style = MaterialTheme.typography.titleMedium
                    )

                    if (uiState.peers.size > 2) {
                        Text(
                            text = "Aviso: tienes más de 2 equipos remotos emparejados. Recuerda revocar cualquier dispositivo antiguo que ya no utilices.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.tertiary
                        )
                    }

                    if (uiState.peers.isEmpty()) {
                        Text(
                            text = "Todavía no hay equipos emparejados.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    } else {
                        for (peer in uiState.peers) {
                            Card(
                                colors = CardDefaults.cardColors(
                                    containerColor = MaterialTheme.colorScheme.surfaceVariant
                                ),
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(12.dp),
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(
                                            text = "${peer.displayName} · ${if (peer.online) "En línea" else "Desconectado"}",
                                            style = MaterialTheme.typography.bodyMedium,
                                            fontWeight = FontWeight.Medium
                                        )
                                        Text(
                                            text = "Huella: ${peer.certFpHex.take(16)}…",
                                            style = MaterialTheme.typography.bodySmall,
                                            fontFamily = FontFamily.Monospace
                                        )
                                        if (!peer.lastAddr.isNullOrBlank()) {
                                            Text(
                                                text = "Última IP: ${peer.lastAddr}",
                                                style = MaterialTheme.typography.bodySmall,
                                                color = MaterialTheme.colorScheme.onSurfaceVariant
                                            )
                                        }
                                        SmallLink("Cambiar nombre", { onRenamePeer(peer.deviceIdHex) })
                                    }
                                    Spacer(modifier = Modifier.width(8.dp))
                                    OutlinedButton(
                                        onClick = { peerToRevoke = peer },
                                        colors = ButtonDefaults.outlinedButtonColors(
                                            contentColor = MaterialTheme.colorScheme.error
                                        )
                                    ) {
                                        Icon(
                                            imageVector = Icons.Filled.Delete,
                                            contentDescription = null,
                                            modifier = Modifier.size(16.dp)
                                        )
                                        Spacer(modifier = Modifier.width(4.dp))
                                        Text("Revocar dispositivo")
                                    }
                                }
                            }
                        }
                    }
                }
            }

            Spacer(modifier = Modifier.height(16.dp))
        }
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
