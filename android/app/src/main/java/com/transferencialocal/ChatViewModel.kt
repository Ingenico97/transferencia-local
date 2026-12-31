package com.transferencialocal

import android.app.Application
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import android.widget.Toast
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
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.getAndUpdate
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.ChatMetaDto
import uniffi.core_ffi.DiscoveredPairingHostDto
import uniffi.core_ffi.FfiException
import uniffi.core_ffi.LocalChatNode
import uniffi.core_ffi.LocalInfoDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto
import uniffi.core_ffi.NodeConfig
import uniffi.core_ffi.PairingPayloadDto
import uniffi.core_ffi.PeerDto
import uniffi.core_ffi.RelayStatusDto
import uniffi.core_ffi.RelayViewDto
import uniffi.core_ffi.UiEventListener
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger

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
    val meta: ChatMetaDto? = null,
    /** (file, device) -> bytes sent and total, for what is going out now. */
    val uploads: Map<Pair<String, String>, Pair<ULong, ULong>> = emptyMap(),
    /** Files whose last upload stopped halfway. */
    val interrupted: Set<String> = emptySet(),
    val keepConnected: Boolean = true,
    val relay: RelayViewDto? = null,
    val selection: ChatSelection = ChatSelection(),
    /** The dialog open to delete, if any. */
    val deleting: DeleteForm? = null
) {
    /** The same state once those messages are gone, also from what was chosen. */
    fun without(gone: Set<String>) = copy(
        messages = messages.filterNot { it.msgId in gone },
        selection = selection.without(gone),
        deleting = deleting?.without(gone)
    )

    fun nameOf(deviceIdHex: String): String =
        meta?.nicknames?.get(deviceIdHex)
            ?: peers.firstOrNull { it.deviceIdHex == deviceIdHex }?.displayName
            ?: "Equipo sin nombre"

    val keepScreenOn: Boolean
        get() = activeTransferCount > 0
}

class ChatViewModel(application: Application) : AndroidViewModel(application), DefaultLifecycleObserver {

    companion object {
        private const val KEEP_CONNECTED = "segundo_plano"
        private const val TRANSFER_WAKE_MS = 10 * 60_000L
        private const val BACKGROUND_GRACE_MS = 20_000L
        private const val PAGE_SIZE = 50u
        /** Of each look at the relay: at most, and without anything arriving. */
        private const val RELAY_VISIT_MS = 90_000L
        private const val RELAY_QUIET_MS = 8_000L
        /** A receiver has ten seconds. */
        private const val RELAY_CHECK_MS = 8_000L
        /** The largest page the storage gives; used while a search goes through the history. */
        private const val SEARCH_PAGE_SIZE = 200u
    }

    private val appContext: Context = application.applicationContext
    val appearance = AppearanceStore(appContext)
    val images = ImageLoader(appContext.contentResolver)
    private val parsedMessages = ConcurrentHashMap<String, ParsedMessage>()
    private val connectionPrefs = appContext.getSharedPreferences("conexion", Context.MODE_PRIVATE)
    private val _uiState = MutableStateFlow(
        ChatUiState(keepConnected = connectionPrefs.getBoolean(KEEP_CONNECTED, true))
    )
    val uiState: StateFlow<ChatUiState> = _uiState.asStateFlow()

    @Volatile
    private var node: LocalChatNode? = null

    @Volatile
    private var processStarted: Boolean = false

    /** [ConnectionService] is alive, so the engine runs with the screen closed too. */
    @Volatile
    private var serviceRunning: Boolean = false

    /** Files announced but not downloaded yet, to tell about them once they are complete. */
    private val expectedFiles = ConcurrentHashMap<String, MessageDto>()
    private val wakeLock: PowerManager.WakeLock? =
        appContext.getSystemService(PowerManager::class.java)
            ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "TransferenciaLocal:envio")
            ?.apply { setReferenceCounted(false) }

    @Volatile
    private var awakeSince = 0L

    private val shouldRun: Boolean get() = processStarted || serviceRunning

    val isServiceRunning: Boolean get() = serviceRunning

    /** How many ask for the relay with neither the screen nor the service. */
    private val relayVisits = AtomicInteger(0)

    /** Last time that something from the relay was being saved. */
    @Volatile
    private var relayBusyAt = 0L

    @Volatile
    private var relayBusy = false
    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            node?.nudgeRelay()
        }
    }

    /** Many changes in a row are read once. */
    private val metaRequests = Channel<Unit>(Channel.CONFLATED)

    private val engineMutex = Mutex()
    private var graceStopJob: Job? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var lifecycleRegistered = false

    private val eventListener = object : UiEventListener {
        override fun onMessageAdded(msg: MessageDto) {
            announce(msg)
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
            stayAwakeWhileItAdvances()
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
            if (state is BlobStateDto.Available) {
                images.forget(blake3Hex)
                expectedFiles.remove(blake3Hex)?.let { notifyFile(it, localLocator) }
            }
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

        override fun onActiveTransferCountChanged(count: UInt) = setTransferCount(count)

        override fun onMessagesRemoved(msgIds: List<String>) {
            forgetMessages(msgIds.toSet())
        }

        override fun onEventsLost() {
            reload()
        }

        override fun onChatMetaChanged() {
            metaRequests.trySend(Unit)
        }

        override fun onUploadProgress(blake3Hex: String, deviceIdHex: String, sentBytes: ULong, totalBytes: ULong) {
            stayAwakeWhileItAdvances()
            _uiState.update {
                it.copy(
                    uploads = it.uploads + ((blake3Hex to deviceIdHex) to (sentBytes to totalBytes)),
                    interrupted = it.interrupted - blake3Hex
                )
            }
        }

        override fun onUploadEnded(blake3Hex: String, deviceIdHex: String, completed: Boolean) {
            _uiState.update {
                it.copy(
                    uploads = it.uploads - (blake3Hex to deviceIdHex),
                    interrupted = if (completed) it.interrupted else it.interrupted + blake3Hex
                )
            }
        }

        override fun onRelayChanged() {
            val view = node?.relayView() ?: return
            val before = _uiState.value.relay
            _uiState.update { it.copy(relay = view) }
            if (before?.linked != view.linked) viewModelScope.launch { keepServiceInStep() }
        }

        override fun onRelayBusy(busy: Boolean) {
            relayBusyAt = SystemClock.elapsedRealtime()
            relayBusy = busy
            if (busy) stayAwake() else if (_uiState.value.activeTransferCount == 0) releaseWakeLock()
        }

        override fun onWarning(message: String) {
            _uiState.update { it.copy(bannerWarning = message) }
        }
    }

    private fun setTransferCount(count: UInt) {
        _uiState.update { it.copy(activeTransferCount = count.toInt()) }
        if (count > 0u) stayAwake() else releaseWakeLock()
    }

    /** With the screen off the processor would sleep in the middle of a file. */
    private fun stayAwake() {
        awakeSince = SystemClock.elapsedRealtime()
        runCatching { wakeLock?.acquire(TRANSFER_WAKE_MS) }
    }

    /** A large file takes longer than what was asked for at the start. */
    private fun stayAwakeWhileItAdvances() {
        if (SystemClock.elapsedRealtime() - awakeSince > TRANSFER_WAKE_MS / 2) stayAwake()
    }

    private fun releaseWakeLock() {
        runCatching { if (wakeLock?.isHeld == true) wakeLock.release() }
    }

    private fun announce(msg: MessageDto) {
        if (msg.isLocal) return
        if (msg.kind == MessageKindDto.ATTACHMENT) {
            val hash = msg.blake3Hex ?: return
            if (msg.blobState is BlobStateDto.Available) notifyFile(msg, msg.localLocator) else expectedFiles[hash] = msg
        } else if (!processStarted) {
            val sender = _uiState.value.nameOf(msg.originDeviceHex)
            Notifier.showText(appContext, msg.msgId, Notifier.textNotice(sender, msg.text.orEmpty()))
        }
    }

    private fun notifyFile(msg: MessageDto, locator: String?) {
        if (processStarted || locator.isNullOrBlank()) return
        val name = msg.sanitizedName ?: msg.originalName ?: "Archivo"
        Notifier.showFile(appContext, msg.msgId, _uiState.value.nameOf(msg.originDeviceHex), name, locator, msg.mimeType)
    }

    private fun forgetMessages(gone: Set<String>) {
        expectedFiles.values.removeIf { it.msgId in gone }
        val hashes = _uiState.value.messages.filter { it.msgId in gone }.mapNotNullTo(HashSet()) { it.blake3Hex }
        _uiState.update { it.without(gone) }
        hashes -= _uiState.value.messages.mapNotNullTo(HashSet()) { it.blake3Hex }
        hashes.forEach(images::forget)
        for (id in gone) {
            parsedMessages.remove(id)
            Notifier.forget(appContext, id)
        }
    }

    /**
     * Reads again everything on screen. It runs in the thread of the events, so the ones that come
     * later are applied over what was just read.
     */
    private fun reload() {
        val activeNode = node ?: return
        try {
            val wanted = _uiState.value.messages.size
            var messages = emptyList<MessageDto>()
            var more: Boolean
            do {
                val page = activeNode.listMessages(messages.firstOrNull()?.msgId, SEARCH_PAGE_SIZE)
                more = page.size >= SEARCH_PAGE_SIZE.toInt()
                messages = page + messages
            } while (more && messages.size < wanted)
            val present = messages.mapTo(HashSet()) { it.msgId }
            val oldest = messages.firstOrNull()?.msgId
            // Anything older than what was read could not be checked, so it is not gone.
            val gone = _uiState.value.messages.map { it.msgId }
                .filterTo(HashSet()) { it !in present && (!more || oldest == null || it >= oldest) }
            forgetMessages(gone)
            _uiState.update { state ->
                val older = state.messages.filter { it.msgId !in present }
                state.copy(
                    messages = (older + messages).sortedBy { it.msgId },
                    hasMoreHistory = if (older.isEmpty()) more else state.hasMoreHistory,
                    uploads = emptyMap(),
                    interrupted = emptySet(),
                    downloadErrors = emptyMap()
                )
            }
            setTransferCount(activeNode.activeTransfers())
        } catch (t: Throwable) {
            _uiState.update { it.copy(errorMessage = formatError("No se pudo actualizar el chat", t)) }
        }
        refreshPeers()
        metaRequests.trySend(Unit)
    }

    private fun refreshMeta() {
        val meta = runCatching { node?.chatMeta() }.getOrNull() ?: return
        val renamed = meta.nicknames != _uiState.value.meta?.nicknames
        _uiState.update { it.copy(meta = meta, interrupted = it.interrupted - meta.receipts.keys) }
        if (renamed) refreshPeers()
    }

    init {
        initMulticastLock()
        val processLifecycle = ProcessLifecycleOwner.get().lifecycle
        processStarted = processLifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        processLifecycle.addObserver(this)
        lifecycleRegistered = true
        viewModelScope.launch(Dispatchers.IO) { for (request in metaRequests) refreshMeta() }
        runCatching { appContext.getSystemService(ConnectivityManager::class.java)?.registerDefaultNetworkCallback(network) }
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
                val created = LocalChatNode(config, blobSink, eventListener, RelayKeystore(appContext))
                node = created
                followRelay()

                val messages = created.listMessages(beforeMsgId = null, limit = PAGE_SIZE)
                val peers = created.listPeers()
                val info = created.localInfo()
                val meta = created.chatMeta()

                _uiState.update {
                    it.copy(
                        isInitialized = true,
                        localInfo = info,
                        meta = meta,
                        relay = created.relayView(),
                        messages = messages,
                        peers = peers,
                        hasMoreHistory = messages.size >= PAGE_SIZE.toInt(),
                        errorMessage = null
                    )
                }

                withContext(Dispatchers.Main) { keepServiceInStep() }
                // Start immediately if the app is visible or connected in the background.
                if (shouldRun) {
                    engineMutex.withLock {
                        if (shouldRun) {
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
        Notifier.clearMessages(appContext)
        keepServiceInStep()
        followRelay()
        node?.nudgeRelay()
        startEngine()
    }

    private fun startEngine() {
        viewModelScope.launch(Dispatchers.IO) {
            engineMutex.withLock {
                if (!shouldRun) return@withLock
                val activeNode = node ?: return@withLock
                startEngineInternal(activeNode)
            }
        }
    }

    /** The service follows the setting, and makes no sense without another device. */
    private fun keepServiceInStep() {
        val state = _uiState.value
        if (!state.isInitialized) return
        val linked = state.relay?.linked == true
        val wanted = state.keepConnected && (state.peers.isNotEmpty() || linked)
        ConnectionService.setWanted(appContext, wanted)
        RelayWorker.schedule(appContext, state.keepConnected && linked)
        if (wanted) {
            if (processStarted && !serviceRunning) ConnectionService.start(appContext)
        } else if (serviceRunning) {
            ConnectionService.stop(appContext)
        }
    }

    /** The relay also works without a home network, so it does not depend on the engine. */
    private fun followRelay() {
        node?.setRelay(shouldRun || relayVisits.get() > 0)
    }

    /** Get what waits in the relay and stop, unless the app is connected for another reason. */
    suspend fun collectFromRelay() = withContext(Dispatchers.IO) {
        val activeNode = awaitNode() ?: return@withContext
        if (!activeNode.relayView().linked) return@withContext
        relayVisits.incrementAndGet()
        try {
            // Android lets it if the battery has no restrictions.
            if (_uiState.value.keepConnected && !serviceRunning) ConnectionService.start(appContext)
            followRelay()
            activeNode.nudgeRelay()
            withTimeoutOrNull(RELAY_VISIT_MS) {
                while (activeNode.relayView().status != RelayStatusDto.ON) delay(200)
                relayBusyAt = SystemClock.elapsedRealtime()
                while (relayBusy || SystemClock.elapsedRealtime() - relayBusyAt < RELAY_QUIET_MS) delay(500)
            }
        } finally {
            relayVisits.decrementAndGet()
            followRelay()
        }
    }

    /** Long enough awake for the relay to answer, or to connect again if it does not. */
    suspend fun checkRelay() {
        val activeNode = node ?: return
        if (!activeNode.relayView().linked) return
        stayAwake()
        try {
            activeNode.nudgeRelay()
            delay(RELAY_CHECK_MS)
        } finally {
            if (!relayBusy && _uiState.value.activeTransferCount == 0) releaseWakeLock()
        }
    }

    fun linkRelay(uri: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = awaitNode() ?: return@launch
            try {
                activeNode.linkRelay(uri)
            } catch (t: Throwable) {
                _uiState.update { it.copy(errorMessage = formatError("No se pudo vincular", t)) }
            }
        }
    }

    fun unlinkRelay() {
        node?.unlinkRelay()
    }

    fun onServiceRunning(running: Boolean) {
        serviceRunning = running
        followRelay()
        if (running) RelayCheck.schedule(appContext) else RelayCheck.cancel(appContext)
        if (running) {
            graceStopJob?.cancel()
            graceStopJob = null
            startEngine()
        } else if (!processStarted) {
            scheduleStop()
        }
    }

    fun setKeepConnected(keep: Boolean) {
        connectionPrefs.edit().putBoolean(KEEP_CONNECTED, keep).apply()
        _uiState.update { it.copy(keepConnected = keep) }
        keepServiceInStep()
    }

    override fun onStop(owner: LifecycleOwner) {
        processStarted = false
        if (!serviceRunning) scheduleStop()
    }

    private fun scheduleStop() {
        graceStopJob?.cancel()
        graceStopJob = viewModelScope.launch {
            // 20-second grace period preserves active transfers across OpenDocument picker & rotation.
            delay(BACKGROUND_GRACE_MS)
            withContext(Dispatchers.IO) {
                engineMutex.withLock {
                    if (shouldRun) return@withLock
                    followRelay()
                    val activeNode = node ?: return@withLock
                    runCatching { activeNode.stop() }
                    releaseMulticastLock()
                    releaseWakeLock()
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
            val activeNode = awaitNode() ?: return@launch
            try {
                val dto = activeNode.sendText(trimmed)
                eventListener.onMessageAdded(dto)
            } catch (t: Throwable) {
                _uiState.update { it.copy(errorMessage = formatError("No se pudo enviar el mensaje", t)) }
            }
        }
    }

    /** Something shared can arrive before the chat finishes opening. */
    private suspend fun awaitNode(): LocalChatNode? {
        node?.let { return it }
        _uiState.first { it.isInitialized || it.errorMessage != null }
        return node
    }

    /** Each file with whether Android lets the app read it again later. */
    fun sendAttachments(files: List<Pair<Uri, Boolean>>) {
        if (files.any { (_, persistable) -> !persistable }) {
            _uiState.update {
                it.copy(
                    bannerWarning = "El proveedor del archivo no permitió permiso persistente; " +
                        "si reinicias la app, otros dispositivos no podrán descargarlo."
                )
            }
        }

        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            sendAll(files.map { (uri, _) -> SharedFile(uri, resolveDisplayName(uri)) }) { file ->
                activeNode.sendAttachment(
                    sourceLocator = file.uri.toString(),
                    originalName = file.name,
                    mimeType = typeOf(file.uri, file.name),
                    caption = null
                )
            }
        }
    }

    /** `null` leaves the core to guess it from the name. */
    private fun typeOf(uri: Uri, name: String): String? =
        runCatching { appContext.contentResolver.getType(uri) }.getOrNull()?.let { MediaStoreHelpers.mimeFor(name, it) }

    /** Asks to install the received file of a message, which may not be on screen yet. */
    fun askInstall(msgId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = awaitNode()
            // The names of the devices arrive together with the first messages.
            _uiState.first { it.isInitialized || it.errorMessage != null }
            val msg = activeNode?.let { findMessage(it, msgId) }
            if (msg == null || !ApkInstall.isOffered(msg)) {
                reportWarning("Ese archivo ya no está disponible para instalar.")
                return@launch
            }
            val request = ApkRequest(
                msgId = msg.msgId,
                sender = _uiState.value.nameOf(msg.originDeviceHex),
                fileName = msg.sanitizedName ?: msg.originalName ?: "Archivo",
                sizeBytes = msg.sizeBytes?.toLong() ?: 0,
                locator = ApkInstall.locatorOf(msg, _uiState.value.meta).orEmpty(),
                blake3Hex = msg.blake3Hex.orEmpty()
            )
            withContext(Dispatchers.Main) { getApplication<TransferApp>().installer.ask(request) }
        }
    }

    private fun findMessage(activeNode: LocalChatNode, msgId: String): MessageDto? {
        _uiState.value.messages.firstOrNull { it.msgId == msgId }?.let { return it }
        var before: String? = null
        while (true) {
            val page = runCatching { activeNode.listMessages(before, SEARCH_PAGE_SIZE) }.getOrNull().orEmpty()
            page.firstOrNull { it.msgId == msgId }?.let { return it }
            if (page.size < SEARCH_PAGE_SIZE.toInt()) return null
            before = page.first().msgId
        }
    }

    private fun sendAll(files: List<SharedFile>, send: (SharedFile) -> MessageDto) {
        if (files.isEmpty()) return
        _uiState.update { it.copy(isSendingAttachment = true) }
        val problems = mutableListOf<String>()
        for (file in files) {
            try {
                eventListener.onMessageAdded(send(file))
            } catch (t: Throwable) {
                problems += formatError("«${file.name}»", t)
            }
        }
        _uiState.update {
            it.copy(
                isSendingAttachment = false,
                errorMessage = if (problems.isEmpty()) it.errorMessage else "No se pudo enviar " + problems.joinToString("; ")
            )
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

    /** What another app shares goes straight to the chat. */
    fun receiveShare(intent: Intent) {
        viewModelScope.launch(Dispatchers.IO) {
            IncomingShares.read(appContext, intent, ::resolveDisplayName)?.let { sendIncoming(it) }
        }
    }

    /** Sends what is copied. Call it with the app in front. */
    fun sendClipboard() {
        val incoming = runCatching { IncomingClipboard.read(appContext, ::resolveDisplayName) }.getOrNull()
        if (incoming == null) {
            Toast.makeText(appContext, "No hay nada copiado que se pueda enviar.", Toast.LENGTH_SHORT).show()
            return
        }
        viewModelScope.launch(Dispatchers.IO) { sendIncoming(incoming) }
    }

    private suspend fun sendIncoming(share: IncomingShare) {
        val activeNode = awaitNode() ?: return
        share.problem?.let(::reportWarning)
        // A copy of our own: the permission that comes with it does not last.
        sendAll(share.files) { file ->
            val copy = IncomingShares.copyToDownloads(appContext, file)
            activeNode.sendAttachment(
                sourceLocator = copy.toString(),
                originalName = file.name,
                mimeType = typeOf(copy, file.name),
                caption = null
            )
        }
        share.text?.let(::sendText)
    }

    private fun onNode(problem: String, action: (LocalChatNode) -> Unit) {
        viewModelScope.launch(Dispatchers.IO) {
            val activeNode = node ?: return@launch
            try {
                action(activeNode)
            } catch (t: Throwable) {
                _uiState.update { it.copy(errorMessage = formatError(problem, t)) }
            }
        }
    }

    private fun deleteMessage(msgId: String, decision: DeleteDecision) = onNode("No se pudo borrar el mensaje") { activeNode ->
        val here = activeNode.deleteMessage(msgId, decision.scope, decision.deleteFiles, decision.chosenFile)
        report(Deletion.notice(decision, here))
    }

    private fun deleteMessages(ids: List<String>, decision: DeleteDecision) = onNode("No se pudieron borrar los mensajes") { activeNode ->
        val done = activeNode.deleteMessages(ids, decision.scope, decision.deleteFiles)
        report(Deletion.batchNotice(decision, done.count.toInt(), done.here))
    }

    private fun report(notice: Pair<String, Boolean>) {
        val (text, stays) = notice
        if (stays) {
            reportWarning(text)
        } else {
            viewModelScope.launch(Dispatchers.Main) { Toast.makeText(appContext, text, Toast.LENGTH_SHORT).show() }
        }
    }

    fun updateSelection(change: (ChatSelection) -> ChatSelection) =
        _uiState.update { it.copy(selection = change(it.selection)) }

    fun askDelete(form: DeleteForm?) = _uiState.update { state ->
        // One of them may have been deleted from another device just now.
        val present = state.messages.mapTo(HashSet()) { it.msgId }
        state.copy(deleting = form?.without(form.ids - present))
    }

    /** Answers the open dialog. */
    fun confirmDelete(decision: DeleteDecision) {
        val form = _uiState.getAndUpdate { it.copy(deleting = null, selection = ChatSelection()) }.deleting ?: return
        if (form.batch) deleteMessages(form.ids.toList(), decision) else deleteMessage(form.ids.first(), decision)
    }

    /** Takes every answered deletion off the list. */
    fun forgetDeletions() = onNode("No se pudo quitar de la lista") { it.dismissAnsweredDeletions() }

    /** Takes an answered deletion off the list. */
    fun forgetDeletion(orderId: String) = onNode("No se pudo quitar de la lista") { it.dismissDeletion(orderId) }

    fun cancelTransfer(blake3Hex: String) {
        _uiState.update { state -> state.copy(uploads = state.uploads.filterKeys { it.first != blake3Hex }) }
        onNode("No se pudo cancelar") { it.cancelTransfer(blake3Hex) }
    }

    /** Try again to get a message of ours to the others. */
    fun resend(blake3Hex: String?) {
        if (blake3Hex != null) _uiState.update { it.copy(interrupted = it.interrupted - blake3Hex) }
        onNode("No se pudo reintentar el envío") {
            it.retryDelivery()
            if (blake3Hex != null) it.retryBlobDownload(blake3Hex)
        }
    }

    /** With `null`, the name of this device. */
    fun rename(deviceIdHex: String?, name: String) = onNode("No se pudo guardar el nombre") { activeNode ->
        if (deviceIdHex == null) {
            activeNode.setDisplayName(name)
            val info = activeNode.localInfo()
            _uiState.update { it.copy(localInfo = info) }
        } else {
            activeNode.setNickname(deviceIdHex, name)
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
            withContext(Dispatchers.Main) { keepServiceInStep() }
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
                withContext(Dispatchers.Main) { keepServiceInStep() }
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
        runCatching { appContext.getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(network) }
        graceStopJob?.cancel()
        graceStopJob = null
        releaseMulticastLock()
        releaseWakeLock()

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
