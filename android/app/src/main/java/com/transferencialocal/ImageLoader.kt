package com.transferencialocal

import android.content.ContentResolver
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.Uri
import android.util.LruCache
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.asImageBitmap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import java.util.Collections

/**
 * Thumbnails and full view of images already on this device. Decided by content and not by name, shrunk while decoding so a huge image never fills the memory.
 */
class ImageLoader(private val resolver: ContentResolver) {
    private val thumbs = object : LruCache<String, ImageBitmap>(24 * 1024 * 1024) {
        override fun sizeOf(key: String, value: ImageBitmap) = value.asAndroidBitmap().byteCount
    }
    private val failed: MutableSet<String> = Collections.synchronizedSet(HashSet())
    private val slots = Semaphore(2)

    fun cachedThumb(hash: String): ImageBitmap? = thumbs.get(hash)

    fun hasFailed(hash: String): Boolean = hash in failed

    /** Its file was downloaded again or deleted. */
    fun forget(hash: String) {
        failed -= hash
        thumbs.remove(hash)
    }

    /** `null` if it cannot be shown: the normal file card is used. */
    suspend fun thumb(hash: String, locator: String): ImageBitmap? {
        cachedThumb(hash)?.let { return it }
        if (hasFailed(hash)) return null
        val image = load(locator, THUMB_SIDE)
        if (image == null) failed += hash else thumbs.put(hash, image)
        return image
    }

    suspend fun full(locator: String): ImageBitmap? = load(locator, FULL_SIDE)

    private suspend fun load(locator: String, maxSide: Int): ImageBitmap? = slots.withPermit {
        withContext(Dispatchers.IO) {
            try {
                if (!MediaStoreHelpers.isAllowedContentLocator(locator)) return@withContext null
                val source = ImageDecoder.createSource(resolver, Uri.parse(locator))
                ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
                    val (w, h) = info.size.width to info.size.height
                    if (info.mimeType !in ALLOWED || w > MAX_SOURCE_SIDE || h > MAX_SOURCE_SIDE) {
                        throw IllegalArgumentException("imagen no admitida")
                    }
                    val largest = maxOf(w, h)
                    if (largest > maxSide) {
                        val k = maxSide.toDouble() / largest
                        decoder.setTargetSize(
                            (w * k).toInt().coerceAtLeast(1),
                            (h * k).toInt().coerceAtLeast(1)
                        )
                    }
                    // Some photos would take twice the memory for colors that are not noticed here.
                    decoder.memorySizePolicy = ImageDecoder.MEMORY_POLICY_LOW_RAM
                    decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                }.also(Bitmap::prepareToDraw).asImageBitmap()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                null
            } catch (_: OutOfMemoryError) {
                null
            }
        }
    }

    companion object {
        private const val THUMB_SIDE = 720
        private const val FULL_SIDE = 4_096
        private const val MAX_SOURCE_SIDE = 16_384
        private const val MAX_FILE_BYTES = 64L * 1024 * 1024
        private val ALLOWED = setOf(
            "image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp", "image/x-ms-bmp",
            "image/heic", "image/heif"
        )
        private val EXTENSIONS = setOf("png", "jpg", "jpeg", "webp", "gif", "bmp", "heic", "heif")

        /** Cheap check by name, only to know whether it is worth trying. */
        fun looksLikeImage(name: String, sizeBytes: ULong?): Boolean =
            (sizeBytes ?: 0u) <= MAX_FILE_BYTES.toULong() &&
                name.substringAfterLast('.', "").lowercase() in EXTENSIONS
    }
}
