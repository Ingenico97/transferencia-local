package com.transferencialocal.ui

import android.os.Build
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.DialogProperties
import com.transferencialocal.ApkInstall
import com.transferencialocal.InstallStep
import com.transferencialocal.ui.theme.LocalAppColors

@Composable
fun InstallDialog(
    step: InstallStep,
    ownPackage: String,
    activeTransfers: Int,
    onInstall: () -> Unit,
    onOpenSettings: () -> Unit,
    onClose: () -> Unit
) {
    val colors = LocalAppColors.current
    val request = step.request
    AlertDialog(
        onDismissRequest = onClose,
        // An accidental tap outside must not cancel what is going on.
        properties = DialogProperties(dismissOnClickOutside = false),
        title = {
            Text(
                when (step) {
                    is InstallStep.Confirm -> "¿Instalar esta app?"
                    is InstallStep.Copying -> "Preparando la instalación"
                    is InstallStep.Waiting -> "Android está instalando"
                    is InstallStep.Failed -> "No se instaló"
                }
            )
        },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                request.appName?.let { Text(it, fontWeight = FontWeight.SemiBold) }
                Text(request.fileName)
                when (step) {
                    is InstallStep.Confirm -> {
                        request.packageName?.let { Text(it, color = colors.muted, fontSize = 13.sp) }
                        Text("Enviado por ${request.sender}, ${formatByteSize(request.sizeBytes.toULong())}")
                        ApkInstall.transferWarning(request.packageName, ownPackage, activeTransfers)
                            ?.let { Text(it, color = colors.warn) }
                        Text("Instálala solo si sabes qué es y confías en quien la envió.", fontSize = 14.sp)
                        if (!step.allowed) {
                            Text("Primero, Android te pedirá permitir que esta app instale otras. Después vuelve aquí.", fontSize = 14.sp)
                        }
                        if (Build.MANUFACTURER.equals("samsung", ignoreCase = true)) {
                            Text(
                                "Si Samsung la bloquea, revisa el Bloqueador automático en Ajustes, Seguridad y privacidad.",
                                color = colors.muted,
                                fontSize = 13.sp
                            )
                        }
                    }
                    is InstallStep.Copying -> LinearProgressIndicator(
                        progress = { (step.done.toFloat() / request.sizeBytes).coerceIn(0f, 1f) },
                        modifier = Modifier.fillMaxWidth()
                    )
                    is InstallStep.Waiting -> {
                        LinearProgressIndicator(Modifier.fillMaxWidth())
                        Text("Primero puede revisar la app; a veces tarda un poco.", color = colors.muted, fontSize = 13.sp)
                    }
                    is InstallStep.Failed -> Text(step.message)
                }
            }
        },
        confirmButton = {
            when (step) {
                is InstallStep.Confirm ->
                    if (step.allowed) {
                        Button(onClick = onInstall) { Text("Instalar") }
                    } else {
                        Button(onClick = onOpenSettings) { Text("Ir a Ajustes") }
                    }
                is InstallStep.Failed -> TextButton(onClick = onClose) { Text("Cerrar") }
                else -> TextButton(onClick = onClose) { Text("Cancelar") }
            }
        },
        dismissButton = {
            if (step is InstallStep.Confirm) TextButton(onClick = onClose) { Text("Cancelar") }
        }
    )
}
