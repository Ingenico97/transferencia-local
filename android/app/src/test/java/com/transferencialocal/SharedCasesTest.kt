package com.transferencialocal

import android.content.Intent
import com.transferencialocal.ui.theme.Palettes
import com.transferencialocal.ui.theme.Seed
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/** Rules shared with Windows, checked against the same files of `testdata/`. */
class SharedCasesTest {
    private fun data(name: String): String {
        val dir = generateSequence(File("").absoluteFile) { it.parentFile }
            .map { File(it, "testdata") }
            .first { it.isDirectory }
        return File(dir, name).readText().replace("\r\n", "\n")
    }

    private fun dump(blocks: List<Block>) = blocks.joinToString("\n") { b ->
        val body = b.spans.joinToString("") { s ->
            val tag = buildString {
                if (s.look.bold) append('b')
                if (s.look.italic) append('i')
                if (s.look.code) append('c')
                if (s.link != null) append('l')
            }
            val text = b.text.substring(s.start, s.end)
            if (tag.isEmpty()) text else "⟦$tag:$text⟧"
        }
        when (val k = b.kind) {
            is BlockKind.Heading -> "h${k.level} $body"
            BlockKind.Paragraph -> "p $body"
            is BlockKind.Bullet -> "b${k.indent} $body"
            is BlockKind.Numbered -> "n${k.indent} ${k.label} $body"
            BlockKind.Quote -> "q $body"
            BlockKind.Code -> "c " + b.text.replace("\n", "⏎")
            BlockKind.Gap -> "gap"
        }
    }

    @Test
    fun markdown() {
        val cases = data("markdown.txt").split("\n=== ").drop(1)
        assertTrue(cases.size >= 14)
        for (case in cases) {
            val name = case.substringBefore('\n')
            val (input, expected) = case.substringAfter('\n').split("\n---\n")
            assertEquals("caso: $name", expected.trimEnd(), dump(Markdown.parse(input)))
        }
    }

    @Test
    fun oddMarkdownNeverFails() {
        for (text in listOf("", "`", "``", "***", "****", "**a*b**c*", "_é_", "```", "* ", "1. ", "😀**😀**", "](http")) {
            for (b in Markdown.parse(text)) for (s in b.spans) b.text.substring(s.start, s.end)
        }
    }

    @Test
    fun previewOnlyCutsLongMessages() {
        assertNull(Markdown.preview(Markdown.parse("corto")))
        val long = Markdown.preview(Markdown.parse("línea\n".repeat(60)))
        assertNotNull(long)
        assertTrue(long!!.size <= 15)
        val emoji = Markdown.preview(Markdown.parse("x" + "😀".repeat(2_000)))!!
        assertTrue(emoji[0].text.endsWith("…") && !emoji[0].text[emoji[0].text.length - 2].isHighSurrogate())
    }

    @Test
    fun search() {
        for (line in data("busqueda.txt").lines().filter { it.isNotEmpty() && !it.startsWith("#") }) {
            val (query, text, expected) = line.split("|")
            val found = ChatSearch.find(text, ChatSearch.fold(query))
                .joinToString(",") { text.codePointCount(0, it.first).toString() }
            assertEquals(line, expected, found)
        }
    }

    @Test
    fun searchNavigationWraps() {
        val hits = listOf("1", "2", "3").map { SearchHit(it, 0) }
        assertEquals(hits[2], ChatSearch.step(hits, null, -1))
        assertEquals(hits[1], ChatSearch.step(hits, hits[2], -1))
        assertEquals(hits[0], ChatSearch.step(hits, hits[2], 1))
        assertNull(ChatSearch.step(emptyList(), hits[0], 1))
    }

    @Test
    fun palettes() {
        val expected = data("paletas.txt").lines().filter { it.isNotEmpty() && !it.startsWith("#") }
        val actual = Palettes.all.flatMap { p ->
            listOfNotNull(
                p.light?.let { Triple("claro", p.lightName, it) },
                p.dark?.let { Triple("oscuro", p.name, it) }
            ).map { (slot, name, seed) ->
                val d = Palettes.derive(seed)
                listOf(
                    "bg" to d.bg, "ink" to d.ink, "accent" to d.accent, "on_accent" to d.onAccent,
                    "mine" to d.mine, "other" to d.other, "surface" to d.surface, "line" to d.line,
                    "muted" to d.muted, "link" to d.link, "code" to d.code, "ok" to d.ok,
                    "warn" to d.warn, "error" to d.error
                ).joinToString("|", "${p.id}|$slot|$name|") { (k, v) -> "$k=%06x".format(v) }
            }
        }
        assertEquals(expected.joinToString("\n"), actual.joinToString("\n"))
    }

    @Test
    fun appearanceRoundTripAndBadValues() {
        val custom = Appearance(
            mode = ThemeMode.DARK,
            light = PaletteSlot("solarized"),
            dark = PaletteSlot(Palettes.OWN, Seed(0x010203, 0xfafbfc, 0x0080ff)),
            zoom = 135
        )
        assertEquals(custom, Appearance.fromMap(custom.toMap()))
        assertEquals(Appearance(), Appearance.fromMap(emptyMap<String, String>()))

        val bad = Appearance.fromMap(
            mapOf("tema" to "rosa", "paleta_dia" to "vesper", "paleta_noche" to "propia", "colores_noche" to "xx", "tamano" to "9999")
        )
        assertEquals(ThemeMode.SYSTEM, bad.mode)
        assertEquals(Palettes.DEFAULT, bad.light.palette)
        assertEquals(Palettes.DEFAULT, bad.dark.palette)
        assertEquals(Appearance.ZOOM_MAX, bad.zoom)
    }

    @Test
    fun linksEndWhereTheAddressDoes() {
        val cases = data("enlaces.txt").lines().filter { it.isNotEmpty() && !it.startsWith("#") }
        assertTrue(cases.size > 10)
        for (line in cases) {
            val (text, expected) = line.split(" => ")
            assertEquals(text, expected, UrlValidation.trimTrailingProsePunctuation(text))
        }
    }

    @Test(timeout = 10_000)
    fun aLongTextFullOfMarksDoesNotFreezeTheApp() {
        for (part in listOf("*a ", "**a ", "_a ", "*a* ", "***a ", "*a_ ", "`a ", ")")) {
            val text = part.repeat(65_536 / part.length)
            assertTrue(Markdown.parse(text).isNotEmpty())
        }
        assertTrue(Markdown.parse("_b_ " + "*a* ".repeat(16_000) + "_c_").single().text.endsWith(" c"))
    }

    @Test
    fun sharesOnlyAcceptWhatTheOtherAppCanGive() {
        val read = Intent.FLAG_GRANT_READ_URI_PERMISSION
        val both = listOf("a", "b")
        assertEquals(both, IncomingShares.permitted(both, both, read or Intent.FLAG_ACTIVITY_NEW_TASK))
        assertEquals(listOf("b"), IncomingShares.permitted(both, listOf("b", "miniatura"), read))
        assertEquals(emptyList<String>(), IncomingShares.permitted(both, both, 0))
        assertEquals(emptyList<String>(), IncomingShares.permitted(both, emptyList(), read))
    }

    @Test
    fun sharesOnlyAcceptContentOfOtherApps() {
        val own = "com.transferencialocal"
        assertTrue(IncomingShares.isAcceptable("content", "media", own))
        assertTrue(IncomingShares.isAcceptable("content", "0@media", own))
        for ((scheme, authority) in listOf(
            "file" to "", "file" to "x", "http" to "example.com", null to null, "content" to null, "content" to "",
            "content" to own, "content" to "$own.provider", "content" to "0@$own.provider"
        )) {
            assertTrue("$scheme $authority", !IncomingShares.isAcceptable(scheme, authority, own))
        }
    }
}
