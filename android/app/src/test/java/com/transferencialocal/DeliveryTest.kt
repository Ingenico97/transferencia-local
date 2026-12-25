package com.transferencialocal

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.core_ffi.ChatMetaDto
import uniffi.core_ffi.DeletionDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto
import uniffi.core_ffi.PeerDto

/** Same cases as `delivery.rs` and `notify.rs` on Windows. */
class DeliveryTest {
    private val hash = "ab"
    private fun peer(id: String, online: Boolean) = PeerDto(id, "", "", "", online, null)
    private fun message(file: Boolean) = MessageDto(
        msgId = "m", originDeviceHex = "yo", isLocal = true, originSeq = 5u, createdAtMs = 100_000u,
        kind = if (file) MessageKindDto.ATTACHMENT else MessageKindDto.TEXT, text = "x", originalName = null,
        sanitizedName = null, sizeBytes = null, mimeType = null, blake3Hex = hash.takeIf { file },
        localLocator = null, blobState = null
    )

    @Test
    fun followsAMessageAndAFile() {
        var meta = ChatMetaDto(emptyMap(), emptyMap(), emptyList(), emptyMap(), 0u, emptyList(), emptyMap(), emptyMap())
        var peers = listOf(peer("a", false), peer("b", false))
        var uploads = emptyMap<Pair<String, String>, Pair<ULong, ULong>>()
        var interrupted = emptySet<String>()
        fun state(file: Boolean, now: Long) = Delivery.of(message(file), meta, peers, uploads, interrupted, now)

        assertEquals(Delivery.Waiting, state(false, 100_001))
        peers = listOf(peer("a", true), peer("b", false))
        assertEquals(Delivery.Sending, state(false, 100_001))
        assertEquals(Delivery.Unconfirmed, state(false, 200_000))
        meta = meta.copy(acks = mapOf("a" to 5uL))
        assertEquals(Delivery.Partly(1, 2), state(false, 200_000))
        assertEquals("falta el archivo", Delivery.Unconfirmed, state(true, 200_000))
        meta = meta.copy(acks = mapOf("a" to 5uL, "b" to 9uL))
        assertEquals(Delivery.Delivered, state(false, 200_000))

        uploads = mapOf((hash to "a") to (90uL to 100uL), (hash to "b") to (10uL to 100uL))
        assertEquals(Delivery.Uploading(10u, 100u), state(true, 200_000))
        uploads = emptyMap()
        interrupted = setOf(hash)
        assertEquals(Delivery.Interrupted, state(true, 200_000))
        meta = meta.copy(receipts = mapOf(hash to listOf("a", "b")))
        assertEquals(Delivery.Delivered, state(true, 200_000))
        // One of them was ordered to delete it: only the other one counts.
        val order = DeletionDto("o", "m", false, listOf("a"), false, 1u, emptyList(), true, true)
        val ordered = meta.copy(acks = mapOf("b" to 9uL), deletions = listOf(order))
        assertEquals(Delivery.Delivered, Delivery.of(message(false), ordered, peers, uploads, interrupted, 200_000))
        meta = meta.copy(cancelled = listOf(hash))
        assertEquals(Delivery.Cancelled, state(true, 200_000))
        meta = meta.copy(trackingSinceMs = 150_000u)
        assertEquals(Delivery.Unknown, state(false, 200_000))
        peers = emptyList()
        assertEquals(Delivery.Unknown, state(false, 200_000))
    }

    @Test
    fun noticeKeepsTheWholeTextToCopyAndFindsTheLink() {
        val notice = Notifier.textNotice("PC", " mira\n\nhttps://ejemplo.cl/a?b=1 ")
        assertEquals("mira https://ejemplo.cl/a?b=1", notice.body)
        assertEquals("mira\n\nhttps://ejemplo.cl/a?b=1", notice.copy)
        assertEquals("https://ejemplo.cl/a?b=1", notice.link)
        assertNull(Notifier.textNotice("PC", "hola").link)
        assertTrue(Notifier.textNotice("PC", "a".repeat(5_000)).body.length < 500)
    }

    @Test
    fun longHistoryDoesNotFlood() {
        val burst = Burst()
        val turns = List(6) { burst.next(100_000) }
        assertEquals(List(3) { Burst.Turn.SHOW } + Burst.Turn.SAY_MORE + List(2) { Burst.Turn.SILENT }, turns)
        assertEquals(Burst.Turn.SHOW, burst.next(113_000))
    }

    @Test
    fun accentsSurviveInDownloads() {
        val name = "protocolo_químico — ñandú (1).pdf"
        assertEquals(name, MediaStoreHelpers.safeDownloadDisplayName(name, ""))
    }
}
