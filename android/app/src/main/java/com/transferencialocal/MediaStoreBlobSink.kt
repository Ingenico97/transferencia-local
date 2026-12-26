package com.transferencialocal

import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import uniffi.core_ffi.FileRemovalDto
import uniffi.core_ffi.PlatformBlobSink
import uniffi.core_ffi.SinkException
import java.io.File
import java.io.FileInputStream
import java.io.FileNotFoundException
import java.io.IOException
import java.util.Locale

/**
 * Android platform adapter implementing [PlatformBlobSink] over `MediaStore.Downloads`
 * (API 29+) and `OpenDocument` content URIs without maintaining a persistent hidden cache.
 */
class MediaStoreBlobSink(context: Context) : PlatformBlobSink {

    private val contentResolver: ContentResolver = context.applicationContext.contentResolver
    private val packageName: String = context.packageName

    override fun publishVerifiedBlob(
        stagingPath: String,
        sanitizedName: String,
        mimeType: String,
        blake3Hex: String
    ): String {
        val stagingFile = File(stagingPath)
        if (!stagingFile.exists() || !stagingFile.isFile) {
            throw SinkException.NotFound("Archivo temporal no encontrado: $stagingPath")
        }

        val displayName = MediaStoreHelpers.safeDownloadDisplayName(sanitizedName, blake3Hex)
        val safeMime = MediaStoreHelpers.mimeFor(sanitizedName, mimeType)

        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, displayName)
            put(MediaStore.Downloads.MIME_TYPE, safeMime)
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
            put(MediaStore.Downloads.IS_PENDING, 1)
        }

        val targetUri = try {
            contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
        } catch (t: Throwable) {
            throw mapToSinkException("No se pudo crear fila en MediaStore.Downloads", t)
        } ?: throw SinkException.Io("MediaStore.Downloads.insert devolvió null")

        try {
            val outStream = contentResolver.openOutputStream(targetUri, "w")
                ?: throw IOException("openOutputStream devolvió null para $targetUri")

            FileInputStream(stagingFile).use { input ->
                outStream.use { output ->
                    val buffer = ByteArray(MediaStoreHelpers.MAX_READ_CHUNK_BYTES)
                    while (true) {
                        val read = input.read(buffer)
                        if (read <= 0) break
                        output.write(buffer, 0, read)
                    }
                    output.flush()
                }
            }

            val finalizeValues = ContentValues().apply {
                put(MediaStore.Downloads.IS_PENDING, 0)
            }
            contentResolver.update(targetUri, finalizeValues, null, null)
            return targetUri.toString()
        } catch (t: Throwable) {
            // Roll back pending MediaStore row so partial/corrupted files never appear in Downloads.
            runCatching { contentResolver.delete(targetUri, null, null) }
            throw mapToSinkException("Error publicando archivo en Descargas", t)
        }
    }

    override fun blobExistsWithSize(localLocator: String, expectedSize: ULong): Boolean {
        if (!MediaStoreHelpers.isAllowedContentLocator(localLocator)) return false
        return try {
            val uri = Uri.parse(localLocator)
            if (!uri.scheme.equals("content", ignoreCase = true)) return false

            val pfd = contentResolver.openFileDescriptor(uri, "r") ?: return false
            pfd.use { descriptor ->
                val statSize = descriptor.statSize
                if (statSize >= 0L) {
                    return statSize.toULong() == expectedSize
                }
            }
            val queriedSize = queryOpenableSize(uri)
            queriedSize != null && queriedSize >= 0L && queriedSize.toULong() == expectedSize
        } catch (_: SecurityException) {
            false
        } catch (_: FileNotFoundException) {
            false
        } catch (_: IllegalArgumentException) {
            false
        } catch (_: Exception) {
            false
        }
    }

    override fun openReadFd(localLocator: String): Int? {
        val uri = parseLocatorUri(localLocator)
        return try {
            val pfd = contentResolver.openFileDescriptor(uri, "r")
                ?: throw SinkException.NotFound("No se pudo abrir descriptor para $localLocator")

            // Non-seekable virtual/stream providers report statSize < 0 or fail lseek(0, SEEK_CUR).
            if (pfd.statSize < 0L) {
                pfd.close()
                return null
            }

            val isSeekable = try {
                Os.lseek(pfd.fileDescriptor, 0L, OsConstants.SEEK_CUR)
                true
            } catch (_: ErrnoException) {
                false
            }

            if (!isSeekable) {
                pfd.close()
                return null
            }

            // Ownership transfers immediately to Rust (`OwnedFd::from_raw_fd`).
            pfd.detachFd()
        } catch (e: SinkException) {
            throw e
        } catch (_: UnsupportedOperationException) {
            // Provider does not expose a file descriptor; Rust falls back to readChunk.
            null
        } catch (t: Throwable) {
            throw mapToSinkException("No se pudo abrir descriptor de lectura", t)
        }
    }

    override fun readChunk(localLocator: String, offset: ULong, len: UInt): ByteArray {
        val maxLen = MediaStoreHelpers.clampChunkLength(len)
        if (maxLen == 0) {
            return ByteArray(0)
        }
        if (offset > Long.MAX_VALUE.toULong()) {
            throw SinkException.Io("Offset fuera de rango: $offset")
        }

        val uri = parseLocatorUri(localLocator)
        return try {
            val input = contentResolver.openInputStream(uri)
                ?: throw SinkException.NotFound("No se pudo abrir stream para $localLocator")

            input.use { stream ->
                var remainingSkip = offset.toLong()
                val discardBuf = ByteArray(8_192)
                while (remainingSkip > 0L) {
                    val skipped = stream.skip(remainingSkip)
                    if (skipped > 0L) {
                        remainingSkip -= skipped
                    } else {
                        val toRead = minOf(remainingSkip, discardBuf.size.toLong()).toInt()
                        val read = stream.read(discardBuf, 0, toRead)
                        if (read <= 0) {
                            return ByteArray(0)
                        }
                        remainingSkip -= read.toLong()
                    }
                }

                val out = ByteArray(maxLen)
                var totalRead = 0
                while (totalRead < maxLen) {
                    val n = stream.read(out, totalRead, maxLen - totalRead)
                    if (n <= 0) break
                    totalRead += n
                }
                if (totalRead == maxLen) out else out.copyOf(totalRead)
            }
        } catch (e: SinkException) {
            throw e
        } catch (t: Throwable) {
            throw mapToSinkException("Error leyendo fragmento de $localLocator", t)
        }
    }

    override fun resolveSourceSize(sourceLocator: String): ULong {
        val uri = parseLocatorUri(sourceLocator)
        return try {
            val queried = queryOpenableSize(uri)
            if (queried != null && queried >= 0L) {
                return queried.toULong()
            }

            contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
                val statSize = pfd.statSize
                if (statSize >= 0L) {
                    return statSize.toULong()
                }
            }

            // Fallback for virtual document providers that do not expose OpenableColumns.SIZE or statSize.
            val stream = contentResolver.openInputStream(uri)
                ?: throw SinkException.NotFound("No se pudo abrir origen: $sourceLocator")
            stream.use { input ->
                var total = 0L
                val buf = ByteArray(MediaStoreHelpers.MAX_READ_CHUNK_BYTES)
                while (true) {
                    val n = input.read(buf)
                    if (n <= 0) break
                    total += n.toLong()
                    if (total > MediaStoreHelpers.MAX_FILE_SIZE_BYTES) {
                        throw SinkException.Io(
                            "El archivo supera el límite máximo de 4 GiB"
                        )
                    }
                }
                total.toULong()
            }
        } catch (e: SinkException) {
            throw e
        } catch (t: Throwable) {
            throw mapToSinkException("No se pudo resolver el tamaño del archivo", t)
        }
    }

    override fun removeFile(localLocator: String, chosenHere: Boolean): FileRemovalDto {
        if (!MediaStoreHelpers.isDownloadsRow(localLocator)) return FileRemovalDto.OUTSIDE
        val uri = Uri.parse(localLocator)
        return try {
            val columns = arrayOf(MediaStore.MediaColumns.OWNER_PACKAGE_NAME, MediaStore.MediaColumns.RELATIVE_PATH)
            val (owner, folder) = contentResolver.query(uri, columns, null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0) to cursor.getString(1).orEmpty() else null
            } ?: return FileRemovalDto.MISSING
            if (!chosenHere) {
                // Android itself remembers which app created each file.
                if (owner != packageName) return FileRemovalDto.FAILED
                if (!"$folder/".startsWith(Environment.DIRECTORY_DOWNLOADS + "/")) return FileRemovalDto.OUTSIDE
            }
            if (contentResolver.delete(uri, null, null) > 0) FileRemovalDto.DELETED else FileRemovalDto.FAILED
        } catch (_: Exception) {
            // Without the person in front, Android does not let an app delete what is not its own.
            FileRemovalDto.FAILED
        }
    }

    private fun queryOpenableSize(uri: Uri): Long? {
        return try {
            contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { cursor ->
                val idx = cursor.getColumnIndex(OpenableColumns.SIZE)
                if (idx >= 0 && cursor.moveToFirst() && !cursor.isNull(idx)) {
                    cursor.getLong(idx)
                } else {
                    null
                }
            }
        } catch (_: Exception) {
            null
        }
    }

    private fun parseLocatorUri(locator: String): Uri {
        if (!MediaStoreHelpers.isAllowedContentLocator(locator)) {
            throw SinkException.PermissionDenied("Solo se permiten URIs con esquema content://")
        }
        val uri = Uri.parse(locator)
        if (!uri.scheme.equals("content", ignoreCase = true)) {
            throw SinkException.PermissionDenied("Esquema URI no permitido: ${uri.scheme}")
        }
        return uri
    }

    private fun mapToSinkException(context: String, err: Throwable): SinkException {
        if (err is SinkException) return err
        val detail = err.message ?: err.javaClass.simpleName
        return when {
            err is SecurityException -> SinkException.PermissionDenied("$context: $detail")
            err is FileNotFoundException -> SinkException.NotFound("$context: $detail")
            isOutOfSpace(err) -> SinkException.DiskFull("$context: espacio insuficiente en disco")
            else -> SinkException.Io("$context: $detail")
        }
    }

    private fun isOutOfSpace(err: Throwable): Boolean {
        var current: Throwable? = err
        while (current != null) {
            if (current is ErrnoException && current.errno == OsConstants.ENOSPC) {
                return true
            }
            val msg = current.message?.lowercase(Locale.ROOT).orEmpty()
            if (msg.contains("enospc") || msg.contains("no space left")) {
                return true
            }
            current = current.cause
        }
        return false
    }
}
