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
                    // The second one also lets it start when the phone does.
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE or
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
                } else {
                    0
                }
            )
        } catch (_: RuntimeException) {
            // Android may refuse when it restarts the app by itself; opening it starts this again.
            RelayWorker.now(this)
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

        private const val PREFS = "conexion"
        private const val WANTED = "servicio_activo"

        /** Whether it should be running, for when nothing else of the app is. */
        fun isWanted(context: Context): Boolean =
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean(WANTED, false)

        fun setWanted(context: Context, wanted: Boolean) {
            if (isWanted(context) != wanted) {
                context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putBoolean(WANTED, wanted).apply()
            }
        }

        /**
         * `false` if Android does not allow it, as it does from the background except when the phone
         * starts or the battery has no restrictions.
         */
        fun start(context: Context): Boolean = runCatching {
            ContextCompat.startForegroundService(context, Intent(context, ConnectionService::class.java))
        }.isSuccess

        fun stop(context: Context) {
            context.stopService(Intent(context, ConnectionService::class.java))
        }
    }
}
