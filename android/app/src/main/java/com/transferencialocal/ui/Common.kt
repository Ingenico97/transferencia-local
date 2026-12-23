package com.transferencialocal.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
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
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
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
