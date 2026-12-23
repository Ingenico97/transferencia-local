package com.transferencialocal.ui

import android.content.Intent
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.unit.dp
import com.transferencialocal.ChatUiState
import com.transferencialocal.TextSegment
import com.transferencialocal.UrlValidation
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto
import java.text.DateFormat
import java.util.Date
import java.util.Locale

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatScreen(
    uiState: ChatUiState,
    onSendText: (String) -> Unit,
    onSendAttachment: (Uri, Boolean) -> Unit,
    onLoadOlderMessages: () -> Unit,
    onOpenFile: (localLocator: String, mimeType: String?) -> Unit,
    onRetryDownload: (blake3Hex: String) -> Unit,
    onOpenUrl: (String) -> Unit,
    onNavigateToPairing: () -> Unit,
    onDismissWarning: () -> Unit,
    onDismissError: () -> Unit
) {
    val context = LocalContext.current
    var draftText by rememberSaveable { mutableStateOf("") }
    val listState = rememberLazyListState()

    val openDocumentLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenDocument()
    ) { uri ->
        if (uri != null) {
            val persistable = try {
                context.contentResolver.takePersistableUriPermission(
                    uri,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION
                )
                true
            } catch (_: SecurityException) {
                false
            } catch (_: UnsupportedOperationException) {
                false
            }
            onSendAttachment(uri, persistable)
        }
    }

    val newestMsgId = uiState.messages.lastOrNull()?.msgId
    LaunchedEffect(newestMsgId) {
        if (uiState.messages.isNotEmpty()) {
            listState.animateScrollToItem(uiState.messages.lastIndex)
        }
    }

    val onlineCount = uiState.peers.count { it.online }
    val subtitle = when {
        !uiState.isInitialized -> "Iniciando..."
        uiState.activeTransferCount > 0 ->
            "$onlineCount/${uiState.peers.size} en línea · ${uiState.activeTransferCount} transferencia(s) activa(s)"
        uiState.peers.isEmpty() -> "Sin equipos emparejados"
        else -> "$onlineCount/${uiState.peers.size} equipo(s) en línea"
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(
                            text = "Transferencia Local",
                            style = MaterialTheme.typography.titleMedium
                        )
                        Text(
                            text = subtitle,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                },
                actions = {
                    TextButton(onClick = onNavigateToPairing) {
                        Text("Emparejar")
                    }
                }
            )
        },
        bottomBar = {
            Surface(
                tonalElevation = 3.dp,
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .imePadding()
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 8.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    IconButton(
                        onClick = { openDocumentLauncher.launch(arrayOf("*/*")) },
                        enabled = uiState.isInitialized && !uiState.isSendingAttachment
                    ) {
                        if (uiState.isSendingAttachment) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(20.dp),
                                strokeWidth = 2.dp
                            )
                        } else {
                            Icon(
                                imageVector = Icons.Filled.Add,
                                contentDescription = "Adjuntar archivo"
                            )
                        }
                    }

                    OutlinedTextField(
                        value = draftText,
                        onValueChange = { draftText = it },
                        placeholder = { Text("Escribe un mensaje o pega un enlace...") },
                        modifier = Modifier.weight(1f),
                        maxLines = 4,
                        enabled = uiState.isInitialized
                    )

                    Spacer(modifier = Modifier.width(4.dp))

                    IconButton(
                        onClick = {
                            val toSend = draftText.trim()
                            if (toSend.isNotEmpty()) {
                                onSendText(toSend)
                                draftText = ""
                            }
                        },
                        enabled = uiState.isInitialized && draftText.isNotBlank()
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.Send,
                            contentDescription = "Enviar mensaje"
                        )
                    }
                }
            }
        }
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
        ) {
            if (uiState.errorMessage != null) {
                BannerCard(
                    text = uiState.errorMessage,
                    isError = true,
                    onDismiss = onDismissError
                )
            }
            if (uiState.bannerWarning != null) {
                BannerCard(
                    text = uiState.bannerWarning,
                    isError = false,
                    onDismiss = onDismissWarning
                )
            }

            if (uiState.messages.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(24.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Text(
                            text = "Tu hilo local está vacío",
                            style = MaterialTheme.typography.titleMedium
                        )
                        Text(
                            text = if (uiState.peers.isEmpty()) {
                                "Toca \"Emparejar\" para vincular tu computador u otro dispositivo en la misma red Wi-Fi."
                            } else {
                                "Envía una nota, un enlace o un archivo para sincronizarlo en red local."
                            },
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            } else {
                LazyColumn(
                    state = listState,
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    if (uiState.hasMoreHistory) {
                        item(key = "load_older") {
                            Box(
                                modifier = Modifier.fillMaxWidth(),
                                contentAlignment = Alignment.Center
                            ) {
                                TextButton(onClick = onLoadOlderMessages) {
                                    Text("Cargar mensajes anteriores")
                                }
                            }
                        }
                    }

                    items(items = uiState.messages, key = { it.msgId }) { msg ->
                        MessageBubble(
                            msg = msg,
                            downloadError = msg.blake3Hex?.let { uiState.downloadErrors[it] },
                            anyPeerOnline = onlineCount > 0,
                            onOpenFile = onOpenFile,
                            onRetryDownload = onRetryDownload,
                            onOpenUrl = onOpenUrl
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun BannerCard(
    text: String,
    isError: Boolean,
    onDismiss: () -> Unit
) {
    val containerColor = if (isError) {
        MaterialTheme.colorScheme.errorContainer
    } else {
        MaterialTheme.colorScheme.secondaryContainer
    }
    val contentColor = if (isError) {
        MaterialTheme.colorScheme.onErrorContainer
    } else {
        MaterialTheme.colorScheme.onSecondaryContainer
    }

    Card(
        colors = CardDefaults.cardColors(
            containerColor = containerColor,
            contentColor = contentColor
        ),
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 4.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = text,
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.weight(1f)
            )
            IconButton(onClick = onDismiss, modifier = Modifier.size(28.dp)) {
                Icon(
                    imageVector = Icons.Filled.Close,
                    contentDescription = "Cerrar aviso",
                    modifier = Modifier.size(16.dp)
                )
            }
        }
    }
}

@Composable
private fun MessageBubble(
    msg: MessageDto,
    downloadError: String?,
    anyPeerOnline: Boolean,
    onOpenFile: (localLocator: String, mimeType: String?) -> Unit,
    onRetryDownload: (blake3Hex: String) -> Unit,
    onOpenUrl: (String) -> Unit
) {
    val alignment = if (msg.isLocal) Alignment.CenterEnd else Alignment.CenterStart
    val containerColor = if (msg.isLocal) {
        MaterialTheme.colorScheme.primaryContainer
    } else {
        MaterialTheme.colorScheme.surfaceVariant
    }

    Box(
        modifier = Modifier.fillMaxWidth(),
        contentAlignment = alignment
    ) {
        Card(
            shape = RoundedCornerShape(12.dp),
            colors = CardDefaults.cardColors(containerColor = containerColor),
            modifier = Modifier.widthIn(max = 320.dp)
        ) {
            Column(
                modifier = Modifier.padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                when (msg.kind) {
                    MessageKindDto.TEXT -> {
                        val content = msg.text.orEmpty()
                        ValidatedLinkText(text = content, onOpenUrl = onOpenUrl)
                    }

                    MessageKindDto.ATTACHMENT -> {
                        AttachmentBubbleContent(
                            msg = msg,
                            downloadError = downloadError,
                            anyPeerOnline = anyPeerOnline,
                            onOpenFile = onOpenFile,
                            onRetryDownload = onRetryDownload,
                            onOpenUrl = onOpenUrl
                        )
                    }
                }

                Text(
                    text = formatTimestamp(msg.createdAtMs),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.align(Alignment.End)
                )
            }
        }
    }
}

@Composable
private fun AttachmentBubbleContent(
    msg: MessageDto,
    downloadError: String?,
    anyPeerOnline: Boolean,
    onOpenFile: (localLocator: String, mimeType: String?) -> Unit,
    onRetryDownload: (blake3Hex: String) -> Unit,
    onOpenUrl: (String) -> Unit
) {
    val fileName = msg.sanitizedName ?: msg.originalName ?: "Archivo"
    val sizeLabel = msg.sizeBytes?.let { formatByteSize(it) } ?: "Tamaño desconocido"
    val mimeLabel = msg.mimeType ?: "application/octet-stream"

    Text(
        text = fileName,
        style = MaterialTheme.typography.titleSmall,
        fontWeight = FontWeight.SemiBold
    )
    Text(
        text = "$sizeLabel · $mimeLabel",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant
    )

    if (!msg.text.isNullOrBlank()) {
        ValidatedLinkText(text = msg.text!!, onOpenUrl = onOpenUrl)
    }

    // A failure replaces the progress bar, which would look like it is still advancing.
    if (downloadError != null && msg.blobState !is BlobStateDto.Available) {
        DownloadProblem(downloadError, msg.blake3Hex, onRetryDownload)
        return
    }

    when (val state = msg.blobState) {
        is BlobStateDto.Available -> {
            val locator = msg.localLocator
            if (!locator.isNullOrBlank()) {
                Button(
                    onClick = { onOpenFile(locator, msg.mimeType) },
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp)
                ) {
                    Text("Abrir")
                }
            } else {
                Text(
                    text = "Disponible en Descargas",
                    style = MaterialTheme.typography.bodySmall
                )
            }
        }

        is BlobStateDto.Partial -> {
            val total = state.totalBytes.toDouble().coerceAtLeast(1.0)
            val progress = (state.receivedBytes.toDouble() / total).toFloat().coerceIn(0f, 1f)
            LinearProgressIndicator(
                progress = { progress },
                modifier = Modifier.fillMaxWidth()
            )
            val label = if (anyPeerOnline) "Descargando" else "En pausa hasta reconectar"
            Text(
                text = "$label: ${formatByteSize(state.receivedBytes)} / ${formatByteSize(state.totalBytes)}",
                style = MaterialTheme.typography.bodySmall
            )
        }

        is BlobStateDto.Pending, null -> {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
            Text(
                text = "Esperando descarga desde un equipo en línea...",
                style = MaterialTheme.typography.bodySmall
            )
            RetryButton("Reintentar descarga", msg.blake3Hex, onRetryDownload)
        }

        is BlobStateDto.UnavailableAtSource -> DownloadProblem(
            text = "Archivo no disponible en el origen",
            hash = msg.blake3Hex,
            onRetryDownload = onRetryDownload
        )

        is BlobStateDto.SourceChanged -> DownloadProblem(
            text = "El archivo original cambió después de enviarse. Pide que lo envíen otra vez.",
            hash = msg.blake3Hex,
            onRetryDownload = onRetryDownload
        )
    }
}

@Composable
private fun DownloadProblem(
    text: String,
    hash: String?,
    onRetryDownload: (blake3Hex: String) -> Unit
) {
    Text(
        text = text,
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.error
    )
    RetryButton("Reintentar", hash, onRetryDownload)
}

@Composable
private fun RetryButton(
    label: String,
    hash: String?,
    onRetryDownload: (blake3Hex: String) -> Unit
) {
    if (hash.isNullOrBlank()) return
    OutlinedButton(
        onClick = { onRetryDownload(hash) },
        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp)
    ) {
        Icon(
            imageVector = Icons.Filled.Refresh,
            contentDescription = null,
            modifier = Modifier.size(16.dp)
        )
        Spacer(modifier = Modifier.width(6.dp))
        Text(label)
    }
}

@Composable
private fun ValidatedLinkText(
    text: String,
    onOpenUrl: (String) -> Unit
) {
    val linkColor = MaterialTheme.colorScheme.primary
    val annotated = remember(text, linkColor) {
        val segments = UrlValidation.extractTextSegments(text)
        buildAnnotatedString {
            for (segment in segments) {
                when (segment) {
                    is TextSegment.Plain -> append(segment.text)
                    is TextSegment.Link -> {
                        val link = LinkAnnotation.Clickable(
                            tag = "http_url",
                            styles = TextLinkStyles(
                                style = SpanStyle(
                                    color = linkColor,
                                    textDecoration = TextDecoration.Underline
                                )
                            ),
                            linkInteractionListener = { onOpenUrl(segment.url) }
                        )
                        withLink(link) {
                            append(segment.text)
                        }
                    }
                }
            }
        }
    }
    Text(
        text = annotated,
        style = MaterialTheme.typography.bodyMedium
    )
}

private fun formatByteSize(bytes: ULong): String {
    val value = bytes.toDouble()
    return when {
        value < 1024.0 -> "${bytes} B"
        value < 1024.0 * 1024.0 -> String.format(Locale.US, "%.1f KiB", value / 1024.0)
        value < 1024.0 * 1024.0 * 1024.0 -> String.format(
            Locale.US,
            "%.1f MiB",
            value / (1024.0 * 1024.0)
        )
        else -> String.format(Locale.US, "%.2f GiB", value / (1024.0 * 1024.0 * 1024.0))
    }
}

private fun formatTimestamp(createdAtMs: ULong): String {
    val millis = createdAtMs.coerceAtMost(Long.MAX_VALUE.toULong()).toLong()
    return DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(millis))
}
