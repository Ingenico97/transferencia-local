package com.transferencialocal

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import android.util.Log
import uniffi.core_ffi.RelayStore
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Keeps what identifies this device before the relay and opens what waits there. The file is
 * encrypted with a key that never leaves the Keystore of Android, so a copy of it is useless.
 */
class RelayKeystore(context: Context) : RelayStore {
    private val file = AtomicFile(File(context.filesDir, "relay_link"))

    override fun load(): ByteArray? {
        if (!file.baseFile.exists()) return null
        return try {
            val saved = file.readFully()
            val cipher = Cipher.getInstance(CIPHER)
            cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(TAG_BITS, saved, 0, IV_BYTES))
            cipher.doFinal(saved, IV_BYTES, saved.size - IV_BYTES)
        } catch (e: Exception) {
            // It has to be linked again.
            Log.w("RelayKeystore", "the link could not be read", e)
            null
        }
    }

    override fun save(secrets: ByteArray?): Boolean {
        if (secrets == null) {
            file.delete()
            return true
        }
        return try {
            val cipher = Cipher.getInstance(CIPHER)
            cipher.init(Cipher.ENCRYPT_MODE, key())
            val sealed = cipher.doFinal(secrets)
            val out = file.startWrite()
            try {
                out.write(cipher.iv)
                out.write(sealed)
                file.finishWrite(out)
            } catch (e: Exception) {
                file.failWrite(out)
                throw e
            }
            true
        } catch (e: Exception) {
            Log.w("RelayKeystore", "the link could not be saved", e)
            false
        } finally {
            secrets.fill(0)
        }
    }

    private fun key(): SecretKey {
        val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
        (store.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        // Usable with the screen locked: messages also arrive then.
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER).apply { init(spec) }.generateKey()
    }

    private companion object {
        const val PROVIDER = "AndroidKeyStore"
        const val ALIAS = "relevo"
        const val CIPHER = "AES/GCM/NoPadding"
        const val IV_BYTES = 12
        const val TAG_BITS = 128
    }
}
