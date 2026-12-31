package com.transferencialocal

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Connects again after the phone restarts or the app is updated, if it was connected before. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        if (!ConnectionService.isWanted(context)) return
        // Android may refuse. Then at least what waits in the relay is collected.
        if (!ConnectionService.start(context)) RelayWorker.now(context)
    }
}
