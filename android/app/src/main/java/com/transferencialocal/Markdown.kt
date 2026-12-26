package com.transferencialocal

/**
 * Minimal Markdown, for display only: the stored, sent and copied text is always the original.
 *
 * `crates/desktop-app/src/markdown.rs` implements the same rules; both are tested against
 * `testdata/markdown.txt`. Labelled links stay as plain text so a label can never hide where a
 * link goes.
 */
sealed interface BlockKind {
    data class Heading(val level: Int) : BlockKind
    data object Paragraph : BlockKind
    data class Bullet(val indent: Int) : BlockKind
    data class Numbered(val indent: Int, val label: String) : BlockKind
    data object Quote : BlockKind
    data object Code : BlockKind
    data object Gap : BlockKind
}

data class TextLook(val bold: Boolean = false, val italic: Boolean = false, val code: Boolean = false)

/** Part of [Block.text] from [start] to [end] (exclusive). [link] is a validated http(s) address. */
data class Span(val start: Int, val end: Int, val look: TextLook, val link: String?)

/** [text] is the visible text, without the formatting marks. */
data class Block(val kind: BlockKind, val text: String, val spans: List<Span>) {
    val hasLinks: Boolean get() = spans.any { it.link != null }
}

object Markdown {
    private class Builder(val kind: BlockKind) {
        val text = StringBuilder()
        val spans = mutableListOf<Span>()

        fun push(part: String, look: TextLook = TextLook(), link: String? = null) {
            if (part.isEmpty()) return
            val start = text.length
            text.append(part)
            val last = spans.lastOrNull()
            if (link == null && last != null && last.link == null && last.look == look) {
                spans[spans.lastIndex] = last.copy(end = text.length)
            } else {
                spans += Span(start, text.length, look, link)
            }
        }

        fun build() = Block(kind, text.toString(), spans.toList())
    }

    fun parse(source: String): List<Block> {
        val blocks = mutableListOf<Block>()
        var code: MutableList<String>? = null
        for (raw in source.split('\n')) {
            val line = raw.removeSuffix("\r")
            val open = code
            if (open != null) {
                if (line.trim() == "```") {
                    blocks += codeBlock(open)
                    code = null
                } else {
                    open += line
                }
                continue
            }
            val start = line.trimStart()
            if (start.startsWith("```") && '`' !in start.substring(3)) {
                code = mutableListOf()
                continue
            }
            blocks += parseLine(line)
        }
        code?.let { blocks += codeBlock(it) }
        return blocks
    }

    private fun codeBlock(lines: List<String>): Block =
        Builder(BlockKind.Code).apply { push(lines.joinToString("\n"), TextLook(code = true)) }.build()

    private fun inline(kind: BlockKind, source: String): Block =
        Builder(kind).apply { pushCode(this, source) }.build()

    private fun parseLine(line: String): Block {
        if (line.isBlank()) return Block(BlockKind.Gap, "", emptyList())

        val hashes = line.takeWhile { it == '#' }.length
        if (hashes in 1..6 && line.startsWith(" ", hashes)) {
            return inline(BlockKind.Heading(hashes), line.substring(hashes).trim())
        }
        if (line.startsWith("> ")) return inline(BlockKind.Quote, line.substring(2))

        val content = line.trimStart(' ')
        val indent = ((line.length - content.length) / 2).coerceAtMost(4)
        if (content.startsWith("- ") || content.startsWith("* ")) {
            return inline(BlockKind.Bullet(indent), content.substring(2))
        }
        val digits = content.takeWhile { it in '0'..'9' }.length
        if (digits in 1..3 && (content.startsWith(". ", digits) || content.startsWith(") ", digits))) {
            val label = content.take(digits) + "."
            return inline(BlockKind.Numbered(indent, label), content.substring(digits + 2))
        }
        return inline(BlockKind.Paragraph, line)
    }

    private fun pushCode(out: Builder, source: String) {
        var from = 0
        while (true) {
            val open = source.indexOf('`', from)
            if (open < 0) break
            val close = source.indexOf('`', open + 1)
            if (close <= open + 1) break
            pushBold(out, source.substring(from, open))
            out.push(source.substring(open + 1, close), TextLook(code = true))
            from = close + 1
        }
        pushBold(out, source.substring(from))
    }

    /** Position of the opening [mark] and range of the text inside the pair. */
    private class Emphasis(val open: Int, val start: Int, val end: Int)

    /**
     * Looks for a pair of [mark] from [from]. Marks count only at the edge of words, so `5*3*2`
     * or `snake_case` stay untouched.
     */
    private fun findEmphasis(text: String, mark: String, from: Int): Emphasis? {
        val symbol = mark[0]
        val double = mark.length == 2
        fun isWord(c: Char?) = c != null && c.isLetterOrDigit()
        var search = from
        while (true) {
            val open = text.indexOf(mark, search)
            if (open < 0) return null
            val inner = open + mark.length
            search = inner
            val before = text.getOrNull(open - 1)
            val next = text.getOrNull(inner)
            val opens = !isWord(before) && before != symbol &&
                next != null && !next.isWhitespace() && (double || next != symbol)
            if (!opens) continue

            var closeFrom = inner
            while (true) {
                var close = text.indexOf(mark, closeFrom)
                if (close < 0) break
                // `***both***`: the outer pair is the last one.
                while (double && text.startsWith(mark, close + 1)) close++
                val last = text.getOrNull(close - 1)
                val after = text.getOrNull(close + mark.length)
                if (close > inner && last != null && !last.isWhitespace() &&
                    (double || last != symbol) && !isWord(after) && after != symbol
                ) {
                    return Emphasis(open, inner, close)
                }
                closeFrom = close + mark.length
            }
            // What cannot close this one cannot close a later one either. Trying them all would
            // freeze the app with a long text full of marks.
            return null
        }
    }

    private fun pushBold(out: Builder, source: String) {
        var from = 0
        while (true) {
            val found = findEmphasis(source, "**", from) ?: break
            pushLinks(out, source.substring(from, found.open), TextLook())
            pushLinks(out, source.substring(found.start, found.end), TextLook(bold = true))
            from = found.end + 2
        }
        pushLinks(out, source.substring(from), TextLook())
    }

    private fun pushLinks(out: Builder, source: String, look: TextLook) {
        for (segment in UrlValidation.extractTextSegments(source)) {
            when (segment) {
                is TextSegment.Plain -> pushItalic(out, segment.text, look)
                is TextSegment.Link -> out.push(segment.text, look, segment.url)
            }
        }
    }

    private fun pushItalic(out: Builder, source: String, look: TextLook) {
        var from = 0
        var star = findEmphasis(source, "*", from)
        var low = findEmphasis(source, "_", from)
        while (true) {
            // Only looked for again once passed.
            if (star != null && star.open < from) star = findEmphasis(source, "*", from)
            if (low != null && low.open < from) low = findEmphasis(source, "_", from)
            val found = when {
                star == null -> low ?: break
                low == null || star.open <= low.open -> star
                else -> low
            }
            out.push(source.substring(from, found.open), look)
            out.push(source.substring(found.start, found.end), look.copy(italic = true))
            from = found.end + 1
        }
        out.push(source.substring(from), look)
    }

    private const val MAX_LINES = 14
    private const val MAX_CHARS = 900

    private fun cost(b: Block) = maxOf(b.text.count { it == '\n' } + 1, b.text.length / 70)

    /** First blocks of a long message, or `null` if it is short enough to show whole. */
    fun preview(blocks: List<Block>): List<Block>? {
        // A little slack: hiding two lines behind a button would be silly.
        if (blocks.sumOf(::cost) <= MAX_LINES + 4 && blocks.sumOf { it.text.length } <= MAX_CHARS + 300) {
            return null
        }
        val out = mutableListOf<Block>()
        var lines = MAX_LINES
        var chars = MAX_CHARS
        for (block in blocks) {
            if (cost(block) <= lines && block.text.length <= chars) {
                lines -= cost(block)
                chars -= block.text.length
                out += block
                if (lines == 0) break
                continue
            }
            val byLines = block.text.split('\n').take(lines).sumOf { it.length + 1 }
            out += truncate(block, minOf(chars, lines * 70, byLines))
            break
        }
        return out
    }

    private fun truncate(block: Block, maxChars: Int): Block {
        var end = maxChars.coerceAtMost(block.text.length)
        if (end in 1 until block.text.length && block.text[end - 1].isHighSurrogate()) end--
        return Builder(block.kind).apply {
            for (span in block.spans) {
                // A half address would look like a different link, so it goes out whole.
                if (span.start >= end || (span.link != null && span.end > end)) break
                push(block.text.substring(span.start, minOf(span.end, end)), span.look, span.link)
            }
            push("…")
        }.build()
    }
}
