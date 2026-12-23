package com.transferencialocal

import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto

/** A message ready to draw or to search. */
class ParsedMessage(msg: MessageDto) {
    val fileName: String? =
        if (msg.kind == MessageKindDto.ATTACHMENT) msg.sanitizedName ?: msg.originalName ?: "Archivo" else null
    val blocks: List<Block> = msg.text?.takeIf { it.isNotBlank() }?.let(Markdown::parse).orEmpty()

    /** Shortened version of a long message. */
    val preview: List<Block>? = Markdown.preview(blocks)
    val links: List<String> = blocks.flatMap { it.spans }.mapNotNull { it.link }.distinct()
    val hasLinks: Boolean = links.isNotEmpty()

    fun countHits(needle: String): Int =
        (fileName?.let { ChatSearch.find(it, needle).size } ?: 0) +
            blocks.sumOf { ChatSearch.find(it.text, needle).size }
}

enum class SearchFilter(val label: String) { ALL("Todo"), LINKS("Enlaces"), FILES("Archivos") }

/** The [occurrence]-th match inside a message. */
data class SearchHit(val msgId: String, val occurrence: Int)

/** [hits] go from oldest to newest. [visible] is `null` when every message is shown. */
data class SearchResults(
    val hits: List<SearchHit> = emptyList(),
    val visible: List<MessageDto>? = null
)

/**
 * Search inside the chat, ignoring case and accents (but not `ñ`).
 * `crates/desktop-app/src/search.rs` follows the same rules; both use `testdata/busqueda.txt`.
 */
object ChatSearch {
    /** One folded character per original character, so positions match. */
    private fun foldChar(c: Char): Char = when (val lower = c.lowercaseChar()) {
        'á', 'à', 'ä', 'â', 'ã', 'å' -> 'a'
        'é', 'è', 'ë', 'ê' -> 'e'
        'í', 'ì', 'ï', 'î' -> 'i'
        'ó', 'ò', 'ö', 'ô', 'õ' -> 'o'
        'ú', 'ù', 'ü', 'û' -> 'u'
        'ç' -> 'c'
        else -> lower
    }

    fun fold(text: String): String = String(CharArray(text.length) { foldChar(text[it]) })

    /** Ranges of [needle] (already folded) in [text], without overlaps. */
    fun find(text: String, needle: String): List<IntRange> {
        if (needle.isEmpty() || text.length < needle.length) return emptyList()
        val haystack = fold(text)
        val out = mutableListOf<IntRange>()
        var at = haystack.indexOf(needle)
        while (at >= 0) {
            out += at until at + needle.length
            at = haystack.indexOf(needle, at + needle.length)
        }
        return out
    }

    fun run(
        messages: List<MessageDto>,
        needle: String,
        filter: SearchFilter,
        parsed: (MessageDto) -> ParsedMessage
    ): SearchResults {
        val hits = mutableListOf<SearchHit>()
        val visible = mutableListOf<MessageDto>()
        for (msg in messages) {
            val p = parsed(msg)
            val passes = when (filter) {
                SearchFilter.ALL -> true
                SearchFilter.LINKS -> p.hasLinks
                SearchFilter.FILES -> p.fileName != null
            }
            if (!passes) continue
            val count = if (needle.isEmpty()) 0 else p.countHits(needle)
            repeat(count) { hits += SearchHit(msg.msgId, it) }
            if (count > 0 || needle.isEmpty()) visible += msg
        }
        return SearchResults(hits, visible.takeIf { filter != SearchFilter.ALL })
    }

    /** Older (`-1`) or newer (`1`) match, wrapping around. */
    fun step(hits: List<SearchHit>, current: SearchHit?, delta: Int): SearchHit? {
        if (hits.isEmpty()) return null
        val index = hits.indexOf(current)
        return if (index < 0) hits.last() else hits[(index + delta).mod(hits.size)]
    }
}
