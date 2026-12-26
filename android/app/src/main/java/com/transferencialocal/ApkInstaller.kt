package com.transferencialocal

import android.app.Application
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.Uri
import android.os.Build
import android.os.UserManager
import android.os.storage.StorageManager
import android.provider.MediaStore
import android.widget.Toast
import androidx.core.content.IntentCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.io.IOException
import kotlinx.coroutines.currentCoroutineContext
import uniffi.core_ffi.FileHasher

/** A received `.apk` that the person wants to install. */
data class ApkRequest(
    val msgId: String,
    val sender: String,
    val fileName: String,
    val sizeBytes: Long,
    val locator: String,
    /** BLAKE3 it had when it was received. */
    val blake3Hex: String,
    /** What the file says about itself; `null` if Android does not let it be read in place. */
    val appName: String? = null,
    val packageName: String? = null
)

sealed interface InstallStep {
    val request: ApkRequest

    data class Confirm(override val request: ApkRequest, val allowed: Boolean) : InstallStep
    data class Copying(override val request: ApkRequest, val done: Long) : InstallStep
    /** [question] is Android's own confirmation, until it is shown. */
    data class Waiting(override val request: ApkRequest, val question: Intent?) : InstallStep
    data class Failed(override val request: ApkRequest, val message: String) : InstallStep
}

/** What stops an installation, already in words for the person. */
private class InstallProblem(message: String) : Exception(message)

/**
 * Installs a received `.apk` straight from Downloads, without another copy inside the app. Android
 * always asks the person before installing.
 */
class ApkInstaller(private val app: Application) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val packageInstaller get() = app.packageManager.packageInstaller
    private val prefs = app.getSharedPreferences("instalacion", Context.MODE_PRIVATE)
    private val _step = MutableStateFlow<InstallStep?>(null)
    val step: StateFlow<InstallStep?> = _step.asStateFlow()

    private var job: Job? = null

    /** Held to give the session to Android or to cancel it, so that one never starts cancelled. */
    private val handover = Any()

    /** The only session whose results count. */
    @Volatile
    private var activeSession: Int? = null

    private val isBusy get() = _step.value.let { it is InstallStep.Copying || it is InstallStep.Waiting }

    /** Shows the confirmation of the app, or why it cannot be installed. */
    fun ask(request: ApkRequest) {
        if (isBusy) {
            Toast.makeText(app, "Ya hay una instalación en curso.", Toast.LENGTH_SHORT).show()
            return
        }
        job?.cancel()
        job = scope.launch(Dispatchers.IO) {
            _step.value = try {
                checkAllowed()
                checkFile(request)
                InstallStep.Confirm(describe(request), app.packageManager.canRequestPackageInstalls())
            } catch (e: InstallProblem) {
                InstallStep.Failed(request, e.message.orEmpty())
            } catch (e: RuntimeException) {
                currentCoroutineContext().ensureActive()
                InstallStep.Failed(request, "Android no permitió revisarla: ${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    fun install() {
        val request = (_step.value as? InstallStep.Confirm)?.request ?: return
        _step.value = InstallStep.Copying(request, 0)
        job = scope.launch(Dispatchers.IO) {
            try {
                write(request)
            } catch (e: InstallProblem) {
                fail(request, e.message.orEmpty())
            } catch (e: IOException) {
                val full = generateSequence<Throwable>(e) { it.cause }.any { "ENOSPC" in it.message.orEmpty() }
                fail(request, if (full) ApkInstall.NO_ROOM else "No se pudo leer el archivo; puede haberse movido o borrado.")
            } catch (e: RuntimeException) {
                // Cancelling is one of these too, and then the step is already empty.
                currentCoroutineContext().ensureActive()
                fail(request, "Android no permitió instalarla: ${e.message ?: e.javaClass.simpleName}")
            }
        }
    }

    /** Closes the dialog and leaves nothing half done. */
    fun close() {
        synchronized(handover) {
            job?.cancel()
            _step.value = null
            activeSession?.let(::abandon)
            activeSession = null
        }
    }

    /** Call it before sending the person to the settings: Android may close the app there. */
    fun rememberRequest() {
        val request = _step.value?.request ?: return
        prefs.edit().putString(KEY_MESSAGE, request.msgId).putLong(KEY_AT, System.currentTimeMillis()).commit()
    }

    /** Message that was waiting for the permission. It is given only once. */
    fun takeRemembered(): String? {
        val msgId = prefs.getString(KEY_MESSAGE, null) ?: return null
        val at = prefs.getLong(KEY_AT, 0)
        prefs.edit().clear().apply()
        return msgId.takeIf { ApkInstall.canResume(at, System.currentTimeMillis()) }
    }

    /** Android's confirmation, to be opened by the visible screen. It is given only once. */
    fun takeQuestion(): Intent? {
        val waiting = _step.value as? InstallStep.Waiting ?: return null
        val question = waiting.question ?: return null
        return question.takeIf { _step.compareAndSet(waiting, waiting.copy(question = null)) }
    }

    fun questionFailed() {
        val request = _step.value?.request ?: return
        close()
        _step.value = InstallStep.Failed(request, "Android no pudo mostrar su confirmación.")
    }

    fun onStatus(intent: Intent) {
        val session = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1)
        val request = _step.value?.request
        if (session == -1 || session != activeSession || request == null) return
        val reason = ApkInstall.EXTRA_VERIFICATION_REASON
        val outcome = ApkInstall.outcome(
            intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE),
            intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE),
            if (intent.hasExtra(reason)) intent.getIntExtra(reason, 0) else null
        )
        if (outcome == InstallOutcome.NeedsPerson) {
            val question = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java)
            _step.value = InstallStep.Waiting(request, question)
            if (question == null) questionFailed()
            return
        }
        activeSession = null
        _step.value = (outcome as? InstallOutcome.Failed)?.let { InstallStep.Failed(request, it.message) }
        if (outcome == InstallOutcome.Installed) {
            Toast.makeText(app, "${request.appName ?: request.fileName} se instaló.", Toast.LENGTH_LONG).show()
        }
    }

    private fun fail(request: ApkRequest, message: String) {
        // Cancelled meanwhile: nothing to tell.
        _step.update { if (it?.request == request) InstallStep.Failed(request, message) else it }
    }

    private fun checkAllowed() {
        val users = app.getSystemService(UserManager::class.java)
        val blocked = listOf(
            UserManager.DISALLOW_INSTALL_APPS,
            UserManager.DISALLOW_INSTALL_UNKNOWN_SOURCES,
            UserManager.DISALLOW_INSTALL_UNKNOWN_SOURCES_GLOBALLY
        ).any(users::hasUserRestriction)
        if (blocked) {
            throw InstallProblem("Este equipo no permite instalar apps de fuera de la tienda. Lo decide quien lo administra.")
        }
    }

    /** The file must be the one this app saved in Downloads, and still have the size it had. */
    private fun checkFile(request: ApkRequest) {
        if (!MediaStoreHelpers.isDownloadsRow(request.locator)) throw InstallProblem(ApkInstall.GONE)
        val uri = Uri.parse(request.locator)
        val ours = runCatching {
            app.contentResolver.query(uri, arrayOf(MediaStore.MediaColumns.OWNER_PACKAGE_NAME), null, null, null)
                ?.use { it.moveToFirst() && it.getString(0) == app.packageName }
        }.getOrNull() == true
        val size = runCatching { app.contentResolver.openFileDescriptor(uri, "r")?.use { it.statSize } }.getOrNull()
        if (!ours || request.sizeBytes <= 0 || size != request.sizeBytes) throw InstallProblem(ApkInstall.GONE)
    }

    private fun describe(request: ApkRequest): ApkRequest {
        if (!ApkInstall.canReadByPath(Build.VERSION.SDK_INT)) return request
        return runCatching {
            @Suppress("DEPRECATION")
            val path = app.contentResolver
                .query(Uri.parse(request.locator), arrayOf(MediaStore.MediaColumns.DATA), null, null, null)
                ?.use { if (it.moveToFirst()) it.getString(0) else null }
            val info = path?.let { app.packageManager.getPackageArchiveInfo(it, 0) } ?: return request
            val label = info.applicationInfo?.let {
                it.sourceDir = path
                it.publicSourceDir = path
                it.loadLabel(app.packageManager).toString()
            }
            // The file writes its own name: one line, without characters that disguise it.
            val name = label?.filterNot(MediaStoreHelpers::isForbiddenControlOrBidi)?.trim()?.take(60)
            request.copy(appName = name?.ifEmpty { null }, packageName = info.packageName)
        }.getOrDefault(request)
    }

    private suspend fun write(request: ApkRequest) {
        checkAllowed()
        checkFile(request)
        // Left by an installation that the app could not finish.
        packageInstaller.mySessions.forEach { abandon(it.sessionId) }

        val storage = app.getSystemService(StorageManager::class.java)
        val free = try {
            storage.getAllocatableBytes(storage.getUuidForPath(app.filesDir))
        } catch (e: IOException) {
            throw InstallProblem("Android no pudo decir cuánto espacio queda: ${e.message.orEmpty()}")
        }
        if (free < request.sizeBytes) throw InstallProblem(ApkInstall.NO_ROOM)

        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setSize(request.sizeBytes)
        if (ApkInstall.canRequireConfirmation(Build.VERSION.SDK_INT)) {
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_REQUIRED)
        }
        val id = packageInstaller.createSession(params)
        try {
            packageInstaller.openSession(id).use { session ->
                copy(request, session)
                val context = currentCoroutineContext()
                synchronized(handover) {
                    context.ensureActive()
                    activeSession = id
                    _step.update { if (it?.request == request) InstallStep.Waiting(request, null) else it }
                    session.commit(resultAddress(id))
                }
            }
        } catch (t: Throwable) {
            if (activeSession == id) activeSession = null
            abandon(id)
            throw t
        }
    }

    /**
     * Checks the very bytes handed to Android: a file changed at any time since it was received,
     * even during the copy, is never installed.
     */
    private suspend fun copy(request: ApkRequest, session: PackageInstaller.Session) {
        val input = app.contentResolver.openInputStream(Uri.parse(request.locator))
            ?: throw IOException("sin acceso al archivo")
        val hasher = FileHasher()
        input.use { from ->
            session.openWrite("base.apk", 0, request.sizeBytes).use { to ->
                val buffer = ByteArray(MediaStoreHelpers.MAX_READ_CHUNK_BYTES)
                var done = 0L
                var shown = 0L
                while (true) {
                    currentCoroutineContext().ensureActive()
                    val read = from.read(buffer)
                    if (read <= 0) break
                    to.write(buffer, 0, read)
                    hasher.update(if (read == buffer.size) buffer else buffer.copyOf(read))
                    done += read
                    if (done - shown >= request.sizeBytes / 100) {
                        shown = done
                        _step.update { if (it is InstallStep.Copying) it.copy(done = done) else it }
                    }
                }
                val same = done == request.sizeBytes && hasher.finishHex().equals(request.blake3Hex, ignoreCase = true)
                if (!same) throw InstallProblem(ApkInstall.GONE)
                session.fsync(to)
            }
        }
    }

    private fun resultAddress(session: Int) = PendingIntent.getBroadcast(
        app,
        session,
        Intent(app, InstallReceiver::class.java),
        ApkInstall.resultFlags(Build.VERSION.SDK_INT)
    ).intentSender

    private fun abandon(session: Int) {
        runCatching { packageInstaller.abandonSession(session) }
    }

    private companion object {
        const val KEY_MESSAGE = "mensaje"
        const val KEY_AT = "desde"
    }
}

/** Where Android tells how an installation goes. */
class InstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        (context.applicationContext as TransferApp).installer.onStatus(intent)
    }
}
