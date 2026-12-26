package com.transferencialocal

import android.app.PendingIntent
import android.content.pm.PackageInstaller
import android.os.Build
import androidx.annotation.ChecksSdkIntAtLeast
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.ChatMetaDto
import uniffi.core_ffi.MessageDto

/** How an installation ended, or what it needs, in words for the person. */
sealed interface InstallOutcome {
    data object Installed : InstallOutcome
    /** Android wants to show its own confirmation. */
    data object NeedsPerson : InstallOutcome
    /** The person said no: nothing to tell. */
    data object Cancelled : InstallOutcome
    data class Failed(val message: String) : InstallOutcome
}

/** Rules for installing a received `.apk`, kept apart from Android so that they can be tested. */
object ApkInstall {
    /** `PackageInstaller.EXTRA_DEVELOPER_VERIFICATION_FAILURE_REASON`, only named since API 36.1. */
    const val EXTRA_VERIFICATION_REASON = "android.content.pm.extra.DEVELOPER_VERIFICATION_FAILURE_REASON"
    private const val REASON_NO_NETWORK = 1
    private const val REASON_DEVELOPER_BLOCKED = 2

    const val GONE = "El archivo ya no está en Descargas o cambió después de recibirse. Pide que lo envíen otra vez."

    /** How long a request survives while the person is in the settings of Android. */
    const val RESUME_TTL_MS = 10 * 60_000L

    /** A clock that moved backwards does not make a request last longer. */
    fun canResume(savedAtMs: Long, nowMs: Long): Boolean = nowMs - savedAtMs in 0..RESUME_TTL_MS

    fun isApk(msg: MessageDto): Boolean =
        msg.blake3Hex != null && MediaStoreHelpers.isApk(msg.sanitizedName ?: msg.originalName, msg.mimeType)

    /** Only what came from another device is offered for installing. */
    fun isOffered(msg: MessageDto): Boolean =
        !msg.isLocal && msg.blobState is BlobStateDto.Available && isApk(msg)

    /** The copy this app saved in Downloads, even if the chat opens another one sent from here. */
    fun locatorOf(msg: MessageDto, meta: ChatMetaDto?): String? =
        listOfNotNull(meta?.received?.get(msg.blake3Hex), msg.localLocator)
            .firstOrNull(MediaStoreHelpers::isDownloadsRow)

    /** Android 12 and later refuse a result address that they cannot complete. */
    fun resultFlags(sdk: Int): Int =
        PendingIntent.FLAG_UPDATE_CURRENT or
            if (sdk >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0

    @ChecksSdkIntAtLeast(api = Build.VERSION_CODES.S, parameter = 0)
    fun canRequireConfirmation(sdk: Int): Boolean = sdk >= Build.VERSION_CODES.S

    /** From Android 11 on, an app reads its own files in Downloads by their path. */
    fun canReadByPath(sdk: Int): Boolean = sdk >= Build.VERSION_CODES.R

    /** With an unknown [apkPackage], the warning is given just in case. */
    fun transferWarning(apkPackage: String?, ownPackage: String, activeTransfers: Int): String? = when {
        apkPackage == ownPackage && activeTransfers > 0 ->
            "Esta app se cerrará al actualizarse y cortará las transferencias en curso. Espera a que terminen."
        apkPackage == ownPackage -> "Es una versión de esta misma app: se cerrará al actualizarse."
        apkPackage == null && activeTransfers > 0 ->
            "Hay transferencias en curso. Si este archivo actualiza esta misma app, se cortarán."
        else -> null
    }

    /**
     * [verificationReason] is `null` if Android sent none. Android uses the same status when the
     * person cancels and when a verifier says no; only the first one is silent.
     */
    fun outcome(status: Int, statusMessage: String?, verificationReason: Int?): InstallOutcome {
        val detail = statusMessage.orEmpty()
        return when (status) {
            PackageInstaller.STATUS_SUCCESS -> InstallOutcome.Installed
            PackageInstaller.STATUS_PENDING_USER_ACTION -> InstallOutcome.NeedsPerson
            PackageInstaller.STATUS_FAILURE_ABORTED -> when {
                verificationReason == REASON_NO_NETWORK -> InstallOutcome.Failed(
                    "Android no pudo verificar a quien creó la app porque falta Internet. Conéctate y prueba otra vez."
                )
                verificationReason == REASON_DEVELOPER_BLOCKED -> InstallOutcome.Failed(
                    "Android no la instaló porque quien creó la app no está verificado por Google."
                )
                verificationReason != null -> InstallOutcome.Failed(
                    "Android no pudo verificar a quien creó la app. Prueba otra vez más tarde."
                )
                "VERIFICATION" in detail -> InstallOutcome.Failed(
                    "La protección del equipo (por ejemplo, Play Protect) rechazó esta app."
                )
                else -> InstallOutcome.Cancelled
            }
            PackageInstaller.STATUS_FAILURE_BLOCKED -> InstallOutcome.Failed(
                "El equipo bloqueó la instalación. En un Samsung suele ser el Bloqueador automático " +
                    "(Ajustes, Seguridad y privacidad); también puede ser una regla de tu trabajo o Play Protect."
            )
            PackageInstaller.STATUS_FAILURE_CONFLICT -> InstallOutcome.Failed(
                "Choca con una app ya instalada, casi siempre porque tiene otra firma. Tendrías que " +
                    "desinstalar la anterior, y eso borra sus datos."
            )
            PackageInstaller.STATUS_FAILURE_INCOMPATIBLE -> InstallOutcome.Failed(
                "No es compatible con este equipo: pide otra versión de Android, otro procesador o le faltan partes."
            )
            PackageInstaller.STATUS_FAILURE_STORAGE -> InstallOutcome.Failed(NO_ROOM)
            PackageInstaller.STATUS_FAILURE_TIMEOUT ->
                InstallOutcome.Failed("Android tardó demasiado en instalarla. Prueba otra vez.")
            PackageInstaller.STATUS_FAILURE_INVALID -> InstallOutcome.Failed(
                if ("VERSION_DOWNGRADE" in detail) {
                    "Ya tienes instalada una versión más nueva de esta app."
                } else {
                    "El archivo no es un APK válido o está dañado. Pide que lo envíen otra vez."
                }
            )
            else -> InstallOutcome.Failed("Android no pudo instalarla." + if (detail.isEmpty()) "" else " Detalle: $detail")
        }
    }

    const val NO_ROOM = "No hay espacio suficiente para instalarla. Libera espacio y prueba otra vez."
}
