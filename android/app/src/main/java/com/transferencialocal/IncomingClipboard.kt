package com.transferencialocal

import android.content.ClipboardManager
import android.content.Context
import android.net.Uri

/** What is copied, as something that can be sent. */
object IncomingClipboard {
    /** `null` if there is nothing usable. Android only allows it while the app is in front. */
    fun read(context: Context, nameOf: (Uri) -> String): IncomingShare? {
        val clip = context.getSystemService(ClipboardManager::class.java)?.primaryClip ?: return null
        val items = (0 until clip.itemCount).map(clip::getItemAt)
        val files = items.mapNotNull { it.uri }
            .filter { IncomingShares.isAcceptable(it.scheme, it.authority, context.packageName) }
            .map { SharedFile(it, nameOf(it)) }
        if (files.isNotEmpty()) return IncomingShare(files, null, null)
        val text = items.mapNotNull { it.text?.toString() }.joinToString("\n").trim()
        return if (text.isEmpty()) null else IncomingShares.ofText(text)
    }
}
