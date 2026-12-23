package com.transferencialocal

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

/**
 * Keeps the app connected while its screen is not visible. Android requires a permanent
 * notification for that, which is also the way to disconnect.
 */
class ConnectionService : Service() {
    private val chat get() = (application as TransferApp).chat

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_DISCONNECT) {
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            ServiceCompat.startForeground(
                this,
                Notifier.CONNECTION_ID,
                Notifier.connection(this),
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
                } else {
                    0
                }
            )
        } catch (_: RuntimeException) {
            // Android may refuse when it restarts the app by itself; opening it starts this again.
            stopSelf()
            return START_NOT_STICKY
        }
        chat.onServiceRunning(true)
        return START_STICKY
    }

    override fun onDestroy() {
        chat.onServiceRunning(false)
        super.onDestroy()
    }

    companion object {
        const val ACTION_DISCONNECT = "com.transferencialocal.DESCONECTAR"

        /** Only while the app is visible: Android does not allow it from the background. */
        fun start(context: Context) {
            runCatching {
                ContextCompat.startForegroundService(context, Intent(context, ConnectionService::class.java))
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, ConnectionService::class.java))
        }
    }
}
