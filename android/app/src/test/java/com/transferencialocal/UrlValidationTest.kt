package com.transferencialocal

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UrlValidationTest {

    @Test
    fun allowsValidHttpAndHttpsUrls() {
        assertEquals(
            "https://example.com/ruta?a=1&b=2#sec",
            UrlValidation.validateHttpUrl("https://example.com/ruta?a=1&b=2#sec")
        )
        assertEquals(
            "http://192.168.1.50:8080/archivo",
            UrlValidation.validateHttpUrl("http://192.168.1.50:8080/archivo")
        )
        assertEquals(
            "HTTPS://Sub.Example.ORG/Path",
            UrlValidation.validateHttpUrl("HTTPS://Sub.Example.ORG/Path")
        )
    }

    @Test
    fun trimsTrailingProsePunctuationWhilePreservingBalancedParens() {
        assertEquals(
            "https://example.com/guia",
            UrlValidation.validateHttpUrl("https://example.com/guia.")
        )
        assertEquals(
            "https://example.com/guia",
            UrlValidation.validateHttpUrl("https://example.com/guia),")
        )
        assertEquals(
            "https://es.wikipedia.org/wiki/Rust_(lenguaje)",
            UrlValidation.validateHttpUrl("https://es.wikipedia.org/wiki/Rust_(lenguaje).")
        )
        assertEquals(
            "https://es.wikipedia.org/wiki/Rust_(lenguaje)",
            UrlValidation.validateHttpUrl("https://es.wikipedia.org/wiki/Rust_(lenguaje))")
        )
    }

    @Test
    fun rejectsUnsafeSchemesAndControlCharacters() {
        val blocked = listOf(
            "file:///etc/passwd",
            "file://C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "cmd:/c calc.exe",
            "ms-settings:network-wifi",
            "ms-msdt:/id PCWDiagnostic",
            "intent://scan/#Intent;scheme=zxing;end",
            "content://media/external/downloads/1",
            "data:text/html,<script>alert(1)</script>",
            "ftp://example.com/file.zip",
            "https://",
            "http:///only-path",
            "https://example.com/\u0000evil",
            "https://example.com/\nLocation: evil",
            "https://example.com/\u0085c1-nel",
            "https://example.com/\u009Bc1-csi",
            "https://example.com/\u061Calm",
            "https://example.com/\u200Elrm",
            "https://example.com/\u200Frlm",
            "https://example.com/\u202Etxt.exe",
            "http://exam ple.com/test",
            ""
        )
        for (candidate in blocked) {
            assertNull("Expected blocked URL: $candidate", UrlValidation.validateHttpUrl(candidate))
        }
    }

    @Test
    fun extractTextSegmentsKeepsUnsafeSchemesAsPlainText() {
        val msg = "Mira (https://example.com/docs). Ignora javascript:alert(1) y file:///tmp/a y ms-settings:wifi"
        val segments = UrlValidation.extractTextSegments(msg)

        assertEquals(
            listOf(
                TextSegment.Plain("Mira ("),
                TextSegment.Link("https://example.com/docs", "https://example.com/docs"),
                TextSegment.Plain("). Ignora javascript:alert(1) y file:///tmp/a y ms-settings:wifi")
            ),
            segments
        )
    }

    @Test
    fun mediaStoreHelpersEnforceChunkBoundsAndSanitization() {
        assertEquals(0, MediaStoreHelpers.clampChunkLength(0u))
        assertEquals(1024, MediaStoreHelpers.clampChunkLength(1024u))
        assertEquals(65_536, MediaStoreHelpers.clampChunkLength(65_536u))
        assertEquals(65_536, MediaStoreHelpers.clampChunkLength(1_000_000u))

        assertEquals("image/png", MediaStoreHelpers.normalizeMediaStoreMime("IMAGE/PNG"))
        assertEquals(
            "application/octet-stream",
            MediaStoreHelpers.normalizeMediaStoreMime("text/html; charset=utf-8")
        )
        assertEquals(
            "application/octet-stream",
            MediaStoreHelpers.normalizeMediaStoreMime(null)
        )

        assertEquals(
            "archivo_deadbeef",
            MediaStoreHelpers.safeDownloadDisplayName("../../..", "deadbeef00112233")
        )
        assertEquals(
            "documento.pdf",
            MediaStoreHelpers.safeDownloadDisplayName("../carpeta/documento.pdf", "deadbeef")
        )
        assertEquals(
            "factura_pdf.txt",
            MediaStoreHelpers.safeDownloadDisplayName("factura\u0085\u009B\u061C\u200E\u200F\u202E_pdf.txt", "deadbeef")
        )

        assertTrue(MediaStoreHelpers.isAllowedContentLocator("content://media/external/downloads/42"))
        assertTrue(MediaStoreHelpers.isAllowedContentLocator("CONTENT://com.android.providers.downloads.documents/document/1"))
        assertFalse(MediaStoreHelpers.isAllowedContentLocator("file:///data/data/com.transferencialocal/files/local_chat.redb"))
        assertFalse(MediaStoreHelpers.isAllowedContentLocator("https://example.com/file"))
        assertFalse(MediaStoreHelpers.isAllowedContentLocator("content://"))
        assertFalse(MediaStoreHelpers.isAllowedContentLocator("content://media/downloads/\u0085bad"))
        assertFalse(MediaStoreHelpers.isAllowedContentLocator(""))
    }
}
