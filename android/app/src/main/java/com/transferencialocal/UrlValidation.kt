package com.transferencialocal

import java.net.URI
import java.net.URISyntaxException
import java.util.Locale

sealed interface TextSegment {
    data class Plain(val text: String) : TextSegment
    data class Link(val text: String, val url: String) : TextSegment
}

object UrlValidation {
    private val CANDIDATE_REGEX = Regex("""(?i)\bhttps?://[^\s<>"]+""")
    private val TRAILING_PUNCTUATION = setOf('.', ',', ';', ':', '!', '?', '\'', '"', ']', '}')

    /**
     * Strictly validates that [raw] is a safe `http` or `https` URL with a valid host and
     * zero ASCII control characters or Unicode bidirectional override characters.
     *
     * Any other scheme (`file:`, `javascript:`, `cmd:`, `ms-*`, `intent:`, `content:`, etc.)
     * returns `null`.
     */
    fun validateHttpUrl(raw: String): String? {
        if (raw.isEmpty() || containsForbiddenChars(raw)) {
            return null
        }

        val trimmedOuter = raw.trim()
        if (trimmedOuter.isEmpty()) {
            return null
        }

        val candidate = trimTrailingProsePunctuation(trimmedOuter)
        if (candidate.isEmpty() || candidate.any { it.isWhitespace() }) {
            return null
        }

        val uri = try {
            URI(candidate)
        } catch (_: URISyntaxException) {
            return null
        } catch (_: IllegalArgumentException) {
            return null
        }

        val scheme = uri.scheme?.lowercase(Locale.ROOT) ?: return null
        if (scheme != "http" && scheme != "https") {
            return null
        }
        if (uri.isOpaque) {
            return null
        }

        val host = uri.host
        if (host.isNullOrBlank()) {
            return null
        }
        if (host.startsWith(".") || host.endsWith(".") || host.contains("..")) {
            return null
        }
        if (host.any { it.isWhitespace() || isForbiddenChar(it) }) {
            return null
        }

        val port = uri.port
        if (port < -1 || port > 65535) {
            return null
        }

        return candidate
    }

    /**
     * Splits [text] into plain segments and validated clickable `http`/`https` link segments.
     * Unsafe schemes remain untouched as [TextSegment.Plain].
     */
    fun extractTextSegments(text: String): List<TextSegment> {
        if (text.isEmpty()) {
            return emptyList()
        }

        val segments = mutableListOf<TextSegment>()
        var cursor = 0

        for (match in CANDIDATE_REGEX.findAll(text)) {
            val matchStart = match.range.first
            val rawToken = match.value
            val cleanedToken = trimTrailingProsePunctuation(rawToken)
            val validated = validateHttpUrl(cleanedToken)

            if (validated != null) {
                if (matchStart > cursor) {
                    appendPlain(segments, text.substring(cursor, matchStart))
                }
                segments.add(TextSegment.Link(text = cleanedToken, url = validated))
                val trailingStart = matchStart + cleanedToken.length
                val matchEndExclusive = match.range.last + 1
                if (trailingStart < matchEndExclusive) {
                    appendPlain(segments, text.substring(trailingStart, matchEndExclusive))
                }
                cursor = matchEndExclusive
            }
        }

        if (cursor < text.length) {
            appendPlain(segments, text.substring(cursor))
        }
        return segments
    }

    internal fun trimTrailingProsePunctuation(input: String): String {
        var end = input.length
        while (end > 0) {
            val last = input[end - 1]
            if (last in TRAILING_PUNCTUATION) {
                end--
            } else if (last == ')') {
                val sub = input.substring(0, end)
                val opens = sub.count { it == '(' }
                val closes = sub.count { it == ')' }
                if (closes > opens) {
                    end--
                } else {
                    break
                }
            } else {
                break
            }
        }
        return input.substring(0, end)
    }

    private fun appendPlain(list: MutableList<TextSegment>, text: String) {
        if (text.isEmpty()) return
        val last = list.lastOrNull()
        if (last is TextSegment.Plain) {
            list[list.lastIndex] = TextSegment.Plain(last.text + text)
        } else {
            list.add(TextSegment.Plain(text))
        }
    }

    private fun containsForbiddenChars(s: String): Boolean = s.any { isForbiddenChar(it) }

    private fun isForbiddenChar(ch: Char): Boolean {
        val code = ch.code
        // ASCII C0/DEL (0x00..=0x1F, 0x7F), C1 controls (0x80..=0x9F), and Unicode bidi marks/overrides/isolates
        return code <= 0x1F ||
            code == 0x7F ||
            code in 0x80..0x9F ||
            code == 0x061C ||
            code == 0x200E ||
            code == 0x200F ||
            code in 0x202A..0x202E ||
            code in 0x2066..0x2069
    }
}
