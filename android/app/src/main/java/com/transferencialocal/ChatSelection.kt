package com.transferencialocal

import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto

/**
 * Several messages chosen at once. `crates/desktop-app/src/selection.rs` follows the same rules.
 * Kept apart from Android so that it can be tested.
 */
data class ChatSelection(val ids: Set<String> = emptySet()) {
    val isActive: Boolean get() = ids.isNotEmpty()

    fun toggle(msgId: String) = ChatSelection(if (msgId in ids) ids - msgId else ids + msgId)

    fun add(msgId: String) = if (msgId in ids) this else ChatSelection(ids + msgId)

    fun without(gone: Set<String>) = if (ids.none { it in gone }) this else ChatSelection(ids - gone)

    /** Forgets what is no longer on the list: deleted, or hidden by a filter. */
    fun keepOnly(shown: Set<String>) = if (shown.containsAll(ids)) this else ChatSelection(ids.filterTo(LinkedHashSet()) { it in shown })
}

/** The dialog that is open to delete, which outlives a turn of the screen. */
data class DeleteForm(
    val ids: Set<String>,
    /** Asked for several: it stays so even if another device deletes some of them meanwhile. */
    val batch: Boolean = ids.size > 1,
    val place: DeletePlace = DeletePlace.HERE,
    val chosen: Set<String> = emptySet(),
    val alsoFile: Boolean = false
) {
    /** `null` when none is left to ask about. */
    fun without(gone: Set<String>): DeleteForm? =
        if (ids.none { it in gone }) this else copy(ids = ids - gone).takeIf { it.ids.isNotEmpty() }
}

/** What goes to another app: only texts, or only files. */
sealed interface SharePlan {
    data class Text(val text: String) : SharePlan
    data class Files(val locators: List<String>, val mimeType: String) : SharePlan
}

object SelectionActions {
    /** Android closes an app that puts more than about 1 MB on the clipboard. */
    const val MAX_COPY_BYTES = 256 * 1024

    /** Smaller: what is shared travels twice, inside the window that chooses the app. */
    const val MAX_SHARE_BYTES = 100 * 1024
    const val MAX_SHARE_FILES = 100

    /** The most that a single order can delete. */
    const val MAX_DELETE = 1_024

    private fun nameOf(msg: MessageDto) = msg.sanitizedName ?: msg.originalName ?: "archivo"

    /**
     * Text of the messages in the order of the chat, whatever the order they come in: a blank line
     * between them and nothing about who or when. A file is its name, and its caption below.
     */
    fun text(messages: List<MessageDto>): String = messages.sortedBy { it.msgId }.map { msg ->
        if (msg.kind == MessageKindDto.TEXT) {
            msg.text.orEmpty().trimEnd()
        } else {
            listOf(nameOf(msg), msg.text.orEmpty().trim()).filter { it.isNotEmpty() }.joinToString("\n")
        }
    }.filter { it.isNotEmpty() }.joinToString("\n\n")

    fun fits(text: String, limit: Int): Boolean = text.length <= limit && text.toByteArray().size <= limit

    /** `null` when it is not offered: mixed, with an app, or with a file that is not here. */
    fun share(messages: List<MessageDto>): SharePlan? {
        if (messages.isEmpty()) return null
        if (messages.all { it.kind == MessageKindDto.TEXT }) {
            return text(messages).takeIf { it.isNotEmpty() && fits(it, MAX_SHARE_BYTES) }?.let(SharePlan::Text)
        }
        val shareable = messages.size <= MAX_SHARE_FILES && messages.all { msg ->
            msg.kind == MessageKindDto.ATTACHMENT &&
                msg.blobState is BlobStateDto.Available &&
                msg.localLocator?.let(MediaStoreHelpers::isAllowedContentLocator) == true &&
                !ApkInstall.isApk(msg) &&
                // The name says one thing and the type another: it could be an app.
                MediaStoreHelpers.normalizeMediaStoreMime(msg.mimeType) != MediaStoreHelpers.APK_MIME_TYPE
        }
        if (!shareable) return null
        val sorted = messages.sortedBy { it.msgId }
        return SharePlan.Files(
            // The same file sent twice goes once.
            sorted.mapNotNull { it.localLocator }.distinct(),
            commonType(sorted.map { MediaStoreHelpers.mimeFor(nameOf(it), it.mimeType) })
        )
    }

    fun commonType(types: List<String>): String {
        types.distinct().singleOrNull()?.let { return it }
        val family = types.map { it.substringBefore('/') }.distinct().singleOrNull()
        return if (family == null || family == "application") "*/*" else "$family/*"
    }
}
