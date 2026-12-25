package com.transferencialocal

import android.app.PendingIntent
import android.content.pm.PackageInstaller
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto

class ApkInstallTest {
    private val apk = MediaStoreHelpers.APK_MIME_TYPE
    private val octets = MediaStoreHelpers.FALLBACK_MIME_TYPE
    private val row = "content://media/external/downloads/12"

    private fun message(name: String, local: Boolean = false, mime: String? = null, locator: String? = row) = MessageDto(
        msgId = "m", originDeviceHex = "pc", isLocal = local, originSeq = 5u, createdAtMs = 100u,
        kind = MessageKindDto.ATTACHMENT, text = null, originalName = name, sanitizedName = name,
        sizeBytes = 1u, mimeType = mime, blake3Hex = "ab", localLocator = locator,
        blobState = if (locator == null) BlobStateDto.Pending else BlobStateDto.Available
    )

    @Test
    fun theExtensionDecidesWhatIsAnApk() {
        for (name in listOf("app.apk", "APP.APK", "mi.app-1.2.apk", " app.apk. ")) {
            assertTrue(name, MediaStoreHelpers.isApk(name, null))
            for (mime in listOf(null, "application/zip", octets, "image/png", "no es un tipo")) {
                assertEquals("$name $mime", apk, MediaStoreHelpers.mimeFor(name, mime))
            }
        }
        for (name in listOf("juego.xapk", "juego.apkm", "juego.apks", "app.apk.zip", "foto.jpg", "app.apk.txt")) {
            assertFalse(name, MediaStoreHelpers.isApk(name, apk))
            assertEquals("disfraz: $name", octets, MediaStoreHelpers.mimeFor(name, apk))
            assertEquals("disfraz: $name", octets, MediaStoreHelpers.mimeFor(name, " Application/VND.Android.Package-Archive "))
        }
    }

    @Test
    fun theTypeOnlyCountsWithoutAnExtension() {
        for (name in listOf("instalador", "", null)) {
            assertTrue(MediaStoreHelpers.isApk(name, apk))
            assertEquals(apk, MediaStoreHelpers.mimeFor(name, apk))
            assertFalse(MediaStoreHelpers.isApk(name, octets))
            assertFalse(MediaStoreHelpers.isApk(name, null))
        }
        assertEquals("image/jpeg", MediaStoreHelpers.mimeFor("foto.jpg", "image/jpeg"))
        assertEquals(octets, MediaStoreHelpers.mimeFor("foto.jpg", null))
    }

    @Test
    fun onlyAReceivedApkIsOffered() {
        assertTrue(ApkInstall.isOffered(message("app.apk", mime = "application/zip")))
        assertFalse("enviado desde aquí", ApkInstall.isOffered(message("app.apk", local = true)))
        assertFalse("sin descargar", ApkInstall.isOffered(message("app.apk", locator = null)))
        assertFalse(ApkInstall.isOffered(message("foto.jpg", mime = apk)))
        assertEquals(row, ApkInstall.locatorOf(message("app.apk"), null))
        assertNull(ApkInstall.locatorOf(message("app.apk", locator = "content://otra/cosa"), null))
    }

    @Test
    fun aRequestExpires() {
        val at = 1_000_000L
        assertTrue(ApkInstall.canResume(at, at))
        assertTrue(ApkInstall.canResume(at, at + ApkInstall.RESUME_TTL_MS))
        assertFalse(ApkInstall.canResume(at, at + ApkInstall.RESUME_TTL_MS + 1))
        assertFalse("reloj atrasado", ApkInstall.canResume(at, at - 1))
        assertFalse("sin fecha", ApkInstall.canResume(0, at))
    }

    @Test
    fun eachAndroidGetsOnlyWhatItKnows() {
        for (sdk in listOf(29, 30)) {
            assertEquals(PendingIntent.FLAG_UPDATE_CURRENT, ApkInstall.resultFlags(sdk))
            assertFalse(ApkInstall.canRequireConfirmation(sdk))
        }
        for (sdk in listOf(31, 34, 36)) {
            assertTrue(ApkInstall.resultFlags(sdk) and PendingIntent.FLAG_MUTABLE != 0)
            assertTrue(ApkInstall.resultFlags(sdk) and PendingIntent.FLAG_IMMUTABLE == 0)
            assertTrue(ApkInstall.canRequireConfirmation(sdk))
        }
        assertFalse(ApkInstall.canReadByPath(29))
        assertTrue(ApkInstall.canReadByPath(30))
    }

    private fun failure(status: Int, detail: String? = null, reason: Int? = null) =
        (ApkInstall.outcome(status, detail, reason) as InstallOutcome.Failed).message

    @Test
    fun everyResultIsExplained() {
        assertEquals(InstallOutcome.Installed, ApkInstall.outcome(PackageInstaller.STATUS_SUCCESS, null, null))
        assertEquals(
            InstallOutcome.NeedsPerson,
            ApkInstall.outcome(PackageInstaller.STATUS_PENDING_USER_ACTION, null, null)
        )
        val messages = listOf(
            failure(PackageInstaller.STATUS_FAILURE),
            failure(PackageInstaller.STATUS_FAILURE_BLOCKED),
            failure(PackageInstaller.STATUS_FAILURE_INVALID),
            failure(PackageInstaller.STATUS_FAILURE_INVALID, "INSTALL_FAILED_VERSION_DOWNGRADE: Downgrade detected"),
            failure(PackageInstaller.STATUS_FAILURE_CONFLICT),
            failure(PackageInstaller.STATUS_FAILURE_STORAGE),
            failure(PackageInstaller.STATUS_FAILURE_INCOMPATIBLE),
            failure(PackageInstaller.STATUS_FAILURE_TIMEOUT)
        )
        assertEquals("cada uno con su texto", messages.size, messages.toSet().size)
        assertTrue("Bloqueador automático" in failure(PackageInstaller.STATUS_FAILURE_BLOCKED))
        assertTrue("algo raro" in failure(99, "algo raro"))
    }

    @Test
    fun onlyThePersonCancelsInSilence() {
        val aborted = PackageInstaller.STATUS_FAILURE_ABORTED
        assertEquals(InstallOutcome.Cancelled, ApkInstall.outcome(aborted, null, null))
        assertEquals(
            InstallOutcome.Cancelled,
            ApkInstall.outcome(aborted, "INSTALL_FAILED_ABORTED: User rejected permissions", null)
        )
        val told = listOf(0, 1, 2).map { failure(aborted, "INSTALL_FAILED_ABORTED", it) } +
            failure(aborted, "INSTALL_FAILED_VERIFICATION_FAILURE")
        assertEquals(4, told.toSet().size)
    }

    @Test
    fun warnsBeforeCuttingTransfers() {
        val own = "com.transferencialocal.prueba"
        assertNotNull(ApkInstall.transferWarning(own, own, 0))
        assertTrue("transferencias" in ApkInstall.transferWarning(own, own, 1).orEmpty())
        assertNull("la app firmada es otra", ApkInstall.transferWarning("com.transferencialocal", own, 1))
        assertNotNull("no se sabe cuál es", ApkInstall.transferWarning(null, own, 1))
        assertNull(ApkInstall.transferWarning(null, own, 0))
    }
}
