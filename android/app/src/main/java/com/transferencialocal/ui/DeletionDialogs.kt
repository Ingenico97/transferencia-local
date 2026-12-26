package com.transferencialocal.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.transferencialocal.ChatUiState
import com.transferencialocal.DeleteAsk
import com.transferencialocal.DeleteDecision
import com.transferencialocal.DeleteForm
import com.transferencialocal.DeletePlace
import com.transferencialocal.Deletion
import com.transferencialocal.ui.theme.LocalAppColors
import uniffi.core_ffi.MessageDto
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

@Composable
fun DeleteDialog(
    form: DeleteForm,
    messages: List<MessageDto>,
    fileName: String?,
    uiState: ChatUiState,
    onChange: (DeleteForm) -> Unit,
    onDismiss: () -> Unit,
    onDelete: (DeleteDecision) -> Unit
) {
    val colors = LocalAppColors.current
    val (_, batch, place, chosen, alsoFile) = form
    // Devices connect and disconnect while the person decides.
    val ask = DeleteAsk.of(messages, batch, uiState.localInfo?.deviceIdHex.orEmpty(), uiState.meta, uiState.peers)
        .copy(place = place, chosen = chosen, alsoFile = alsoFile)
    val decision = ask.decision

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(ask.title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                if (ask.targets.isEmpty()) {
                    Text("Se borra de este equipo.")
                } else {
                    Column(Modifier.selectableGroup()) {
                        Choice("Solo en este equipo", place == DeletePlace.HERE) { onChange(form.copy(place = DeletePlace.HERE)) }
                        Choice("En todos mis equipos", place == DeletePlace.EVERYWHERE) { onChange(form.copy(place = DeletePlace.EVERYWHERE)) }
                        Choice("Elegir equipos", place == DeletePlace.CHOSEN) { onChange(form.copy(place = DeletePlace.CHOSEN)) }
                    }
                    when (place) {
                        DeletePlace.HERE -> Note("Los demás conservan su copia.")
                        DeletePlace.EVERYWHERE -> {
                            for (target in ask.targets) {
                                Text(
                                    "${target.name}: ${target.situation}",
                                    color = if (target.isOld) colors.warn else colors.muted,
                                    fontSize = 13.sp
                                )
                            }
                            Note("Tampoco llegará a los equipos que emparejes después. No se puede deshacer.")
                        }
                        DeletePlace.CHOSEN -> {
                            fun toggle(id: String) {
                                onChange(form.copy(chosen = if (id in chosen) chosen - id else chosen + id))
                            }
                            Check("Este equipo", null, false, ask.me in chosen) { toggle(ask.me) }
                            for (target in ask.targets) {
                                Check(target.name, target.situation, target.isOld, target.id in chosen) { toggle(target.id) }
                            }
                            Note("Los que no marques conservan su copia. No se puede deshacer.")
                        }
                    }
                }
                ask.warning?.let { Text(it, color = colors.warn, modifier = Modifier.padding(top = 8.dp)) }
                if (ask.offersFile) {
                    HorizontalDivider(Modifier.padding(vertical = 8.dp), color = colors.line)
                    val toggleFile = { onChange(form.copy(alsoFile = !alsoFile)) }
                    if (batch) {
                        Check("Borrar también los archivos recibidos", null, false, alsoFile, toggleFile)
                        if (place != DeletePlace.HERE) {
                            Note("En un PC van a la Papelera; en un celular se borran para siempre.")
                        }
                        Note("Se conservan los originales, los editados y los recibidos antes de la versión 0.5.0.")
                    } else if (place == DeletePlace.HERE) {
                        Check("Borrar también el archivo", fileName, false, alsoFile, toggleFile)
                    } else {
                        Check("Borrar también el archivo recibido", null, false, alsoFile, toggleFile)
                        Note(
                            "En un PC va a la Papelera; en un celular se borra para siempre. " +
                                "El original de quien lo envió no se toca."
                        )
                    }
                }
            }
        },
        confirmButton = {
            Button(onClick = { decision?.let(onDelete) }, enabled = decision != null) { Text("Borrar") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancelar") } }
    )
}

@Composable
private fun Note(text: String) {
    Text(text, color = LocalAppColors.current.muted, fontSize = 13.sp, modifier = Modifier.padding(top = 4.dp))
}

@Composable
private fun Choice(label: String, on: Boolean, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .selectable(on, role = Role.RadioButton, onClick = onClick)
            .heightIn(min = 48.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        RadioButton(selected = on, onClick = null)
        Text(label, Modifier.padding(start = 12.dp))
    }
}

@Composable
private fun Check(label: String, detail: String?, attention: Boolean, on: Boolean, onClick: () -> Unit) {
    val colors = LocalAppColors.current
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(on, role = Role.Checkbox) { onClick() }
            .heightIn(min = 48.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Checkbox(checked = on, onCheckedChange = null)
        Column(Modifier.padding(start = 12.dp, top = 4.dp, bottom = 4.dp)) {
            Text(label)
            if (!detail.isNullOrEmpty()) {
                Text(detail, color = if (attention) colors.warn else colors.muted, fontSize = 13.sp)
            }
        }
    }
}

private val dateFormat = DateTimeFormatter.ofPattern("dd-MM-yyyy 'a las' HH:mm", Locale.ROOT)

/** Every deletion that is waiting for a device, or that left a file behind. */
@Composable
fun DeletionsDialog(uiState: ChatUiState, onForget: (String) -> Unit, onForgetAll: () -> Unit, onDismiss: () -> Unit) {
    val colors = LocalAppColors.current
    val list = uiState.meta?.deletions.orEmpty().filter { it.needsAttention }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Borrados pendientes") },
        text = {
            if (list.isEmpty()) Text("No queda ninguno. Todos tus equipos confirmaron.")
            LazyColumn {
                items(list, key = { it.orderId }) { deletion ->
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        val at = Instant.ofEpochMilli(deletion.messageAtMs.toLong()).atZone(ZoneId.systemDefault())
                        Text(
                            (if (deletion.wasAttachment) "Archivo del " else "Mensaje del ") + dateFormat.format(at),
                            fontWeight = FontWeight.SemiBold
                        )
                        for (answer in deletion.answers) {
                            val text = answer.outcome?.label
                                ?: Deletion.pendingText(answer.deviceIdHex, uiState.meta, uiState.peers)
                            Text("${uiState.nameOf(answer.deviceIdHex)}: $text", color = colors.muted, fontSize = 13.sp)
                        }
                        if (!deletion.pending) SmallLink("Quitar de la lista", { onForget(deletion.orderId) })
                        HorizontalDivider(Modifier.padding(vertical = 4.dp), color = colors.line)
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Cerrar") } },
        dismissButton = {
            // The ones that wait for a device stay on the list.
            if (list.count { !it.pending } > 1) TextButton(onClick = onForgetAll) { Text("Quitar todos") }
        }
    )
}
