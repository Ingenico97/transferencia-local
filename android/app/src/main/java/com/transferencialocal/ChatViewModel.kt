package com.transferencialocal

import android.app.Application
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.provider.OpenableColumns
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.getAndUpdate
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.DiscoveredPairingHostDto
import uniffi.core_ffi.FfiException
import uniffi.core_ffi.LocalChatNode
import uniffi.core_ffi.LocalInfoDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.NodeConfig
import uniffi.core_ffi.PairingPayloadDto
import uniffi.core_ffi.PeerDto
import uniffi.core_ffi.UiEventListener
import java.io.File
import java.util.concurrent.ConcurrentHashMap

data class PendingSasConfirmation(
    val sessionId: String,
    val peerName: String,
    val sasCode: String,
    val previouslyRevoked: Boolean
)

data class ChatUiState(
    val isInitialized: Boolean = false,
    val isRunning: Boolean = false,
    val localInfo: LocalInfoDto? = null,
    val messages: List<MessageDto> = emptyList(),
    /** Why the last download attempt of each file (by BLAKE3) failed, until it advances again. */
    val downloadErrors: Map<String, String> = emptyMap(),
    val peers: List<PeerDto> = emptyList(),
    val discoveredPairingHosts: List<DiscoveredPairingHostDto> = emptyList(),
    val activePairingPayload: PairingPayloadDto? = null,
    val pendingSasConfirmation: PendingSasConfirmation? = null,
    val activeTransferCount: Int = 0,
    val bannerWarning: String? = null,
    val errorMessage: String? = null,
    val pairingStatusMessage: String? = null,
    val isSendingAttachment: Boolean = false,
    val hasMoreHistory: Boolean = true,
    val isLoadingHistory: Boolean = false,
    /** Loading older messages failed; wait for the person before trying again. */
    val historyFailed: Boolean = false,
    /** Sent by another app and not confirmed yet. */
    val incomingShare: IncomingShare? = null,
    /** Text shared by another app, for the message field. */
    val sharedText: String? = null
) {
    val keepScreenOn: Boolean
        get() = activeTransferCount > 0
}

class ChatViewModel(application: Application) : AndroidViewModel(application), DefaultLifecycleObserver {

    companion object {
        private const val BACKGROUND_GRACE_MS = 20_000L
        private const val PAGE_SIZE = 50u
        /** The largest page the storage gives; used while a search goes through the history. */
        private const val SEARCH_PAGE_SIZE = 200u
    }

    private val appContext: Context = application.applicationContext
    val appearance = AppearanceStore(appContext)
    val images = ImageLoader(appContext.contentResolver)
    private val parsedMessages = ConcurrentHashMap<String, ParsedMessage>()
    private val _uiState = MutableStateFlow(ChatUiState())
    val uiState: StateFlow<ChatUiState> = _uiState.asStateFlow()

    @Volatile
    private var node: LocalChatNode? = null

    @Volatile
    private var processStarted: Boolean = false

    private val engineMutex = Mutex()
    private var graceStopJob: Job? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var lifecycleRegistered = false

    private val eventListener = object : UiEventListener {
        override fun onMessageAdded(msg: MessageDto) {
            _uiState.update { state ->
                val existingIdx = state.messages.indexOfFirst { it.msgId == msg.msgId }
                val updated = if (existingIdx >= 0) {
                    state.messages.toMutableList().apply { this[existingIdx] = msg }
                } else {
                    (state.messages + msg).sortedBy { it.msgId }
                }
                state.copy(messages = updated)
            }
        }

        override fun onBlobProgress(blake3Hex: String, receivedBytes: ULong, totalBytes: ULong) {
            _uiState.update { state ->
                val updated = state.messages.map { msg ->
                    if (msg.blake3Hex == blake3Hex) {
                        msg.copy(blobState = BlobStateDto.Partial(receivedBytes, totalBytes))
                    } else {
                        msg
                    }
                }
                state.copy(
                    messages = updated,
                    downloadErrors = state.downloadErrors - blake3Hex
                )
            }
        }

        override fun onBlobStateChanged(
            blake3Hex: String,
            state: BlobStateDto,
            localLocator: String?
        ) {
            _uiState.update { current ->
                val updated = current.messages.map { msg ->
                    if (msg.blake3Hex == blake3Hex) {
                        msg.copy(
                            blobState = state,
                            localLocator = localLocator ?: msg.localLocator
                        )
                    } else {
                        msg
                    }
                }
                current.copy(
                    messages = updated,
                    downloadErrors = current.downloadErrors - blake3Hex
                )
            }
        }

        override fun onBlobDownloadFailed(blake3Hex: String, message: String) {
            _uiState.update {
                it.copy(downloadErrors = it.downloadErrors + (blake3Hex to message))
            }
        }

        override fun onPeerStatusChanged(deviceIdHex: String, online: Boolean) {
            _uiState.update { state ->
                val updatedPeers = state.peers.map { peer ->
                    if (peer.deviceIdHex == deviceIdHex) peer.copy(online = online) else peer
                }
                state.copy(peers = updatedPeers)
            }
            refreshPeers()
        }

        override fun onPairingConfirmationNeeded(
            sessionId: String,
            peerName: String,
            sasCode: String,
            previouslyRevoked: Boolean
        ) {
            _uiState.update { state ->
                state.copy(
                    pendingSasConfirmation = PendingSasConfirmation(
                        sessionId = sessionId,
                        peerName = peerName,
                        sasCode = sasCode,
                        previouslyRevoked = previouslyRevoked
                    ),
                    pairingStatusMessage = null
                )
            }
        }

        override fun onPairingFinished(
            sessionId: String,
            success: Boolean,
            reason: String?,
            windowClosed: Boolean
        ) {
            _uiState.update { state ->
                val clearSas = state.pendingSasConfirmation?.sessionId == sessionId
                val clearPayload = state.activePairingPayload?.sessionId == sessionId && windowClosed
                val statusText = if (success) {
                    "Emparejamiento completado correctamente."
                } else {
                    reason ?: "Emparejamiento cancelado o fallido."
                }
                state.copy(
                    pendingSasConfirmation = if (clearSas) null else state.pendingSasConfirmation,
                    activePairingPayload = if (clearPayload) null else state.activePairingPayload,
                    pairingStatusMessage = statusText
                )
            }
            refreshPeers()
        }

        override fun onActiveTransferCountChanged(count: UInt) {
            _uiState.update { it.copy(activeTransferCount = count.toInt()) }
        }

        override fun onWarning(message: String) {
            _uiState.update { it.copy(bannerWarning = message) }
        }
    }

    init {
        initMulticastLock()
        val processLifecycle = ProcessLifecycleOwner.get().lifecycle
        processStarted = processLifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        processLifecycle.addObserver(this)
        lifecycleRegistered = true
        initializeNode()
    }

    private fun initMulticastLock() {
        runCatching {
            val wifiManager = appContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            multicastLock = wifiManager?.createMulticastLock("TransferenciaLocalMdns")?.apply {
                setReferenceCounted(false)
            }
        }
    }

    private fun acquireMulticastLock() {
        runCatching {
            val lock = multicastLock
            if (lock != null && !lock.isHeld) {
                lock.acquire()
            }
        }
    }

    private fun releaseMulticastLock() {
        runCatching {
            val lock = multicastLock
            if (lock != null && lock.isHeld) {
                lock.release()
            }
        }
    }

    private fun initializeNode() {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                // Staging MUST live in filesDir/staging (never cacheDir) so Android does not evict .part files.
                val dataDir = appContext.filesDir
                val stagingDir = File(dataDir, "staging").apply { mkdirs() }
                val defaultName = buildDefaultDisplayName()

                val config = NodeConfig(
                    dataDir = dataDir.absolutePath,
                    stagingDir = stagingDir.absolutePath,
                    displayName = defaultName,
                    syncPort = null,
                    advertiseIp = null
                )

                val blobSink = MediaStoreBlobSink(appContext)
                val created = LocalChatNode(config, blobSink, eventListener)
                node = created

                val messages = created.listMessages(beforeMsgId = null, limit = PAGE_SIZE)
                val peers = created.listPeers()
                val info = created.localInfo()

                _uiState.update {
                    it.copy(
                        isInitialized = true,
                        localInfo = info,
                        messages = messages,
                        peers = peers,
                        hasMoreHistory = messages.size >= PAGE_SIZE.toInt(),
                        errorMessage = null
                    )
                }

                // Start immediately if the process is currently in foreground.
                if (processStarted) {
                    engineMutex.withLock {
                        if (processStarted) {
                            startEngineInternal(created)
                        }
                    }
                }
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(
                        isInitialized = false,
                        errorMessage = formatError("No se pudo iniciar la base de datos o el motor", t)
                    )
                }
            }
        }
    }

    override fun onStart(owner: LifecycleOwner) {
        processStarted = true
        graceStopJob?.cancel()
        graceStopJob = null

        viewModelScope.launch(Dispatchers.IO) {
            engineMutex.withLock {
                if (!processStarted) return@withLock
                val activeNode = node ?: return@withLock
                startEngineInternal(activeNode)
            }
        }
    }

    override fun onStop(owner: LifecycleOwner) {
        processStarted = false
        graceStopJob?.cancel()
        graceStopJob = viewModelScope.launch {
            // 20-second grace period preserves active transfers across OpenDocument picker & rotation.
            delay(BACKGROUND_GRACE_MS)
            withContext(Dispatchers.IO) {
                engineMutex.withLock {
                    if (processStarted) return@withLock
                    val activeNode = node ?: return@withLock
                    runCatching { activeNode.stop() }
                    releaseMulticastLock()
                    _uiState.update {
                        it.copy(
                            isRunning = false,
                            activePairingPayload = null,
                            pendingSasConfirmation = null,
                            localInfo = runCatching { activeNode.localInfo() }.getOrNull() ?: it.localInfo
                        )
                    }
                }
            }
        }
    }

    private fun startEngineInternal(activeNode: LocalChatNode) {
        acquireMulticastLock()
        try {
            activeNode.start()
            val info = activeNode.localInfo()
            val peers = activeNode.listPeers()
            _uiState.update {
                it.copy(
                    isRunning = true,
                    localInfo = info,
                    peers = peers
                )
            }
        } catch (t: Throwable) {
            releaseMulticastLock()
            _uiState.update {
                it.copy(
                    isRunning = false,
                    errorMessage = formatError("No se pudo iniciar la sincronización LAN", t)
                )
            }
        }
    }

    fun sendText(rawText: String) {
        val trimmed = rawText.trim()
        if (trimmed.isEmpty()) return

        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                val dto = activeNode.sendText(trimmed)
                eventListener.onMessageAdded(dto)
            } catch (t: Throwable) {
                _uiState.update { it.copy(errorMessage = formatError("No se pudo enviar el mensaje", t)) }
            }
        }
    }

    fun sendAttachment(uri: Uri, persistableGrantSucceeded: Boolean) {
        if (!persistableGrantSucceeded) {
            _uiState.update {
                it.copy(
                    bannerWarning = "El proveedor del archivo no permitió permiso persistente; " +
                        "si reinicias la app, otros dispositivos no podrán descargarlo."
                )
            }
        }

        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            _uiState.update { it.copy(isSendingAttachment = true) }
            try {
                val originalName = resolveDisplayName(uri)
                val mimeType = runCatching { appContext.contentResolver.getType(uri) }.getOrNull()
                val dto = activeNode.sendAttachment(
                    sourceLocator = uri.toString(),
                    originalName = originalName,
                    mimeType = mimeType,
                    caption = null
                )
                eventListener.onMessageAdded(dto)
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(errorMessage = formatError("No se pudo enviar el archivo", t))
                }
            } finally {
                _uiState.update { it.copy(isSendingAttachment = false) }
            }
        }
    }

    /** Text of a message with its formats, computed once: messages never change. */
    fun parsed(msg: MessageDto): ParsedMessage =
        parsedMessages.getOrPut(msg.msgId) { ParsedMessage(msg) }

    /** Loads a page of older messages, or all of them if [all] (a search covers everything). */
    fun loadOlderMessages(all: Boolean = false) {
        val before = _uiState.getAndUpdate { it.copy(isLoadingHistory = true, historyFailed = false) }
        if (before.isLoadingHistory) return
        val pageSize = if (all) SEARCH_PAGE_SIZE else PAGE_SIZE
        viewModelScope.launch(Dispatchers.IO) {
            try {
                do {
                    val activeNode = node ?: break
                    val oldestId = _uiState.value.messages.firstOrNull()?.msgId ?: break
                    val older = activeNode.listMessages(beforeMsgId = oldestId, limit = pageSize)
                    val more = older.size >= pageSize.toInt()
                    _uiState.update { state ->
                        val existingIds = state.messages.mapTo(HashSet()) { it.msgId }
                        val uniqueOlder = older.filterNot { it.msgId in existingIds }
                        state.copy(messages = uniqueOlder + state.messages, hasMoreHistory = more)
                    }
                } while (all && more && isActive)
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(
                        historyFailed = true,
                        errorMessage = formatError("No se pudieron cargar mensajes anteriores", t)
                    )
                }
            } finally {
                _uiState.update { it.copy(isLoadingHistory = false) }
            }
        }
    }

    fun receiveShare(intent: Intent) {
        viewModelScope.launch(Dispatchers.IO) {
            val share = IncomingShares.read(appContext, intent, ::resolveDisplayName) ?: return@launch
            _uiState.update {
                // Files need a confirmation; text only goes to the message field, still unsent.
                if (share.files.isEmpty()) it.copy(sharedText = share.text) else it.copy(incomingShare = share)
            }
        }
    }

    fun discardShare() {
        _uiState.update { it.copy(incomingShare = null) }
    }

    fun consumeSharedText() {
        _uiState.update { it.copy(sharedText = null) }
    }

    fun confirmShare() {
        val share = _uiState.getAndUpdate { it.copy(incomingShare = null) }.incomingShare ?: return
        if (share.text != null) _uiState.update { it.copy(sharedText = share.text) }
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            _uiState.update { it.copy(isSendingAttachment = true) }
            val problems = mutableListOf<String>()
            try {
                for (file in share.files) {
                    try {
                        val copy = IncomingShares.copyToDownloads(appContext, file)
                        val dto = activeNode.sendAttachment(
                            sourceLocator = copy.toString(),
                            originalName = file.name,
                            mimeType = runCatching { appContext.contentResolver.getType(copy) }.getOrNull(),
                            caption = null
                        )
                        eventListener.onMessageAdded(dto)
                    } catch (t: Throwable) {
                        problems += formatError("«${file.name}»", t)
                    }
                }
            } finally {
                _uiState.update {
                    it.copy(
                        isSendingAttachment = false,
                        errorMessage = if (problems.isEmpty()) {
                            it.errorMessage
                        } else {
                            "No se pudo enviar " + problems.joinToString("; ")
                        }
                    )
                }
            }
        }
    }

    fun retryBlobDownload(blake3Hex: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            _uiState.update { it.copy(downloadErrors = it.downloadErrors - blake3Hex) }
            try {
                activeNode.retryBlobDownload(blake3Hex)
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(errorMessage = formatError("No se pudo reintentar la descarga", t))
                }
            }
        }
    }

    fun startPairing() {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                val payload = activeNode.startPairing()
                _uiState.update {
                    it.copy(
                        activePairingPayload = payload,
                        pairingStatusMessage = null
                    )
                }
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(errorMessage = formatError("No se pudo iniciar el emparejamiento", t))
                }
            }
        }
    }

    fun cancelPairing() {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            runCatching { activeNode.cancelPairing() }
            _uiState.update {
                it.copy(
                    activePairingPayload = null,
                    pendingSasConfirmation = null
                )
            }
        }
    }

    fun confirmPairing(sessionId: String, accept: Boolean) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                activeNode.confirmPairing(sessionId, accept)
                _uiState.update { state ->
                    if (state.pendingSasConfirmation?.sessionId == sessionId) {
                        state.copy(
                            pendingSasConfirmation = null,
                            pairingStatusMessage = if (accept) {
                                "Esperando confirmación del otro dispositivo..."
                            } else {
                                "Emparejamiento rechazado."
                            }
                        )
                    } else {
                        state
                    }
                }
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(
                        pendingSasConfirmation = null,
                        errorMessage = formatError("Error confirmando emparejamiento", t)
                    )
                }
            }
        }
    }

    fun pairWithQr(qrUri: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                activeNode.pairWithQr(qrUri.trim())
                _uiState.update {
                    it.copy(pairingStatusMessage = "Conectando con el anfitrión por QR...")
                }
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(errorMessage = formatError("Código QR inválido o inaccesible", t))
                }
            }
        }
    }

    fun pairWithManual(addr: String, manualCode: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                activeNode.pairWithManual(addr.trim(), manualCode.trim())
                _uiState.update {
                    it.copy(pairingStatusMessage = "Conectando con ${addr.trim()}...")
                }
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(errorMessage = formatError("No se pudo iniciar emparejamiento manual", t))
                }
            }
        }
    }

    fun refreshPairingHosts() {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            val hosts = runCatching { activeNode.listPairingHosts() }.getOrDefault(emptyList())
            _uiState.update { it.copy(discoveredPairingHosts = hosts) }
        }
    }

    fun refreshPeers() {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            val peers = runCatching { activeNode.listPeers() }.getOrNull() ?: return@launch
            _uiState.update { it.copy(peers = peers) }
        }
    }

    fun revokePeer(deviceIdHex: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                activeNode.revokePeer(deviceIdHex)
                val updatedPeers = activeNode.listPeers()
                _uiState.update {
                    it.copy(
                        peers = updatedPeers,
                        pairingStatusMessage = "Dispositivo revocado en este equipo. Si lo perdiste, " +
                            "revócalo también en tus otros equipos."
                    )
                }
            } catch (t: Throwable) {
                _uiState.update {
                    it.copy(errorMessage = formatError("No se pudo revocar el dispositivo", t))
                }
            }
        }
    }

    fun reportWarning(message: String) {
        _uiState.update { it.copy(bannerWarning = message) }
    }

    fun dismissWarning() {
        _uiState.update { it.copy(bannerWarning = null) }
    }

    fun dismissError() {
        _uiState.update { it.copy(errorMessage = null) }
    }

    fun clearPairingStatus() {
        _uiState.update { it.copy(pairingStatusMessage = null) }
    }

    private fun resolveDisplayName(uri: Uri): String {
        val queried = runCatching {
            appContext.contentResolver.query(
                uri,
                arrayOf(OpenableColumns.DISPLAY_NAME),
                null,
                null,
                null
            )?.use { cursor ->
                val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0 && cursor.moveToFirst()) cursor.getString(idx) else null
            }
        }.getOrNull()
        if (!queried.isNullOrBlank()) {
            return queried
        }
        return uri.lastPathSegment?.substringAfterLast('/')?.takeIf { it.isNotBlank() } ?: "archivo"
    }

    private fun buildDefaultDisplayName(): String {
        val manufacturer = Build.MANUFACTURER?.trim().orEmpty()
        val model = Build.MODEL?.trim().orEmpty()
        return when {
            model.isEmpty() -> "Android"
            manufacturer.isNotEmpty() && model.startsWith(manufacturer, ignoreCase = true) -> model
            manufacturer.isNotEmpty() -> "$manufacturer $model"
            else -> model
        }
    }

    private fun formatError(prefix: String, err: Throwable): String {
        val detail = when (err) {
            is FfiException.InvalidInput -> err.v1
            is FfiException.Storage -> err.v1
            is FfiException.Network -> err.v1
            is FfiException.Pairing -> err.v1
            is FfiException.LimitExceeded -> err.v1
            else -> err.message ?: err.javaClass.simpleName
        }
        return "$prefix: $detail"
    }

    override fun onCleared() {
        if (lifecycleRegistered) {
            ProcessLifecycleOwner.get().lifecycle.removeObserver(this)
            lifecycleRegistered = false
        }
        graceStopJob?.cancel()
        graceStopJob = null
        releaseMulticastLock()

        val activeNode = node
        node = null
        if (activeNode != null) {
            // Release UDP/mDNS and close Rust handle off the main thread.
            CoroutineScope(SupervisorJob() + Dispatchers.IO).launch {
                runCatching { activeNode.stop() }
                runCatching { activeNode.close() }
            }
        }
        super.onCleared()
    }
}
