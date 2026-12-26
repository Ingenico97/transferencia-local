package com.transferencialocal

import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.ChatMetaDto
import uniffi.core_ffi.DeletionOutcomeDto
import uniffi.core_ffi.DeletionScopeDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto
import uniffi.core_ffi.PeerDto

/**
 * Deleting here, on every device or on some of them, and following how it goes.
 * `crates/desktop-app/src/deletion.rs` follows the same rules.
 */
enum class DeletePlace { HERE, EVERYWHERE, CHOSEN }

data class DeleteTarget(
    val id: String,
    val name: String,
    val online: Boolean,
    /** Last `localchat` version it used, if known. */
    val version: Int?,
    /** As far as this device knows, it has not received the message, or its file. */
    val lacksIt: Boolean
) {
    val isOld: Boolean get() = version != null && version < Deletion.FIRST_VERSION

    val situation: String
        get() = when {
            isOld -> "versión anterior: se borrará cuando la actualices"
            online -> "conectado"
            version != null -> "desconectado: se borrará cuando vuelva"
            else -> "desconectado: se borrará cuando vuelva con la versión 0.5.0"
        }
}

/** What the person decided. */
data class DeleteDecision(val scope: DeletionScopeDto, val deleteFiles: Boolean, val chosenFile: String?)

/** The choice being made in the dialog, for one message or for several. */
data class DeleteAsk(
    val messages: List<MessageDto>,
    /** Asked for several: only what surely was received and not edited is deleted. */
    val batch: Boolean,
    val me: String,
    val targets: List<DeleteTarget>,
    /** File on this device that can be deleted, with a single message. */
    val file: String?,
    private val hasFileHere: Boolean,
    val place: DeletePlace = DeletePlace.HERE,
    val chosen: Set<String> = emptySet(),
    val alsoFile: Boolean = false
) {
    private val files get() = messages.filter { it.kind == MessageKindDto.ATTACHMENT }

    val title: String
        get() {
            if (!batch) return "¿Borrar este mensaje?"
            val what = if (messages.size == 1) "1 mensaje" else "${messages.size} mensajes"
            return if (files.isEmpty()) "¿Borrar $what?" else "¿Borrar $what (${files.size} con archivo)?"
        }

    private fun includes(id: String) = when (place) {
        DeletePlace.HERE -> id == me
        DeletePlace.EVERYWHERE -> true
        DeletePlace.CHOSEN -> id in chosen
    }

    /** Whether there may be a file to delete with the current choice. */
    val offersFile: Boolean
        get() = if (place == DeletePlace.HERE) {
            hasFileHere
        } else {
            files.isNotEmpty() && (targets.any { includes(it.id) } || (includes(me) && hasFileHere))
        }

    /** Someone keeps the message but could be left without it. */
    val warning: String?
        get() {
            if (place == DeletePlace.CHOSEN && chosen.isEmpty()) return null
            if (!includes(me)) {
                val missing = files.count { it.blobState !is BlobStateDto.Available }
                return when {
                    missing == 0 -> null
                    !batch -> "Este equipo todavía no tiene el archivo. Si lo borras ahora, puede que ya no lo reciba."
                    missing == 1 -> "A este equipo todavía le falta 1 de los archivos. Si lo borras ahora, puede que ya no lo reciba."
                    else -> "A este equipo todavía le faltan $missing de los archivos. Si los borras ahora, puede que ya no los reciba."
                }
            }
            val names = targets.filter { it.lacksIt && !includes(it.id) }.map { it.name }
            if (batch && names.isNotEmpty()) {
                val verb = if (names.size == 1) "reciba" else "reciban"
                return "Algunos aún no llegan a ${Deletion.join(names)}. Si los borras ahora, puede que ya no los $verb."
            }
            return when (names.size) {
                0 -> null
                1 -> "Aún no llega a ${names[0]}. Si lo borras ahora, puede que ya no lo reciba."
                else -> "Aún no llega a ${Deletion.join(names)}. Si lo borras ahora, puede que ya no lo reciban."
            }
        }

    val decision: DeleteDecision?
        get() {
            val scope = when (place) {
                DeletePlace.HERE -> DeletionScopeDto.Devices(listOf(me))
                DeletePlace.EVERYWHERE -> DeletionScopeDto.Everywhere
                DeletePlace.CHOSEN -> if (chosen.isEmpty()) return null else DeletionScopeDto.Devices(chosen.sorted())
            }
            val deleteFiles = alsoFile && offersFile
            // With other devices only received files are deleted, so what was sent from here stays.
            val here = includes(me) && (place == DeletePlace.HERE || !messages.first().isLocal)
            return DeleteDecision(scope, deleteFiles, file.takeIf { deleteFiles && here && !batch })
        }

    companion object {
        fun of(
            messages: List<MessageDto>,
            batch: Boolean,
            me: String,
            meta: ChatMetaDto?,
            peers: List<PeerDto>
        ) = DeleteAsk(
            messages = messages,
            batch = batch,
            me = me,
            targets = peers.map {
                DeleteTarget(
                    id = it.deviceIdHex,
                    name = it.displayName,
                    online = it.online,
                    version = meta?.protocols?.get(it.deviceIdHex)?.toInt(),
                    lacksIt = meta != null && messages.any { msg -> Deletion.lacks(msg, it.deviceIdHex, meta) }
                )
            },
            file = if (batch) null else Deletion.fileHere(messages.first(), meta),
            hasFileHere = if (batch) {
                messages.any { it.blake3Hex != null && it.blake3Hex in meta?.received.orEmpty() }
            } else {
                Deletion.fileHere(messages.first(), meta) != null
            }
        )
    }
}

object Deletion {
    /** First `localchat` version that understands deletion orders. */
    const val FIRST_VERSION = 3

    fun join(names: List<String>): String =
        if (names.size < 2) names.joinToString() else names.dropLast(1).joinToString(", ") + " y " + names.last()

    /**
     * File of a message that this device may offer to delete: the one the app saved on receiving it
     * or, from before that was recorded, one the app itself created in Downloads.
     */
    fun fileHere(msg: MessageDto, meta: ChatMetaDto?): String? {
        val hash = msg.blake3Hex ?: return null
        meta?.received?.get(hash)?.let { return it }
        return msg.localLocator?.takeIf {
            !msg.isLocal && msg.blobState is BlobStateDto.Available && MediaStoreHelpers.isDownloadsRow(it)
        }
    }

    fun lacks(msg: MessageDto, device: String, meta: ChatMetaDto): Boolean {
        if (msg.createdAtMs < meta.trackingSinceMs || device == msg.originDeviceHex) return false
        val message = !msg.isLocal || (meta.acks[device] ?: 0u) >= msg.originSeq
        val file = msg.blake3Hex.let { it == null || device in meta.receipts[it].orEmpty() }
        return !(message && file)
    }

    /** What to say when the deletion was done here; the flag asks for a notice that stays. */
    fun notice(decision: DeleteDecision, here: DeletionOutcomeDto?): Pair<String, Boolean> {
        val scope = decision.scope
        return when {
            here == null -> "Orden de borrado enviada" to false
            here.notable -> "En este equipo: ${here.label}." to true
            scope is DeletionScopeDto.Devices && scope.ids.size == 1 -> "Borrado de este equipo" to false
            else -> "Borrado aquí. Los demás lo irán confirmando." to false
        }
    }

    /** Like [notice], once for all the messages deleted together. */
    fun batchNotice(decision: DeleteDecision, count: Int, here: List<DeletionOutcomeDto>): Pair<String, Boolean> {
        if (count == 0) return "Esos mensajes ya estaban borrados" to false
        val what = if (count == 1) "1 mensaje" else "$count mensajes"
        if (here.isEmpty()) return "Orden de borrado enviada para $what" to false
        val verb = if (count == 1) "Se borró" else "Se borraron"
        val kept = here.filter { it.notable }.groupingBy { it.label }.eachCount()
        val scope = decision.scope
        return when {
            kept.isNotEmpty() -> {
                val reasons = kept.entries.joinToString("; ") { (label, n) ->
                    "en $n, ${label.removePrefix("borrado; ").removePrefix("borrado, pero ")}"
                }
                "$verb $what. En este equipo: $reasons." to true
            }
            scope is DeletionScopeDto.Devices && scope.ids.size == 1 -> "$verb $what de este equipo" to false
            else -> "$verb $what aquí. Los demás lo irán confirmando." to false
        }
    }

    /** Text under each message that stays here but was ordered deleted on other devices. */
    fun captions(meta: ChatMetaDto?, nameOf: (String) -> String): Map<String, String> =
        meta?.deletions.orEmpty()
            .filter { !it.includesHere && it.answers.isNotEmpty() }
            .groupBy { it.msgId }
            .mapValues { (_, orders) ->
                // With two orders for the same message, the one that is answered tells more.
                val devices = HashMap<String, DeletionOutcomeDto?>()
                for (answer in orders.flatMap { it.answers }) {
                    devices[answer.deviceIdHex] = devices[answer.deviceIdHex] ?: answer.outcome
                }
                fun who(test: (DeletionOutcomeDto?) -> Boolean) =
                    join(devices.filterValues(test).keys.map(nameOf).sorted())
                val pending = who { it == null }
                val done = who { it != null && !it.notable }
                val kept = who { it != null && it.notable }
                listOfNotNull(
                    "Borrando en $pending…".takeIf { pending.isNotEmpty() },
                    "Borrado en $done".takeIf { done.isNotEmpty() },
                    "Borrado en $kept, que conserva el archivo".takeIf { kept.isNotEmpty() }
                ).joinToString(" · ")
            }

    /** Deletions waiting for an answer whose message is no longer here to say so. */
    fun waiting(meta: ChatMetaDto?): String? =
        when (val count = meta?.deletions.orEmpty().count { it.pending && it.includesHere }) {
            0 -> null
            1 -> "1 borrado pendiente en otro equipo"
            else -> "$count borrados pendientes en otros equipos"
        }

    fun summary(meta: ChatMetaDto?): String {
        val all = meta?.deletions.orEmpty()
        val pending = all.count { it.pending }
        val kept = all.count { !it.pending && it.needsAttention }
        return listOfNotNull(
            if (pending == 0) null else if (pending == 1) "1 pendiente" else "$pending pendientes",
            if (kept == 0) null else if (kept == 1) "1 archivo conservado" else "$kept archivos conservados"
        ).joinToString(" · ").ifEmpty { "Ninguno" }
    }

    fun pendingText(device: String, meta: ChatMetaDto?, peers: List<PeerDto>): String {
        val version = meta?.protocols?.get(device)?.toInt()
        return when {
            version != null && version < FIRST_VERSION ->
                "pendiente; tiene una versión anterior y lo borrará cuando la actualices"
            peers.any { it.deviceIdHex == device && it.online } -> "pendiente; está conectado y lo está procesando"
            else -> "pendiente; lo borrará cuando se conecte"
        }
    }
}
