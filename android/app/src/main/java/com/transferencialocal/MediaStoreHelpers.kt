package com.transferencialocal

import java.util.Locale

/**
 * Pure-JVM helpers backing [MediaStoreBlobSink] so bounds and sanitization invariants can be
 * verified in fast JVM unit tests.
 */
object MediaStoreHelpers {
    const val MAX_READ_CHUNK_BYTES: Int = 65_536
    const val MAX_FILE_SIZE_BYTES: Long = 4_294_967_296L
    const val FALLBACK_MIME_TYPE: String = "application/octet-stream"
    const val APK_MIME_TYPE: String = "application/vnd.android.package-archive"

    private val RFC6838_MIME_REGEX =
        Regex("""^[a-z0-9][a-z0-9!#$&^_.+-]{0,62}/[a-z0-9][a-z0-9!#$&^_.+-]{0,62}$""")

    /**
     * Bounds chunk reads to `0..=65_536` bytes matching `CHUNK_SIZE_BYTES` in `core-storage`.
     */
    fun clampChunkLength(requestedLen: UInt): Int {
        if (requestedLen == 0u) return 0
        return requestedLen.coerceAtMost(MAX_READ_CHUNK_BYTES.toUInt()).toInt()
    }

    /**
     * Validates MIME type against RFC 6838 syntax (`<= 128` bytes), falling back to
     * `application/octet-stream` if invalid.
     */
    fun normalizeMediaStoreMime(mimeType: String?): String {
        val cleaned = mimeType?.trim()?.lowercase(Locale.ROOT) ?: return FALLBACK_MIME_TYPE
        if (cleaned.length > 128 || !RFC6838_MIME_REGEX.matches(cleaned)) {
            return FALLBACK_MIME_TYPE
        }
        return cleaned
    }

    /** Lower case and without the dot; empty if [name] has none. */
    private fun extensionOf(name: String?): String {
        val clean = name.orEmpty().trim(' ', '.')
        return clean.substringAfterLast('.', "").lowercase(Locale.ROOT)
    }

    /**
     * The extension decides, and the type sent by the other device only counts for a name without
     * one: `foto.jpg` never becomes an app. Bundles (`.xapk`, `.apkm`, `.apks`) are not an APK.
     */
    fun isApk(name: String?, mimeType: String?): Boolean {
        val extension = extensionOf(name)
        return if (extension.isEmpty()) normalizeMediaStoreMime(mimeType) == APK_MIME_TYPE else extension == "apk"
    }

    /** Type to save or open a file with, which never contradicts [isApk]. */
    fun mimeFor(name: String?, mimeType: String?): String {
        if (isApk(name, mimeType)) return APK_MIME_TYPE
        return normalizeMediaStoreMime(mimeType).takeIf { it != APK_MIME_TYPE } ?: FALLBACK_MIME_TYPE
    }

    /**
     * Returns `true` iff [locator] uses the strictly allowed `content://` URI scheme and contains
     * no control or bidirectional override characters.
     */
    fun isAllowedContentLocator(locator: String): Boolean {
        if (locator.isBlank() || locator.any { isForbiddenControlOrBidi(it) }) {
            return false
        }
        val lower = locator.trim().lowercase(Locale.ROOT)
        return lower.startsWith("content://") && lower.length > "content://".length
    }

    /** A row of `MediaStore.Downloads`, which is how this app names the files it creates. */
    fun isDownloadsRow(locator: String): Boolean =
        Regex("^content://media/[a-z0-9_-]+/downloads/[0-9]+$").matches(locator)

    /**
     * Ensures the display name passed to `MediaStore.Downloads` contains no path separators,
     * C0/C1 controls, or Unicode bidi characters and is never blank.
     */
    fun safeDownloadDisplayName(sanitizedName: String, blake3Hex: String): String {
        val lastSegment = sanitizedName
            .split('/', '\\')
            .lastOrNull { it.isNotBlank() }
            .orEmpty()
        val stripped = buildString(lastSegment.length) {
            for (ch in lastSegment) {
                val forbidden = isForbiddenControlOrBidi(ch) || ch in "<>:\"/\\|?*"
                if (!forbidden) append(ch)
            }
        }.trim(' ', '.')

        if (stripped.isEmpty() || stripped == "." || stripped == "..") {
            val prefix = blake3Hex.lowercase(Locale.ROOT).filter { it in '0'..'9' || it in 'a'..'f' }
                .take(8)
                .ifEmpty { "00000000" }
            return "archivo_$prefix"
        }
        return stripped
    }

    internal fun isForbiddenControlOrBidi(ch: Char): Boolean {
        val c = ch.code
        return c <= 0x1F ||
            c == 0x7F ||
            c in 0x80..0x9F ||
            c == 0x061C ||
            c == 0x200E ||
            c == 0x200F ||
            c in 0x202A..0x202E ||
            c in 0x2066..0x2069
    }
}
