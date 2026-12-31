package com.transferencialocal

import android.graphics.drawable.ColorDrawable
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.ui.graphics.toArgb
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ComponentName
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import android.Manifest
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import com.transferencialocal.ui.RenameDialog
import com.transferencialocal.ui.copyImage
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import com.transferencialocal.ui.ChatActions
import com.transferencialocal.ui.ChatScreen
import com.transferencialocal.ui.InstallDialog
import com.transferencialocal.ui.PairingScreen
import com.transferencialocal.ui.theme.AppTheme
import com.transferencialocal.ui.theme.opaque

private enum class ActiveScreen {
    CHAT,
    PAIRING
}

class MainActivity : ComponentActivity() {

    private val viewModel: ChatViewModel get() = (application as TransferApp).chat
    private val installer: ApkInstaller get() = (application as TransferApp).installer

    companion object {
        const val ACTION_INSTALL = "com.transferencialocal.INSTALAR"
        const val EXTRA_MESSAGE = "mensaje"
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val firstStart = savedInstanceState == null
        val reopened = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        // Coming back to the app must not offer the same shared files again.
        if (firstStart && !reopened) receive(intent)
        val versionName = runCatching { packageManager.getPackageInfo(packageName, 0).versionName }
            .getOrNull().orEmpty()

        setContent {
            val appearance by viewModel.appearance.state.collectAsState()
            val dark = appearance.isDark(isSystemInDarkTheme())
            val seed = appearance.seed(dark)
            LaunchedEffect(seed, dark) {
                val bars = if (dark) {
                    SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
                } else {
                    SystemBarStyle.light(android.graphics.Color.TRANSPARENT, android.graphics.Color.TRANSPARENT)
                }
                enableEdgeToEdge(statusBarStyle = bars, navigationBarStyle = bars)
                window.setBackgroundDrawable(ColorDrawable(opaque(seed.bg).toArgb()))
            }
            AppTheme(seed, dark) {
                Surface(color = MaterialTheme.colorScheme.background) {
                    val uiState by viewModel.uiState.collectAsState()
                    var currentScreen by rememberSaveable { mutableStateOf(ActiveScreen.CHAT) }
                    /** Device being named; empty is this one. */
                    var renaming by rememberSaveable { mutableStateOf<String?>(null) }

                    // Asked once, when there is someone to receive from.
                    val askNotifications = rememberLauncherForActivityResult(
                        ActivityResultContracts.RequestPermission()
                    ) {}
                    val wantsNotices = uiState.keepConnected &&
                        (uiState.peers.isNotEmpty() || uiState.relay?.linked == true)
                    LaunchedEffect(wantsNotices) {
                        val prefs = getSharedPreferences("conexion", MODE_PRIVATE)
                        if (wantsNotices && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                            !Notifier.canShow(this@MainActivity) && !prefs.getBoolean("permiso_pedido", false)
                        ) {
                            prefs.edit().putBoolean("permiso_pedido", true).apply()
                            askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
                        }
                    }
                    renaming?.let { device ->
                        RenameDialog(
                            own = device.isEmpty(),
                            initial = if (device.isEmpty()) {
                                uiState.localInfo?.displayName.orEmpty()
                            } else {
                                uiState.meta?.nicknames?.get(device).orEmpty()
                            },
                            announced = uiState.peers.firstOrNull { it.deviceIdHex == device }?.deviceName.orEmpty(),
                            onSave = {
                                renaming = null
                                viewModel.rename(device.ifEmpty { null }, it)
                            },
                            onDismiss = { renaming = null }
                        )
                    }

                    val actions = remember {
                        ChatActions(
                            sendText = viewModel::sendText,
                            sendAttachments = viewModel::sendAttachments,
                            loadOlder = viewModel::loadOlderMessages,
                            openFile = ::openReceivedFile,
                            installApk = viewModel::askInstall,
                            retryDownload = viewModel::retryBlobDownload,
                            openUrl = ::openValidatedUrl,
                            openDevices = { currentScreen = ActiveScreen.PAIRING },
                            dismissWarning = viewModel::dismissWarning,
                            dismissError = viewModel::dismissError,
                            setAppearance = viewModel.appearance::set,
                            sendClipboard = viewModel::sendClipboard,
                            select = viewModel::updateSelection,
                            askDelete = viewModel::askDelete,
                            confirmDelete = viewModel::confirmDelete,
                            share = ::share,
                            warn = { Toast.makeText(this@MainActivity, it, Toast.LENGTH_LONG).show() },
                            forgetDeletion = viewModel::forgetDeletion,
                            forgetDeletions = viewModel::forgetDeletions,
                            cancelTransfer = viewModel::cancelTransfer,
                            resend = viewModel::resend,
                            copyImage = { locator, name -> copyImage(this@MainActivity, locator, name) },
                            rename = { renaming = it },
                            setKeepConnected = viewModel::setKeepConnected,
                            linkRelay = viewModel::linkRelay,
                            unlinkRelay = viewModel::unlinkRelay
                        )
                    }

                    val installStep by installer.step.collectAsState()
                    LaunchedEffect(Unit) {
                        // Android only lets the visible screen open its confirmation.
                        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                            installer.step.collect {
                                val question = installer.takeQuestion() ?: return@collect
                                runCatching { startActivity(question) }.onFailure { installer.questionFailed() }
                            }
                        }
                    }
                    installStep?.let { step ->
                        InstallDialog(
                            step = step,
                            ownPackage = packageName,
                            activeTransfers = uiState.activeTransferCount,
                            onInstall = installer::install,
                            onOpenSettings = ::openInstallSettings,
                            onClose = installer::close
                        )
                    }

                    // Keep the screen awake ONLY while at least one file transfer is active.
                    LaunchedEffect(uiState.keepScreenOn) {
                        if (uiState.keepScreenOn) {
                            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                        } else {
                            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                        }
                    }

                    // Global mutual 6-digit SAS dialog so confirmation is never missed on either screen.
                    val pendingSas = uiState.pendingSasConfirmation
                    if (pendingSas != null) {
                        AlertDialog(
                            onDismissRequest = { viewModel.confirmPairing(pendingSas.sessionId, false) },
                            // An accidental tap outside must not reject the pairing.
                            properties = DialogProperties(dismissOnClickOutside = false),
                            title = { Text("Confirmar código de verificación") },
                            text = {
                                Column(
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .verticalScroll(rememberScrollState())
                                ) {
                                    Text(
                                        text = "Dispositivo: ${pendingSas.peerName}",
                                        style = MaterialTheme.typography.titleSmall
                                    )
                                    Text(
                                        text = "Confirma que ambos dispositivos muestran exactamente el mismo código:",
                                        style = MaterialTheme.typography.bodyMedium
                                    )
                                    Text(
                                        text = pendingSas.sasCode,
                                        style = MaterialTheme.typography.headlineLarge,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = FontWeight.Bold
                                    )
                                    Text(
                                        text = "Al aceptar, ambos equipos compartirán TODO el historial del chat, " +
                                            "incluidos los mensajes y archivos anteriores y los de tus otros equipos. " +
                                            "Acepta solo si el otro equipo es tuyo o de alguien de total confianza.",
                                        style = MaterialTheme.typography.bodySmall
                                    )
                                    if (pendingSas.previouslyRevoked) {
                                        Text(
                                            text = "Antes revocaste este equipo. Si aceptas, volverá a ser de confianza.",
                                            style = MaterialTheme.typography.bodySmall,
                                            color = MaterialTheme.colorScheme.error
                                        )
                                    }
                                }
                            },
                            confirmButton = {
                                Button(onClick = { viewModel.confirmPairing(pendingSas.sessionId, true) }) {
                                    Text("Coincide, emparejar")
                                }
                            },
                            dismissButton = {
                                OutlinedButton(onClick = { viewModel.confirmPairing(pendingSas.sessionId, false) }) {
                                    Text("Rechazar")
                                }
                            }
                        )
                    }

                    when (currentScreen) {
                        ActiveScreen.CHAT -> {
                            ChatScreen(
                                uiState = uiState,
                                appearance = appearance,
                                dark = dark,
                                versionName = versionName,
                                images = viewModel.images,
                                parsed = viewModel::parsed,
                                actions = actions
                            )
                        }

                        ActiveScreen.PAIRING -> {
                            BackHandler {
                                currentScreen = ActiveScreen.CHAT
                            }
                            PairingScreen(
                                uiState = uiState,
                                onBack = { currentScreen = ActiveScreen.CHAT },
                                onStartPairing = viewModel::startPairing,
                                onCancelPairing = viewModel::cancelPairing,
                                onPairWithQr = viewModel::pairWithQr,
                                onPairWithManual = viewModel::pairWithManual,
                                onRefreshPairingHosts = viewModel::refreshPairingHosts,
                                onRevokePeer = viewModel::revokePeer,
                                onRenamePeer = { renaming = it },
                                onDismissError = viewModel::dismissError,
                                onClearPairingStatus = viewModel::clearPairingStatus
                            )
                        }
                    }
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        receive(intent)
    }

    override fun onResume() {
        super.onResume()
        // Back from the settings of Android, maybe after it closed the app.
        installer.takeRemembered()?.let(viewModel::askInstall)
    }

    private fun receive(intent: Intent) {
        if (intent.action == ACTION_INSTALL) {
            val msgId = intent.getStringExtra(EXTRA_MESSAGE)
            // Used up: turning the screen or coming back must not ask again.
            setIntent(Intent(this, MainActivity::class.java))
            if (msgId != null) viewModel.askInstall(msgId)
        } else {
            viewModel.receiveShare(intent)
        }
    }

    private fun openInstallSettings() {
        installer.rememberRequest()
        try {
            startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.fromParts("package", packageName, null)))
        } catch (_: Exception) {
            installer.takeRemembered()
            Toast.makeText(this, "Busca «Instalar apps desconocidas» en los Ajustes de Android.", Toast.LENGTH_LONG).show()
        }
    }

    private fun openValidatedUrl(rawUrl: String) {
        val validUrl = UrlValidation.validateHttpUrl(rawUrl)
        if (validUrl == null) {
            Toast.makeText(this, "Enlace bloqueado por esquema no permitido.", Toast.LENGTH_SHORT)
                .show()
            return
        }
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(validUrl)).apply {
            addCategory(Intent.CATEGORY_BROWSABLE)
        }
        try {
            startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(
                this,
                "No hay un navegador instalado para abrir este enlace.",
                Toast.LENGTH_SHORT
            ).show()
        } catch (_: Exception) {
            Toast.makeText(this, "No se pudo abrir el enlace.", Toast.LENGTH_SHORT).show()
        }
    }

    /** Offers other apps the chosen texts or files. */
    private fun share(plan: SharePlan) {
        lifecycleScope.launch {
            val intent = when (plan) {
                is SharePlan.Text -> Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, plan.text)
                is SharePlan.Files -> {
                    val uris = plan.locators.map(Uri::parse)
                    val readable = withContext(Dispatchers.IO) {
                        uris.all { uri ->
                            runCatching { contentResolver.openFileDescriptor(uri, "r")?.close() != null }.getOrDefault(false)
                        }
                    }
                    if (!readable) {
                        val text = "No se puede compartir: algún archivo se movió, se borró o ya no hay permiso para leerlo."
                        Toast.makeText(this@MainActivity, text, Toast.LENGTH_LONG).show()
                        return@launch
                    }
                    shareFiles(uris, plan.mimeType)
                }
            }
            val chooser = Intent.createChooser(intent, null)
                // Not back to this same chat.
                .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(ComponentName(this@MainActivity, MainActivity::class.java)))
            try {
                startActivity(chooser)
            } catch (_: Exception) {
                Toast.makeText(this@MainActivity, "No se pudo compartir.", Toast.LENGTH_SHORT).show()
            }
        }
    }

    private fun shareFiles(uris: List<Uri>, mimeType: String): Intent {
        val intent = if (uris.size == 1) {
            Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris.first())
        } else {
            Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
        }
        // The permission to read covers what goes in the clip.
        intent.clipData = ClipData.newRawUri(null, uris.first()).apply {
            uris.drop(1).forEach { addItem(ClipData.Item(it)) }
        }
        return intent.setType(mimeType).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }

    private fun openReceivedFile(localLocator: String, fileName: String, mimeType: String?) {
        // Apps are installed with [ApkInstaller], never handed over like a document.
        if (MediaStoreHelpers.isApk(fileName, mimeType)) return
        val uri = runCatching { Uri.parse(localLocator) }.getOrNull()
        if (uri == null || uri.scheme != "content") {
            Toast.makeText(this, "Ubicación de archivo no válida.", Toast.LENGTH_SHORT).show()
            return
        }

        val safeMime = MediaStoreHelpers.mimeFor(fileName, mimeType)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, safeMime)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }

        try {
            startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(
                this,
                "No hay una aplicación instalada para abrir este tipo de archivo.",
                Toast.LENGTH_SHORT
            ).show()
        } catch (_: SecurityException) {
            Toast.makeText(
                this,
                "No se tiene permiso para abrir el archivo; puede haberse movido o borrado.",
                Toast.LENGTH_SHORT
            ).show()
        } catch (_: Exception) {
            Toast.makeText(this, "No se pudo abrir el archivo.", Toast.LENGTH_SHORT).show()
        }
    }
}
