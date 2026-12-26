package com.transferencialocal

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.ChatMetaDto
import uniffi.core_ffi.DeletionAnswerDto
import uniffi.core_ffi.DeletionDto
import uniffi.core_ffi.DeletionOutcomeDto
import uniffi.core_ffi.DeletionScopeDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto
import uniffi.core_ffi.PeerDto

/** Same cases as `deletion.rs` on Windows. */
class DeletionTest {
    private val hash = "ab"
    private val row = "content://media/external/downloads/12"
    private val empty = ChatMetaDto(
        emptyMap(), emptyMap(), emptyList(), emptyMap(), 0u, emptyList(), emptyMap(), emptyMap()
    )
    private val peers = listOf(
        PeerDto("pc", "PC", "", "", true, null),
        PeerDto("tablet", "Tablet", "", "", false, null)
    )

    private fun file(origin: String, locator: String?) = MessageDto(
        msgId = "m", originDeviceHex = origin, isLocal = origin == "yo", originSeq = 5u, createdAtMs = 100u,
        kind = MessageKindDto.ATTACHMENT, text = null, originalName = "a.png", sanitizedName = "a.png",
        sizeBytes = 1u, mimeType = null, blake3Hex = hash, localLocator = locator,
        blobState = if (locator == null) BlobStateDto.Pending else BlobStateDto.Available
    )

    private fun ask(msg: MessageDto, meta: ChatMetaDto = empty) = DeleteAsk.of(listOf(msg), false, "yo", meta, peers)

    @Test
    fun anOriginalIsNeverOffered() {
        // The same file had been sent from here: that is what the chat opens.
        assertNull(ask(file("pc", "content://com.android.providers.media.documents/document/image%3A7")).file)
        assertNull(ask(file("yo", row)).file)
        assertEquals(row, ask(file("pc", row)).file)
        val received = empty.copy(received = mapOf(hash to row))
        assertEquals(row, ask(file("pc", "content://otra/cosa"), received).file)
        assertFalse(MediaStoreHelpers.isDownloadsRow("content://media/external/images/media/12"))
        assertFalse(MediaStoreHelpers.isDownloadsRow("content://media.evil/external/downloads/12"))
        assertTrue(MediaStoreHelpers.isDownloadsRow("content://media/external_primary/downloads/12"))
    }

    @Test
    fun theChoiceBecomesAnOrder() {
        val a = ask(file("pc", row))
        assertEquals(DeleteDecision(DeletionScopeDto.Devices(listOf("yo")), false, null), a.decision)
        assertEquals(row, a.copy(alsoFile = true).decision?.chosenFile)
        val chosen = a.copy(place = DeletePlace.CHOSEN, alsoFile = true)
        assertNull("falta elegir", chosen.decision)
        assertEquals(
            DeleteDecision(DeletionScopeDto.Devices(listOf("tablet")), true, null),
            chosen.copy(chosen = setOf("tablet")).decision
        )
        val own = ask(file("yo", row), empty.copy(received = mapOf(hash to row)))
            .copy(place = DeletePlace.EVERYWHERE, alsoFile = true)
        assertEquals(DeleteDecision(DeletionScopeDto.Everywhere, true, null), own.decision)
    }

    @Test
    fun warnsOnlyAboutWhoWouldBeLeftWithoutIt() {
        val meta = empty.copy(acks = mapOf("pc" to 5uL), receipts = mapOf(hash to listOf("pc")))
        val a = ask(file("yo", row), meta)
        assertTrue(a.warning!!.contains("Tablet"))
        assertNull(a.copy(place = DeletePlace.EVERYWHERE).warning)
        val some = a.copy(place = DeletePlace.CHOSEN, chosen = setOf("pc"))
        assertNull("este equipo lo sigue teniendo", some.warning)
        assertTrue(some.copy(chosen = setOf("pc", "yo")).warning!!.contains("Tablet"))
        val missing = ask(file("pc", null), meta).copy(place = DeletePlace.CHOSEN, chosen = setOf("pc"))
        assertTrue(missing.warning!!.contains("Este equipo"))
    }

    @Test
    fun severalMessagesFollowTheStrictRules() {
        val text = file("yo", null).copy(msgId = "t", kind = MessageKindDto.TEXT, text = "hola", blake3Hex = null, blobState = null)
        val all = listOf(file("pc", row), file("yo", row).copy(msgId = "n"), text)
        fun batch(meta: ChatMetaDto) = DeleteAsk.of(all, true, "yo", meta, peers)
        assertEquals("¿Borrar 3 mensajes (2 con archivo)?", batch(empty).title)
        assertFalse("nada prueba que se recibiera", batch(empty).offersFile)
        val meta = empty.copy(
            received = mapOf(hash to row), acks = mapOf("pc" to 5uL), receipts = mapOf(hash to listOf("pc"))
        )
        val a = batch(meta).copy(alsoFile = true)
        assertEquals(DeleteDecision(DeletionScopeDto.Devices(listOf("yo")), true, null), a.decision)
        assertTrue(a.warning!!.contains("Tablet") && !a.warning!!.contains("PC"))
        // Only one is left: the rules stay the same.
        val one = DeleteAsk.of(all.take(1), true, "yo", meta, peers).copy(alsoFile = true)
        assertEquals("¿Borrar 1 mensaje (1 con archivo)?", one.title)
        assertNull(one.decision?.chosenFile)
    }

    @Test
    fun aBatchEndsWithASingleNotice() {
        val done = DeletionOutcomeDto("borrado", false)
        val edited = DeletionOutcomeDto("borrado; conserva el archivo porque se editó después de recibirlo", true)
        val here = DeleteDecision(DeletionScopeDto.Devices(listOf("yo")), true, null)
        val all = DeleteDecision(DeletionScopeDto.Everywhere, true, null)
        assertEquals("Se borraron 2 mensajes de este equipo" to false, Deletion.batchNotice(here, 2, listOf(done, done)))
        assertEquals(
            "Se borraron 3 mensajes. En este equipo: en 2, conserva el archivo porque se editó después de recibirlo." to true,
            Deletion.batchNotice(all, 3, listOf(edited, done, edited))
        )
        assertTrue(Deletion.batchNotice(all, 2, listOf(done, done)).first.contains("Los demás"))
        assertEquals("Orden de borrado enviada para 2 mensajes", Deletion.batchNotice(all, 2, emptyList()).first)
        assertTrue(Deletion.batchNotice(here, 0, emptyList()).first.contains("ya estaban"))
    }

    @Test
    fun followsEachDevice() {
        val done = DeletionOutcomeDto("borrado", false)
        val kept = DeletionOutcomeDto("borrado; conserva el archivo", true)
        fun deletion(here: Boolean, vararg answers: Pair<String, DeletionOutcomeDto?>) = DeletionDto(
            orderId = "o", msgId = "m", includesHere = here, only = if (here) null else listOf("pc", "tablet"), wasAttachment = true, messageAtMs = 1u,
            answers = answers.map { (id, outcome) -> DeletionAnswerDto(id, outcome) },
            pending = answers.any { it.second == null },
            needsAttention = answers.any { it.second?.notable != false }
        )
        fun meta(d: DeletionDto) = empty.copy(deletions = listOf(d))
        fun caption(m: ChatMetaDto) = Deletion.captions(m) { it }["m"]
        assertEquals("Ninguno", Deletion.summary(empty))

        val some = meta(deletion(false, "pc" to null, "tablet" to done))
        assertEquals("Borrando en pc… · Borrado en tablet", caption(some))
        assertNull(Deletion.waiting(some))
        assertEquals("1 pendiente", Deletion.summary(some))
        val left = meta(deletion(false, "pc" to kept))
        assertEquals("Borrado en pc, que conserva el archivo", caption(left))
        assertEquals("1 archivo conservado", Deletion.summary(left))
        val all = meta(deletion(true, "pc" to null))
        assertNull(caption(all))
        assertEquals("1 borrado pendiente en otro equipo", Deletion.waiting(all))
        assertTrue(Deletion.pendingText("pc", all.copy(protocols = mapOf("pc" to 2u.toUByte())), peers).contains("versión anterior"))
    }
}
