package com.transferencialocal

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * Links the test app without a camera, and says how it is:
 *
 *     adb shell am broadcast -n com.transferencialocal.prueba/com.transferencialocal.TestReceiver --es uri '…'
 *
 * With `--ez parar true` it closes the service, as Android could do, and with `--ez revisar true`
 * it looks at the relay as it does every 15 minutes.
 */
class TestReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val chat = (context.applicationContext as TransferApp).chat
        intent.getStringExtra("uri")?.let(chat::linkRelay)
        if (intent.getBooleanExtra("parar", false)) ConnectionService.stop(context)
        if (intent.getBooleanExtra("revisar", false)) RelayWorker.now(context)
        val state = chat.uiState.value
        Log.i("Prueba", "relevo=${state.relay} servicio=${chat.isServiceRunning}")
        state.messages.takeLast(5).forEach { Log.i("Prueba", "${it.kind} ${it.text ?: it.originalName} ${it.blobState}") }
    }
}
