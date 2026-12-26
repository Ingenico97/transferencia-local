package com.transferencialocal.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.net.Uri
import android.os.Build
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.transferencialocal.ui.theme.LocalAppColors

fun copyText(context: Context, text: String, done: String) {
    val clipboard = context.getSystemService(ClipboardManager::class.java) ?: return
    try {
        clipboard.setPrimaryClip(ClipData.newPlainText("Transferencia Local", text))
        // Android 13 and later already shows its own notice.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            Toast.makeText(context, done, Toast.LENGTH_SHORT).show()
        }
    } catch (_: RuntimeException) {
        Toast.makeText(context, "No se pudo copiar.", Toast.LENGTH_SHORT).show()
    }
}

/** The image itself, ready to paste in other apps. */
fun copyImage(context: Context, locator: String, name: String) {
    val clipboard = context.getSystemService(ClipboardManager::class.java) ?: return
    try {
        clipboard.setPrimaryClip(ClipData.newUri(context.contentResolver, name, Uri.parse(locator)))
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            Toast.makeText(context, "Imagen copiada", Toast.LENGTH_SHORT).show()
        }
    } catch (_: RuntimeException) {
        Toast.makeText(context, "No se pudo copiar la imagen.", Toast.LENGTH_SHORT).show()
    }
}

/** Material's "content paste", which the basic set of icons does not bring. */
val PasteIcon: ImageVector by lazy {
    ImageVector.Builder("Pegar", 24.dp, 24.dp, 24f, 24f).addPath(
        pathData = PathParser().parsePathString(
            "M19,2h-4.18C14.4,0.84 13.3,0 12,0c-1.3,0 -2.4,0.84 -2.82,2L5,2C3.9,2 3,2.9 3,4v16c0,1.1 0.9,2 2,2h14" +
                "c1.1,0 2,-0.9 2,-2L21,4C21,2.9 20.1,2 19,2zM12,2c0.55,0 1,0.45 1,1s-0.45,1 -1,1c-0.55,0 -1,-0.45 -1,-1" +
                "S11.45,2 12,2zM19,20L5,20L5,4h2v3h10L17,4h2V20z"
        ).toNodes(),
        fill = SolidColor(Color.Black)
    ).build()
}

/** Material's "content copy", which is not in the basic set either. */
val CopyIcon: ImageVector by lazy {
    ImageVector.Builder("Copiar", 24.dp, 24.dp, 24f, 24f).addPath(
        pathData = PathParser().parsePathString(
            "M16,1L4,1c-1.1,0 -2,0.9 -2,2v14h2L4,3h12L16,1zM19,5L8,5c-1.1,0 -2,0.9 -2,2v14c0,1.1 0.9,2 2,2h11" +
                "c1.1,0 2,-0.9 2,-2L21,7c0,-1.1 -0.9,-2 -2,-2zM19,21L8,21L8,7h11v14z"
        ).toNodes(),
        fill = SolidColor(Color.Black)
    ).build()
}

/** Name of a device; [own] is this one. */
@Composable
fun RenameDialog(own: Boolean, initial: String, announced: String, onSave: (String) -> Unit, onDismiss: () -> Unit) {
    var text by rememberSaveable { mutableStateOf(initial) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (own) "Nombre de este equipo" else "Nombre del equipo") },
        text = {
            Column {
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it.take(40) },
                    placeholder = { Text(announced.ifEmpty { "Por ejemplo, PC de la casa" }, maxLines = 1) },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences)
                )
                Text(
                    if (own) {
                        "Así te verán tus otros equipos."
                    } else {
                        "Solo cambia en este equipo. Déjalo vacío para volver al nombre original."
                    },
                    fontSize = 13.sp,
                    modifier = Modifier.padding(top = 8.dp)
                )
            }
        },
        confirmButton = {
            Button(onClick = { onSave(text) }, enabled = !own || text.isNotBlank()) { Text("Guardar") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancelar") } }
    )
}

@Composable
fun rememberCopy(text: String, done: String): () -> Unit {
    val context = LocalContext.current
    return remember(context, text, done) { { copyText(context, text, done) } }
}

@Composable
fun SmallLink(label: String, onClick: () -> Unit, modifier: Modifier = Modifier) {
    Text(
        text = label,
        color = LocalAppColors.current.link,
        fontSize = 13.sp,
        fontWeight = FontWeight.SemiBold,
        modifier = modifier
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = 36.dp)
            .wrapContentHeight()
            .padding(horizontal = 2.dp)
    )
}

/** Screen that covers the chat, with a way back and one action. */
@Composable
fun FullScreen(
    title: String,
    onClose: () -> Unit,
    action: @Composable () -> Unit,
    content: @Composable (Modifier) -> Unit
) {
    val colors = LocalAppColors.current
    Column(
        Modifier
            .fillMaxSize()
            .background(colors.surface)
            // Nothing behind it may receive the touches.
            .clickable(enabled = false) {}
            .systemBarsPadding()
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 60.dp)
                .padding(end = 8.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            IconButton(onClick = onClose) {
                Icon(Icons.AutoMirrored.Filled.ArrowBack, "Volver al chat", tint = colors.ink)
            }
            Text(
                text = title,
                color = colors.ink,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f)
            )
            action()
        }
        HorizontalDivider(color = colors.line)
        content(Modifier.weight(1f))
    }
}
