package com.transferencialocal

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.SystemClock
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.TimeUnit

/**
 * Looks from time to time for what waits in the relay, in case Android closed [ConnectionService].
 * With the phone still and its screen off Android delays it: it is not the main way.
 */
class RelayWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {

    override suspend fun doWork(): Result {
        val chat = withContext(Dispatchers.Main) { (applicationContext as TransferApp).chat }
        chat.collectFromRelay()
        return Result.success()
    }

    companion object {
        private const val PERIODIC = "relevo"
        private const val ONCE = "relevo_ahora"
        private val online = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()

        fun schedule(context: Context, on: Boolean) {
            val work = WorkManager.getInstance(context)
            if (on) {
                val request = PeriodicWorkRequestBuilder<RelayWorker>(15, TimeUnit.MINUTES).setConstraints(online).build()
                work.enqueueUniquePeriodicWork(PERIODIC, ExistingPeriodicWorkPolicy.KEEP, request)
            } else {
                work.cancelUniqueWork(PERIODIC)
            }
        }

        fun now(context: Context) {
            val request = OneTimeWorkRequestBuilder<RelayWorker>().setConstraints(online).build()
            WorkManager.getInstance(context).enqueueUniqueWork(ONCE, ExistingWorkPolicy.KEEP, request)
        }
    }
}

/**
 * Checks the connection with the relay while [ConnectionService] is alive. With the phone asleep
 * the app cannot count time by itself, and a network can drop a quiet connection without saying so.
 */
class RelayCheck : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent) {
        val chat = (context.applicationContext as TransferApp).chat
        if (!chat.isServiceRunning) return
        schedule(context)
        val pending = goAsync()
        CoroutineScope(Dispatchers.Default).launch {
            try {
                chat.checkRelay()
            } finally {
                pending.finish()
            }
        }
    }

    companion object {
        /** Android allows one every nine minutes with the phone asleep. */
        private const val EVERY_MS = 10 * 60_000L

        private fun intent(context: Context) = PendingIntent.getBroadcast(
            context, 0, Intent(context, RelayCheck::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        fun schedule(context: Context) {
            context.getSystemService(AlarmManager::class.java)?.setAndAllowWhileIdle(
                AlarmManager.ELAPSED_REALTIME_WAKEUP, SystemClock.elapsedRealtime() + EVERY_MS, intent(context)
            )
        }

        fun cancel(context: Context) {
            context.getSystemService(AlarmManager::class.java)?.cancel(intent(context))
        }
    }
}
