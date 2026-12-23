package com.transferencialocal

import uniffi.core_ffi.ChatMetaDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.PeerDto

/**
 * What to say under a message of ours about its way to the other devices.
 * `crates/desktop-app/src/delivery.rs` follows the same rules.
 */
sealed interface Delivery {
    val label: String? get() = null
    val canRetry: Boolean get() = false
    val isProblem: Boolean get() = false

    /** Nothing worth saying: not ours, nobody paired, or from before deliveries were recorded. */
    data object Unknown : Delivery
    data class Uploading(val sent: ULong, val total: ULong) : Delivery
    data object Sending : Delivery { override val label = "Enviando…" }
    data object Waiting : Delivery {
        override val label = "Pendiente, sin conexión"
        override val canRetry = true
    }
    data object Unconfirmed : Delivery {
        override val label = "Sin confirmar"
        override val canRetry = true
    }
    data object Interrupted : Delivery {
        override val label = "Envío interrumpido"
        override val canRetry = true
        override val isProblem = true
    }
    data object Cancelled : Delivery {
        override val label = "Envío cancelado"
        override val canRetry = true
        override val isProblem = true
    }
    data class Partly(val done: Int, val total: Int) : Delivery {
        override val label = "Entregado a $done de $total"
    }
    data object Delivered : Delivery { override val label = "Entregado" }

    companion object {
        /** How long "Enviando…" is believable with someone connected. */
        const val SENDING_MS = 15_000L

        fun of(
            msg: MessageDto,
            meta: ChatMetaDto?,
            peers: List<PeerDto>,
            uploads: Map<Pair<String, String>, Pair<ULong, ULong>>,
            interrupted: Set<String>,
            nowMs: Long
        ): Delivery {
            if (!msg.isLocal || peers.isEmpty() || meta == null) return Unknown
            val hash = msg.blake3Hex
            if (hash != null) {
                // With several devices, the one furthest behind.
                uploads.filterKeys { it.first == hash }.values
                    .minByOrNull { (sent, total) -> sent.toDouble() / total.toDouble().coerceAtLeast(1.0) }
                    ?.let { (sent, total) -> return Uploading(sent, total) }
                if (hash in meta.cancelled) return Cancelled
            }
            if (msg.createdAtMs < meta.trackingSinceMs) return Unknown
            val done = peers.count { peer ->
                (meta.acks[peer.deviceIdHex] ?: 0u) >= msg.originSeq &&
                    (hash == null || peer.deviceIdHex in meta.receipts[hash].orEmpty())
            }
            return when {
                done == peers.size -> Delivered
                hash != null && hash in interrupted -> Interrupted
                done > 0 -> Partly(done, peers.size)
                peers.none { it.online } -> Waiting
                nowMs - msg.createdAtMs.toLong() < SENDING_MS -> Sending
                else -> Unconfirmed
            }
        }
    }
}
