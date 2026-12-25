package com.transferencialocal

import android.app.Application
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.ViewModelStoreOwner

/**
 * Owns the only [ChatViewModel]. It lives as long as the process and not as long as the screen, so
 * that [ConnectionService] can keep receiving after the screen is closed.
 */
class TransferApp : Application(), ViewModelStoreOwner {
    override val viewModelStore = ViewModelStore()

    val installer: ApkInstaller by lazy { ApkInstaller(this) }

    /** Use it from the main thread. */
    val chat: ChatViewModel by lazy {
        ViewModelProvider(this, ViewModelProvider.AndroidViewModelFactory.getInstance(this))[ChatViewModel::class.java]
    }
}
