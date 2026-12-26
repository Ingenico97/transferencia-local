package com.transferencialocal

import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import androidx.core.content.IntentCompat
import java.io.IOException

/** What another app sent with "Compartir". [problem] is what had to be left out, for the person. */
data class IncomingShare(val files: List<SharedFile>, val text: String?, val problem: String?)

data class SharedFile(val uri: Uri, val name: String)

object IncomingShares {
    private const val MAX_FILES = 50
    private const val MAX_TEXT_BYTES = 65_536

    /**
     * Any app can send this intent, so only `content://` addresses of other apps are taken: a
     * `file://` or one of our own could point to private data of this app.
     */
    fun isAcceptable(scheme: String?, authority: String?, ownPackage: String): Boolean {
        if (scheme != ContentResolver.SCHEME_CONTENT || authority.isNullOrEmpty()) return false
        // "user@authority" reaches the provider named after the '@'.
        val host = authority.substringAfterLast('@')
        return host != ownPackage && !host.startsWith("$ownPackage.")
    }

    /**
     * The [streams] that the other app was able to give permission for. Android checks that only for
     * what travels in the clip of the intent, where it puts the shared files by itself. Without this,
     * an app could name a file that only this one can read and have it sent.
     */
    fun <T> permitted(streams: List<T>, clip: List<T>, flags: Int): List<T> =
        if (flags and Intent.FLAG_GRANT_READ_URI_PERMISSION == 0) emptyList() else streams.filter(clip.toSet()::contains)

    /** `null` if the intent is not a share or brings nothing usable. */
    fun read(context: Context, intent: Intent, nameOf: (Uri) -> String): IncomingShare? {
        val uris: List<Uri> = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(
                IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
            )
            Intent.ACTION_SEND_MULTIPLE -> IntentCompat
                .getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
                .orEmpty()
            else -> return null
        }
        val clip = intent.clipData?.let { clip -> (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri } }
        val valid = permitted(uris, clip.orEmpty(), intent.flags)
            .filter { isAcceptable(it.scheme, it.authority, context.packageName) }
            .distinct()
        val files = valid
            .take(MAX_FILES)
            .map { SharedFile(it, nameOf(it)) }
        val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.trim()?.takeIf { it.isNotEmpty() }
        val textPart = text?.let(::ofText)
        val problem = when {
            valid.size > MAX_FILES -> "Se enviaron los primeros $MAX_FILES archivos de ${valid.size}. Comparte el resto aparte."
            uris.size > valid.size -> "La otra app no dio acceso a ${uris.size - valid.size} de los archivos."
            else -> textPart?.problem
        }
        return if (files.isEmpty() && textPart?.text == null && problem == null) {
            null
        } else {
            IncomingShare(files, textPart?.text, problem)
        }
    }

    fun ofText(text: String): IncomingShare = if (text.toByteArray().size <= MAX_TEXT_BYTES) {
        IncomingShare(emptyList(), text, null)
    } else {
        IncomingShare(emptyList(), null, "El texto es demasiado largo para un mensaje (máximo 64 KiB).")
    }

    /**
     * Copies a shared file to Downloads. The permission that comes with a share ends when this
     * app closes, and the other devices may ask for the file much later.
     */
    fun copyToDownloads(context: Context, file: SharedFile): Uri {
        val resolver = context.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, MediaStoreHelpers.safeDownloadDisplayName(file.name, ""))
            put(
                MediaStore.Downloads.MIME_TYPE,
                MediaStoreHelpers.mimeFor(file.name, runCatching { resolver.getType(file.uri) }.getOrNull())
            )
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val target = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw IOException("no se pudo crear el archivo en Descargas")
        try {
            val input = resolver.openInputStream(file.uri)
                ?: throw IOException("la otra app no entregó el archivo")
            input.use { from ->
                val output = resolver.openOutputStream(target, "w")
                    ?: throw IOException("no se pudo escribir en Descargas")
                output.use { to ->
                    val buffer = ByteArray(MediaStoreHelpers.MAX_READ_CHUNK_BYTES)
                    var total = 0L
                    while (true) {
                        val read = from.read(buffer)
                        if (read <= 0) break
                        total += read
                        if (total > MediaStoreHelpers.MAX_FILE_SIZE_BYTES) {
                            throw IOException("supera el máximo de 4 GiB")
                        }
                        to.write(buffer, 0, read)
                    }
                }
            }
            resolver.update(
                target,
                ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) },
                null,
                null
            )
            return target
        } catch (t: Throwable) {
            // Never leave half a file behind.
            runCatching { resolver.delete(target, null, null) }
            throw if (t is SecurityException) IOException("la otra app no dio permiso para leerlo", t) else t
        }
    }
}
