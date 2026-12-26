package com.transferencialocal

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import com.transferencialocal.ui.copyText

/** What a new message says in its notification. */
data class Notice(val title: String, val body: String, val copy: String?, val link: String?)

/** At most a few in a row: a device that was off for days sends everything at once. */
class Burst(private val max: Int = 4, private val windowMs: Long = 12_000) {
    enum class Turn { SHOW, SAY_MORE, SILENT }

    private var since = 0L
    private var count = 0

    @Synchronized
    fun next(nowMs: Long): Turn {
        if (nowMs - since > windowMs) {
            since = nowMs
            count = 0
        }
        count++
        return when {
            count < max -> Turn.SHOW
            count == max -> Turn.SAY_MORE
            else -> Turn.SILENT
        }
    }
}

/** Notifications of the app: the permanent one of the connection and one for each new message. */
object Notifier {
    const val CONNECTION_ID = 1
    private const val CHANNEL_CONNECTION = "conexion"
    private const val CHANNEL_MESSAGES = "mensajes"
    private const val TAG_MESSAGE = "mensaje"
    private const val MORE_ID = 2
    private const val MAX_BODY = 400
    private val burst = Burst()

    fun textNotice(sender: String, text: String): Notice {
        val link = Markdown.parse(text).flatMap { it.spans }.firstNotNullOfOrNull { it.link }
        val clean = text.trim().replace(Regex("\\s+"), " ")
        return Notice(sender, if (clean.length > MAX_BODY) clean.take(MAX_BODY) + "…" else clean, text.trim(), link)
    }

    fun canShow(context: Context): Boolean =
        context.getSystemService(NotificationManager::class.java).areNotificationsEnabled() &&
            (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED)

    private fun manager(context: Context): NotificationManager {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannels(
            listOf(
                NotificationChannel(CHANNEL_CONNECTION, "Conexión en segundo plano", NotificationManager.IMPORTANCE_LOW)
                    .apply { setShowBadge(false) },
                NotificationChannel(CHANNEL_MESSAGES, "Mensajes y archivos", NotificationManager.IMPORTANCE_HIGH)
            )
        )
        return manager
    }

    private fun builder(context: Context, channel: String) =
        NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentIntent(openApp(context))

    private fun openApp(context: Context): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    )

    fun connection(context: Context): Notification {
        manager(context)
        val stop = PendingIntent.getService(
            context,
            0,
            Intent(context, ConnectionService::class.java).setAction(ConnectionService.ACTION_DISCONNECT),
            PendingIntent.FLAG_IMMUTABLE
        )
        return builder(context, CHANNEL_CONNECTION)
            .setContentTitle("Conectado a tus equipos")
            .setContentText("Recibe mensajes y archivos en segundo plano.")
            .setOngoing(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(0, "Desconectar", stop)
            .build()
    }

    fun showText(context: Context, msgId: String, notice: Notice) = post(context, msgId) { id ->
        setContentTitle(notice.title)
        setContentText(notice.body)
        setStyle(NotificationCompat.BigTextStyle().bigText(notice.body))
        notice.copy?.let { text ->
            val copy = Intent(context, CopyReceiver::class.java)
                .putExtra(CopyReceiver.EXTRA_TEXT, text)
                .putExtra(CopyReceiver.EXTRA_ID, id)
            addAction(
                0,
                "Copiar",
                PendingIntent.getBroadcast(
                    context,
                    id,
                    copy,
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
                )
            )
        }
        val url = notice.link?.let(UrlValidation::validateHttpUrl)
        addAction(0, "Abrir", if (url == null) openApp(context) else view(context, id, Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE)))
    }

    fun showFile(context: Context, msgId: String, sender: String, name: String, locator: String, mime: String?) =
        post(context, msgId) { id ->
            setContentTitle(sender)
            setContentText("Archivo recibido: $name")
            when {
                // The app asks first. Any app can open its screen, so only the message travels here
                // and the rest is read from the chat.
                MediaStoreHelpers.isApk(name, mime) -> {
                    val install = view(
                        context,
                        id,
                        Intent(context, MainActivity::class.java)
                            .setAction(MainActivity.ACTION_INSTALL)
                            .putExtra(MainActivity.EXTRA_MESSAGE, msgId)
                    )
                    setContentIntent(install)
                    addAction(0, "Instalar", install)
                }
                MediaStoreHelpers.isAllowedContentLocator(locator) -> {
                    val open = Intent(Intent.ACTION_VIEW)
                        .setDataAndType(Uri.parse(locator), MediaStoreHelpers.mimeFor(name, mime))
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    addAction(0, "Abrir", view(context, id, open))
                }
            }
        }

    private fun view(context: Context, id: Int, intent: Intent): PendingIntent = PendingIntent.getActivity(
        context,
        id,
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    )

    private fun post(context: Context, msgId: String, fill: NotificationCompat.Builder.(Int) -> Unit) {
        if (!canShow(context)) return
        val manager = manager(context)
        val base = builder(context, CHANNEL_MESSAGES)
            .setAutoCancel(true)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
        when (burst.next(System.currentTimeMillis())) {
            Burst.Turn.SHOW -> {
                val id = msgId.hashCode()
                manager.notify(TAG_MESSAGE, id, base.apply { fill(id) }.build())
            }
            Burst.Turn.SAY_MORE -> manager.notify(
                TAG_MESSAGE,
                MORE_ID,
                base.setContentTitle("Transferencia Local").setContentText("Hay más mensajes nuevos").build()
            )
            Burst.Turn.SILENT -> Unit
        }
    }

    fun clearMessages(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.activeNotifications.filter { it.tag == TAG_MESSAGE }.forEach { manager.cancel(it.tag, it.id) }
    }

    /** What was deleted must not stay readable in a notification. */
    fun forget(context: Context, msgId: String) = dismiss(context, msgId.hashCode())

    fun dismiss(context: Context, id: Int) {
        context.getSystemService(NotificationManager::class.java).cancel(TAG_MESSAGE, id)
    }
}

/** "Copiar" in a notification: works without opening the app. */
class CopyReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        intent.getStringExtra(EXTRA_TEXT)?.let { copyText(context, it, "Copiado") }
        Notifier.dismiss(context, intent.getIntExtra(EXTRA_ID, 0))
    }

    companion object {
        const val EXTRA_TEXT = "texto"
        const val EXTRA_ID = "id"
    }
}
