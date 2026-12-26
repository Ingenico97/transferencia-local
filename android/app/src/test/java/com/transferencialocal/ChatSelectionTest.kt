package com.transferencialocal

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto

/** Same cases as `selection.rs` on Windows, and what only Android does. */
class ChatSelectionTest {
    private fun text(id: String, content: String) = MessageDto(
        msgId = id, originDeviceHex = "pc", isLocal = false, originSeq = 1u, createdAtMs = 1u,
        kind = MessageKindDto.TEXT, text = content, originalName = null, sanitizedName = null,
        sizeBytes = null, mimeType = null, blake3Hex = null, localLocator = null, blobState = null
    )

    private fun file(
        id: String,
        name: String = "foto.png",
        type: String? = "image/png",
        caption: String? = null,
        locator: String? = "content://media/external/downloads/$id"
    ) = MessageDto(
        msgId = id, originDeviceHex = "pc", isLocal = false, originSeq = 1u, createdAtMs = 1u,
        kind = MessageKindDto.ATTACHMENT, text = caption, originalName = name, sanitizedName = name,
        sizeBytes = 1u, mimeType = type, blake3Hex = "ab", localLocator = locator,
        blobState = if (locator == null) BlobStateDto.Pending else BlobStateDto.Available
    )

    @Test
    fun leavesWhenTheLastOneIsTakenOff() {
        val two = ChatSelection().add("a").add("a").toggle("b")
        assertEquals(setOf("a", "b"), two.ids)
        assertFalse(two.toggle("a").toggle("b").isActive)
    }

    @Test
    fun neverKeepsWhatIsHiddenOrDeleted() {
        val some = ChatSelection(setOf("a", "b", "c"))
        assertEquals(setOf("a", "c"), some.keepOnly(setOf("a", "c", "z")).ids)
        assertFalse(some.keepOnly(emptySet()).isActive)
        val state = ChatUiState(
            messages = listOf(text("a", "1"), text("b", "2"), text("c", "3")),
            selection = some,
            deleting = DeleteForm(some.ids, place = DeletePlace.EVERYWHERE, alsoFile = true)
        )
        val after = state.without(setOf("a", "b"))
        assertEquals(listOf("c"), after.messages.map { it.msgId })
        assertEquals(setOf("c"), after.selection.ids)
        // The dialog keeps its options, and the rules for several.
        assertEquals(DeleteForm(setOf("c"), true, DeletePlace.EVERYWHERE, alsoFile = true), after.deleting)
        assertNull(after.without(setOf("c")).deleting)
    }

    @Test
    fun copiesInTheOrderOfTheChat() {
        // The list of the screen goes from newest to oldest.
        val messages = listOf(
            text("4", "https://ejemplo.cl"), file("3"), file("2", caption = " en la playa "), text("1", "hola\nqué tal\n")
        )
        val expected = "hola\nqué tal\n\nfoto.png\nen la playa\n\nfoto.png\n\nhttps://ejemplo.cl"
        assertEquals(expected, SelectionActions.text(messages))
        assertEquals(expected, SelectionActions.text(messages.reversed()))
    }

    @Test
    fun theLimitCountsBytes() {
        assertTrue(SelectionActions.fits("a".repeat(10), 10))
        assertFalse(SelectionActions.fits("a".repeat(11), 10))
        assertFalse(SelectionActions.fits("ñ".repeat(6), 10))
    }

    @Test
    fun sharesOnlyTextsOrOnlyFiles() {
        assertEquals(SharePlan.Text("a\n\nb"), SelectionActions.share(listOf(text("2", "b"), text("1", "a"))))
        val files = listOf(file("2"), file("1", "a.jpg", "image/jpeg"))
        val uris = listOf("content://media/external/downloads/1", "content://media/external/downloads/2")
        assertEquals(SharePlan.Files(uris, "image/*"), SelectionActions.share(files))
        assertNull("mezcla", SelectionActions.share(files + text("3", "c")))
        assertNull("sin descargar", SelectionActions.share(files + file("3", locator = null)))
        assertNull("no es de Android", SelectionActions.share(listOf(file("3", locator = "file:///data/x"))))
        assertNull("app", SelectionActions.share(files + file("3", "juego.apk", null)))
        assertNull("app con otro nombre", SelectionActions.share(listOf(file("3", "a.png", MediaStoreHelpers.APK_MIME_TYPE))))
        assertNull(SelectionActions.share(emptyList()))
        val long = "x".repeat(SelectionActions.MAX_SHARE_BYTES)
        assertNull(SelectionActions.share(listOf(text("1", long), text("2", "y"))))
    }

    @Test
    fun theTypeCoversAllTheFiles() {
        assertEquals("image/png", SelectionActions.commonType(listOf("image/png", "image/png")))
        assertEquals("*/*", SelectionActions.commonType(listOf("application/pdf", "application/zip")))
        assertEquals("*/*", SelectionActions.commonType(listOf("image/png", "text/plain")))
    }
}
