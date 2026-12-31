package com.transferencialocal.ui

import android.content.Intent
import android.net.Uri
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.transferencialocal.ApkInstall
import com.transferencialocal.Appearance
import com.transferencialocal.ChatSearch
import com.transferencialocal.ChatSelection
import com.transferencialocal.ChatUiState
import com.transferencialocal.DeleteDecision
import com.transferencialocal.DeleteForm
import com.transferencialocal.Deletion
import com.transferencialocal.Delivery
import com.transferencialocal.ImageLoader
import com.transferencialocal.ParsedMessage
import com.transferencialocal.SearchFilter
import com.transferencialocal.SearchHit
import com.transferencialocal.SearchResults
import com.transferencialocal.SelectionActions
import com.transferencialocal.SharePlan
import com.transferencialocal.ui.theme.LocalAppColors
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.core_ffi.BlobStateDto
import uniffi.core_ffi.MessageDto
import uniffi.core_ffi.MessageKindDto
import java.text.DateFormat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Date
import java.util.Locale
import kotlin.math.roundToInt

/** From this width the settings sit next to the chat instead of over it. */
private val WIDE = 720.dp

/** What the chat can ask for. */
class ChatActions(
    val sendText: (String) -> Unit,
    /** Files with whether Android lets the app read them again later. */
    val sendAttachments: (List<Pair<Uri, Boolean>>) -> Unit,
    /** With `true`, everything that is left (a search covers the whole history). */
    val loadOlder: (Boolean) -> Unit,
    val openFile: (locator: String, fileName: String, mimeType: String?) -> Unit,
    val installApk: (msgId: String) -> Unit,
    val retryDownload: (blake3Hex: String) -> Unit,
    val openUrl: (String) -> Unit,
    val dismissWarning: () -> Unit,
    val dismissError: () -> Unit,
    val setAppearance: (Appearance) -> Unit,
    val sendClipboard: () -> Unit,
    val select: ((ChatSelection) -> ChatSelection) -> Unit,
    /** Opens the dialog to delete, changes its options or, with `null`, closes it. */
    val askDelete: (DeleteForm?) -> Unit,
    val confirmDelete: (DeleteDecision) -> Unit,
    val share: (SharePlan) -> Unit,
    val warn: (String) -> Unit,
    val forgetDeletion: (orderId: String) -> Unit,
    val forgetDeletions: () -> Unit,
    val cancelTransfer: (blake3Hex: String) -> Unit,
    /** Try again to get a message of ours, and its file, to the others. */
    val resend: (blake3Hex: String?) -> Unit,
    val copyImage: (locator: String, name: String) -> Unit,
    /** Ask for the name of a device; empty is this one. */
    val rename: (deviceIdHex: String) -> Unit,
    val setKeepConnected: (Boolean) -> Unit,
    val linkRelay: (String) -> Unit,
    val unlinkRelay: () -> Unit,
    val startPairing: () -> Unit,
    val cancelPairing: () -> Unit,
    val pairWithQr: (String) -> Unit,
    val pairWithManual: (addr: String, code: String) -> Unit,
    val refreshPairingHosts: () -> Unit,
    val revokePeer: (deviceIdHex: String) -> Unit,
    val clearPairingStatus: () -> Unit
)

@Composable
fun ChatScreen(
    uiState: ChatUiState,
    appearance: Appearance,
    dark: Boolean,
    versionName: String,
    images: ImageLoader,
    parsed: (MessageDto) -> ParsedMessage,
    actions: ChatActions
) {
    val colors = LocalAppColors.current
    val scope = rememberCoroutineScope()
    var draft by rememberSaveable { mutableStateOf("") }
    /** Page of the settings, or `null` while they are closed. */
    var settingsPage by rememberSaveable { mutableStateOf<SettingsPage?>(null) }
    val settingsOpen = settingsPage != null
    var searchOpen by rememberSaveable { mutableStateOf(false) }
    var query by rememberSaveable { mutableStateOf("") }
    var filter by rememberSaveable { mutableStateOf(SearchFilter.ALL) }
    var readingId by rememberSaveable { mutableStateOf<String?>(null) }
    var image by remember { mutableStateOf<OpenImage?>(null) }
    var results by remember { mutableStateOf(SearchResults()) }
    var currentHit by remember { mutableStateOf<SearchHit?>(null) }
    /** Message to show once it is in the list, after leaving a filter. */
    var goTo by remember { mutableStateOf<String?>(null) }

    // The newest message is item 0 and the list grows upwards: older pages, thumbnails or a new
    // size never move what is being read.
    val listState = rememberLazyListState()
    val needle = if (searchOpen) ChatSearch.fold(query.trim()) else ""

    /** Message whose text can be selected inside its bubble. */
    var selectingId by rememberSaveable { mutableStateOf<String?>(null) }
    var deletionsOpen by rememberSaveable { mutableStateOf(false) }
    val captions = remember(uiState.meta, uiState.peers) { Deletion.captions(uiState.meta, uiState::nameOf) }

    // A search covers the whole history, not only what is loaded.
    LaunchedEffect(searchOpen, uiState.hasMoreHistory, uiState.isLoadingHistory, uiState.historyFailed) {
        if (searchOpen && uiState.hasMoreHistory && !uiState.isLoadingHistory && !uiState.historyFailed) {
            actions.loadOlder(true)
        }
    }

    // Progress of a download changes the list many times per second, but not what is searched.
    val searchKey = uiState.messages.size to uiState.messages.lastOrNull()?.msgId
    LaunchedEffect(searchOpen, needle, filter, searchKey) {
        if (!searchOpen) {
            results = SearchResults()
            currentHit = null
            return@LaunchedEffect
        }
        delay(120)
        val messages = uiState.messages
        val found = withContext(Dispatchers.Default) { ChatSearch.run(messages, needle, filter, parsed) }
        results = found
        if (currentHit !in found.hits) currentHit = found.hits.lastOrNull()
    }

    val shown = remember(uiState.messages, results.visible) {
        val visible = results.visible
        if (visible == null) {
            uiState.messages.asReversed()
        } else {
            val ids = visible.mapTo(HashSet()) { it.msgId }
            uiState.messages.filter { it.msgId in ids }.asReversed()
        }
    }
    val latestShown by rememberUpdatedState(shown)

    val selection = uiState.selection
    /** What is chosen and on the list, from oldest to newest. */
    val picked = remember(shown, selection) {
        if (selection.isActive) shown.filter { it.msgId in selection.ids }.asReversed() else emptyList()
    }
    LaunchedEffect(shown) {
        val ids = shown.mapTo(HashSet()) { it.msgId }
        actions.select { it.keepOnly(ids) }
    }
    val focus = LocalFocusManager.current
    LaunchedEffect(selection.isActive) { if (selection.isActive) focus.clearFocus() }

    LaunchedEffect(currentHit) {
        val index = latestShown.indexOfFirst { it.msgId == currentHit?.msgId }
        if (index >= 0) listState.scrollToItem(index)
    }
    LaunchedEffect(goTo, shown) {
        val index = shown.indexOfFirst { it.msgId == goTo }
        if (index >= 0) {
            listState.scrollToItem(index)
            goTo = null
        }
    }

    // New messages: follow them only if the person was already at the end.
    var unseen by remember { mutableIntStateOf(0) }
    var lastSeenId by remember { mutableStateOf<String?>(null) }
    val newestId = uiState.messages.lastOrNull()?.msgId
    val atEnd by remember {
        derivedStateOf { listState.firstVisibleItemIndex == 0 && listState.firstVisibleItemScrollOffset < 80 }
    }
    LaunchedEffect(newestId) {
        val previous = lastSeenId
        lastSeenId = newestId
        if (previous == null || newestId == null || searchOpen) return@LaunchedEffect
        val added = uiState.messages.takeLastWhile { it.msgId != previous }
        // The list keeps its place, so the items just added are what is now below.
        val wasAtEnd = listState.firstVisibleItemIndex <= added.size
        if (added.last().isLocal || wasAtEnd) {
            listState.animateScrollToItem(0)
        } else {
            unseen += added.count { !it.isLocal }
        }
    }
    LaunchedEffect(atEnd) { if (atEnd) unseen = 0 }

    fun closeSearch(target: String? = currentHit?.msgId) {
        searchOpen = false
        query = ""
        filter = SearchFilter.ALL
        goTo = target
    }

    BackHandler(enabled = selectingId != null) { selectingId = null }
    fun openSettings(page: SettingsPage?) {
        actions.clearPairingStatus()
        settingsPage = page
    }

    BackHandler(enabled = settingsOpen) { openSettings(settingsPage?.parent) }
    BackHandler(enabled = searchOpen && !settingsOpen) { closeSearch() }
    // The last one goes first.
    BackHandler(enabled = selection.isActive) { actions.select { ChatSelection() } }

    val onlineCount = uiState.peers.count { it.online }
    BoxWithConstraints(
        Modifier
            .fillMaxSize()
            .background(colors.surface)
            .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
    ) {
        val wide = maxWidth >= WIDE
        val settings: @Composable (Modifier) -> Unit = { modifier ->
            SettingsPanel(
                page = settingsPage ?: SettingsPage.HOME,
                onPage = ::openSettings,
                uiState = uiState,
                appearance = appearance,
                dark = dark,
                versionName = versionName,
                actions = actions,
                onOpenDeletions = { deletionsOpen = true },
                modifier = modifier
            )
        }

        Column(Modifier.fillMaxSize().statusBarsPadding()) {
            if (picked.isNotEmpty()) {
                SelectionBar(picked, parsed, actions) { selectingId = it }
            } else if (!searchOpen) {
                TopBar(
                    uiState = uiState,
                    onlineCount = onlineCount,
                    showNames = wide,
                    onDevices = { openSettings(SettingsPage.DEVICES) },
                    onSearch = {
                        searchOpen = true
                        if (!wide) openSettings(null)
                    },
                    onSettings = { openSettings(if (settingsOpen) null else SettingsPage.HOME) }
                )
            }
            // It stays while selecting: the filter still says what is on the list.
            if (searchOpen) {
                SearchBar(
                    query = query,
                    filter = filter,
                    position = results.hits.indexOf(currentHit).takeIf { it >= 0 }?.let { results.hits.size - it },
                    total = results.hits.size,
                    loading = uiState.isLoadingHistory,
                    onQuery = { query = it },
                    onFilter = {
                        filter = it
                        scope.launch { listState.scrollToItem(0) }
                    },
                    onStep = { currentHit = ChatSearch.step(results.hits, currentHit, it) },
                    onClose = { closeSearch() }
                )
            }
            HorizontalDivider(color = colors.line)

            Row(Modifier.weight(1f)) {
                BoxWithConstraints(
                    Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .background(colors.bg)
                ) {
                    val bubbleMax = minOf(maxWidth * 0.86f, (560 * appearance.zoom / 100).dp)
                    Column(Modifier.fillMaxSize()) {
                        uiState.errorMessage?.let { Notice(it, colors.error, actions.dismissError) }
                        uiState.bannerWarning?.let { Notice(it, colors.warn, actions.dismissWarning) }
                        Deletion.waiting(uiState.meta)?.let { text ->
                            Row(
                                Modifier
                                    .fillMaxWidth()
                                    .clickable(role = Role.Button) { deletionsOpen = true }
                                    .padding(horizontal = 16.dp)
                                    .heightIn(min = 40.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Text(text, color = colors.muted, fontSize = 13.sp, modifier = Modifier.weight(1f))
                                Text("Ver", color = colors.link, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                        if (uiState.messages.isEmpty()) {
                            EmptyChat(uiState) { openSettings(SettingsPage.ADD_DEVICE) }
                        } else if (shown.isEmpty()) {
                            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                Text(
                                    if (uiState.isLoadingHistory) "Buscando…" else "Nada coincide con esa búsqueda.",
                                    color = colors.muted
                                )
                            }
                        } else {
                            LazyColumn(
                                state = listState,
                                reverseLayout = true,
                                modifier = Modifier
                                    .fillMaxSize()
                                    .readingZoom(appearance, actions.setAppearance),
                                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 10.dp),
                                verticalArrangement = Arrangement.spacedBy(8.dp)
                            ) {
                                itemsIndexed(shown, key = { _, msg -> msg.msgId }) { index, msg ->
                                    val day = remember(msg.createdAtMs) { localDay(msg.createdAtMs) }
                                    val before = shown.getOrNull(index + 1)
                                    val newDay = before == null || localDay(before.createdAtMs) != day
                                    Column {
                                        if (newDay) DayHeader(day)
                                        MessageBubble(
                                            msg = msg,
                                            parsed = remember(msg.msgId) { parsed(msg) },
                                            sender = if (msg.isLocal) null else uiState.nameOf(msg.originDeviceHex),
                                            delivery = rememberDelivery(msg, uiState),
                                            cancelled = msg.blake3Hex != null &&
                                                msg.blake3Hex in uiState.meta?.cancelled.orEmpty(),
                                            choosing = selection.isActive,
                                            chosen = msg.msgId in selection.ids,
                                            onToggle = { actions.select { it.toggle(msg.msgId) } },
                                            onLongPress = {
                                                selectingId = null
                                                actions.select { it.add(msg.msgId) }
                                            },
                                            selecting = selectingId == msg.msgId,
                                            onSelectEnd = { selectingId = null },
                                            deletion = captions[msg.msgId],
                                            maxBubble = bubbleMax,
                                            scale = appearance.zoom / 100f,
                                            highlight = if (needle.isEmpty()) {
                                                Highlight.NONE
                                            } else {
                                                Highlight(needle, currentHit?.takeIf { it.msgId == msg.msgId }?.occurrence)
                                            },
                                            downloadError = msg.blake3Hex?.let { uiState.downloadErrors[it] },
                                            anyPeerOnline = onlineCount > 0,
                                            images = images,
                                            actions = actions,
                                            onRead = { readingId = msg.msgId },
                                            onOpenImage = { image = it },
                                            onShowInChat = if (results.visible != null) {
                                                { closeSearch(msg.msgId) }
                                            } else {
                                                null
                                            }
                                        )
                                    }
                                }
                                if (uiState.hasMoreHistory) {
                                    item(key = "load_older") {
                                        OlderRow(uiState, searchOpen) { actions.loadOlder(false) }
                                    }
                                }
                            }
                        }
                    }
                    ZoomPill(appearance, settingsOpen, actions.setAppearance, Modifier.align(Alignment.TopCenter))
                    val farFromEnd by remember { derivedStateOf { listState.firstVisibleItemIndex > 1 } }
                    if (farFromEnd && needle.isEmpty() && (wide || !settingsOpen)) {
                        Button(
                            onClick = { scope.launch { listState.scrollToItem(0) } },
                            colors = ButtonDefaults.buttonColors(colors.accent, colors.onAccent),
                            modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 10.dp)
                        ) {
                            Text(
                                when (unseen) {
                                    0 -> "↓ Ir a lo último"
                                    1 -> "↓ 1 nuevo"
                                    else -> "↓ $unseen nuevos"
                                }
                            )
                        }
                    }
                    if (settingsPage == SettingsPage.APPEARANCE && !wide) {
                        // Leaves the chat in sight above it, as the preview.
                        Surface(
                            shape = RoundedCornerShape(topStart = 22.dp, topEnd = 22.dp),
                            color = colors.surface,
                            shadowElevation = 12.dp,
                            modifier = Modifier
                                .align(Alignment.BottomCenter)
                                .fillMaxWidth()
                                .height((maxHeight * 0.66f).coerceAtLeast(minOf(maxHeight, 300.dp)))
                        ) { settings(Modifier) }
                    }
                }
                if (settingsOpen && wide) {
                    VerticalDivider(color = colors.line)
                    settings(Modifier.width(360.dp).fillMaxHeight())
                }
            }
            if (searchOpen && !wide) {
                // On a phone the keyboard already takes half of the screen from the results.
                Spacer(Modifier.fillMaxWidth().navigationBarsPadding().imePadding())
            } else {
                HorizontalDivider(color = colors.line)
                Composer(uiState, draft, { draft = it }, actions)
            }
        }

        if (settingsOpen && settingsPage != SettingsPage.APPEARANCE && !wide) {
            settings(
                Modifier
                    .fillMaxSize()
                    // Nothing behind it may receive the touches.
                    .clickable(enabled = false) {}
                    .background(colors.surface)
                    .statusBarsPadding()
                    .navigationBarsPadding()
                    .imePadding()
            )
        }

        val reading = readingId?.let { id -> uiState.messages.firstOrNull { it.msgId == id } }
        if (reading != null) {
            Reader(reading, parsed(reading), appearance, actions) { readingId = null }
        }
        image?.let { open ->
            ImageViewer(
                images = images,
                open = open,
                onCopy = { actions.copyImage(open.locator, open.name) },
                onOpenFile = { actions.openFile(open.locator, open.name, open.mimeType) },
                onClose = { image = null }
            )
        }
    }

    uiState.deleting?.let { form ->
        val messages = uiState.messages.filter { it.msgId in form.ids }
        if (messages.isNotEmpty()) {
            DeleteDialog(
                form = form,
                messages = messages,
                fileName = parsed(messages.first()).fileName,
                uiState = uiState,
                onChange = actions.askDelete,
                onDismiss = { actions.askDelete(null) },
                onDelete = actions.confirmDelete
            )
        }
    }
    if (deletionsOpen) {
        DeletionsDialog(uiState, onForget = actions.forgetDeletion, onForgetAll = actions.forgetDeletions) { deletionsOpen = false }
    }
}

/** Follows the message, and time too: "Enviando…" is not believable for long. */
@Composable
private fun rememberDelivery(msg: MessageDto, uiState: ChatUiState): Delivery {
    var now by remember(msg.msgId) { mutableLongStateOf(System.currentTimeMillis()) }
    val delivery = Delivery.of(msg, uiState.meta, uiState.peers, uiState.uploads, uiState.interrupted, now)
    if (delivery == Delivery.Sending) {
        LaunchedEffect(msg.msgId) {
            delay(Delivery.SENDING_MS)
            now = System.currentTimeMillis()
        }
    }
    return delivery
}

/**
 * Long press anywhere inside, before what is under the finger sees it: a link would otherwise open
 * on lifting the finger. A normal tap still reaches the link.
 */
@Composable
private fun Modifier.longPressFirst(enabled: Boolean, onLongPress: () -> Unit): Modifier {
    val action by rememberUpdatedState(onLongPress)
    val haptics = LocalHapticFeedback.current
    if (!enabled) return this
    return pointerInput(Unit) {
        awaitEachGesture {
            val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
            val ended = withTimeoutOrNull(viewConfiguration.longPressTimeoutMillis) {
                while (true) {
                    val event = awaitPointerEvent(PointerEventPass.Initial)
                    val change = event.changes.firstOrNull { it.id == down.id } ?: break
                    val moved = (change.position - down.position).getDistance() > viewConfiguration.touchSlop
                    if (!change.pressed || moved || event.changes.size > 1) break
                }
            }
            if (ended == null) {
                haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                action()
                do {
                    val event = awaitPointerEvent(PointerEventPass.Initial)
                    event.changes.forEach { it.consume() }
                } while (event.changes.any { it.pressed })
            }
        }
    }
}

/** Two fingers over the chat change the reading size; one finger scrolls as always. */
@Composable
private fun Modifier.readingZoom(appearance: Appearance, onChange: (Appearance) -> Unit): Modifier {
    val current by rememberUpdatedState(appearance)
    val change by rememberUpdatedState(onChange)
    return pointerInput(Unit) {
        awaitEachGesture {
            awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
            var zoom = 0f
            do {
                val event = awaitPointerEvent(PointerEventPass.Initial)
                if (event.changes.count { it.pressed } >= 2) {
                    if (zoom == 0f) zoom = current.zoom.toFloat()
                    zoom = (zoom * event.calculateZoom())
                        .coerceIn(Appearance.ZOOM_MIN.toFloat(), Appearance.ZOOM_MAX.toFloat())
                    val rounded = (zoom / 5).roundToInt() * 5
                    if (rounded != current.zoom) change(current.withZoom(rounded))
                    event.changes.forEach { it.consume() }
                }
            } while (event.changes.any { it.pressed })
        }
    }
}

@Composable
private fun TopBar(
    uiState: ChatUiState,
    onlineCount: Int,
    showNames: Boolean,
    onDevices: () -> Unit,
    onSearch: () -> Unit,
    onSettings: () -> Unit
) {
    val colors = LocalAppColors.current
    Row(
        Modifier.fillMaxWidth().heightIn(min = 64.dp).padding(start = 8.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Column(
            Modifier
                .weight(1f)
                .clip(RoundedCornerShape(10.dp))
                .clickable(onClickLabel = "Ver equipos", role = Role.Button, onClick = onDevices)
                .padding(horizontal = 8.dp, vertical = 8.dp)
        ) {
            Text("Transferencia Local", color = colors.ink, fontSize = 17.sp, fontWeight = FontWeight.Bold, maxLines = 1)
            Row(verticalAlignment = Alignment.CenterVertically) {
                when {
                    !uiState.isInitialized -> Status("Iniciando…", null)
                    uiState.peers.isEmpty() -> Status("Sin equipos emparejados", null)
                    showNames -> uiState.peers.forEach {
                        Status(it.displayName + if (it.online) "" else " (desconectado)", it.online)
                        Spacer(Modifier.width(12.dp))
                    }
                    else -> Status("$onlineCount de ${uiState.peers.size} en línea", onlineCount > 0)
                }
                if (uiState.activeTransferCount > 0) {
                    Spacer(Modifier.width(8.dp))
                    CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(4.dp))
                    Status(
                        if (uiState.activeTransferCount == 1) "1 transferencia" else "${uiState.activeTransferCount} transferencias",
                        null
                    )
                }
            }
        }
        IconButton(onClick = onSearch) { Icon(Icons.Filled.Search, "Buscar", tint = colors.ink) }
        IconButton(onClick = onSettings) { Icon(Icons.Filled.Settings, "Ajustes", tint = colors.ink) }
    }
}

/** Instead of the top bar while there are messages chosen. */
@Composable
private fun SelectionBar(
    picked: List<MessageDto>,
    parsed: (MessageDto) -> ParsedMessage,
    actions: ChatActions,
    onSelectText: (String) -> Unit
) {
    val colors = LocalAppColors.current
    val context = LocalContext.current
    val sharePlan = remember(picked) { SelectionActions.share(picked) }
    fun leave() = actions.select { ChatSelection() }
    Row(
        Modifier.fillMaxWidth().heightIn(min = 64.dp).background(colors.other).padding(horizontal = 4.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        IconButton(onClick = ::leave) { Icon(Icons.Filled.Close, "Salir de la selección", tint = colors.ink) }
        Text(
            if (picked.size == 1) "1 seleccionado" else "${picked.size} seleccionados",
            color = colors.ink,
            fontSize = 17.sp,
            fontWeight = FontWeight.Bold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f).padding(horizontal = 4.dp)
        )
        if (sharePlan != null) {
            IconButton(onClick = {
                actions.share(sharePlan)
                leave()
            }) { Icon(Icons.Filled.Share, "Compartir", tint = colors.ink) }
        }
        IconButton(onClick = {
            val text = SelectionActions.text(picked)
            if (SelectionActions.fits(text, SelectionActions.MAX_COPY_BYTES)) {
                copyText(context, text, if (picked.size == 1) "Copiado" else "${picked.size} mensajes copiados")
                leave()
            } else {
                actions.warn("Es demasiado texto para copiarlo de una vez. Elige menos mensajes.")
            }
        }) { Icon(CopyIcon, "Copiar", tint = colors.ink) }
        IconButton(onClick = {
            if (picked.size > SelectionActions.MAX_DELETE) {
                actions.warn("Se pueden borrar hasta ${SelectionActions.MAX_DELETE} mensajes a la vez.")
            } else {
                actions.askDelete(DeleteForm(picked.mapTo(LinkedHashSet()) { it.msgId }))
            }
        }) { Icon(Icons.Filled.Delete, "Borrar…", tint = colors.ink) }
        picked.singleOrNull()?.let { msg -> SingleMenu(msg, parsed(msg), actions, ::leave, onSelectText) }
    }
}

/** What only makes sense with one message. */
@Composable
private fun SingleMenu(
    msg: MessageDto,
    parsed: ParsedMessage,
    actions: ChatActions,
    onDone: () -> Unit,
    onSelectText: (String) -> Unit
) {
    val links = parsed.links.take(3)
    val name = parsed.fileName.orEmpty()
    val isFile = msg.kind == MessageKindDto.ATTACHMENT
    if (links.isEmpty() && !isFile && parsed.blocks.isEmpty()) return
    var open by remember(msg.msgId) { mutableStateOf(false) }
    val context = LocalContext.current
    Box {
        IconButton(onClick = { open = true }) {
            Icon(Icons.Filled.MoreVert, "Más opciones", tint = LocalAppColors.current.ink)
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            @Composable
            fun Item(label: String, action: () -> Unit) = DropdownMenuItem(
                text = { Text(label, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                onClick = {
                    open = false
                    onDone()
                    action()
                }
            )
            for (link in links) {
                // With several links, which one is which.
                val which = if (links.size > 1) " de ${Uri.parse(link).host.orEmpty()}" else ""
                Item("Abrir enlace$which") { actions.openUrl(link) }
                Item("Copiar enlace$which") { copyText(context, link, "Enlace copiado") }
            }
            val locator = msg.localLocator?.takeIf { msg.blobState is BlobStateDto.Available && it.isNotBlank() }
            if (ApkInstall.isOffered(msg)) {
                Item("Instalar") { actions.installApk(msg.msgId) }
            } else if (locator != null) {
                // An app sent from here is not installed from here.
                if (!ApkInstall.isApk(msg)) Item("Abrir") { actions.openFile(locator, name, msg.mimeType) }
                if (ImageLoader.looksLikeImage(name, msg.sizeBytes)) {
                    Item("Copiar imagen") { actions.copyImage(locator, name) }
                }
            }
            if (isFile) Item("Copiar nombre") { copyText(context, name, "Copiado") }
            if (parsed.blocks.isNotEmpty()) Item("Seleccionar texto") { onSelectText(msg.msgId) }
        }
    }
}

@Composable
private fun Status(text: String, online: Boolean?) {
    val colors = LocalAppColors.current
    if (online != null) {
        Spacer(Modifier.size(8.dp).background(if (online) colors.ok else colors.muted, CircleShape))
        Spacer(Modifier.width(5.dp))
    }
    Text(text, color = colors.muted, fontSize = 13.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

@Composable
private fun SearchBar(
    query: String,
    filter: SearchFilter,
    position: Int?,
    total: Int,
    loading: Boolean,
    onQuery: (String) -> Unit,
    onFilter: (SearchFilter) -> Unit,
    onStep: (Int) -> Unit,
    onClose: () -> Unit
) {
    val colors = LocalAppColors.current
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 4.dp, top = 6.dp, bottom = 4.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(
                value = query,
                onValueChange = onQuery,
                placeholder = { Text("Buscar en el chat", maxLines = 1) },
                singleLine = true,
                shape = RoundedCornerShape(14.dp),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { onStep(-1) }),
                modifier = Modifier.weight(1f).focusRequester(focus)
            )
            IconButton(onClick = onClose) { Icon(Icons.Filled.Close, "Cerrar búsqueda", tint = colors.ink) }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            for (option in SearchFilter.entries) {
                val on = option == filter
                Text(
                    text = option.label,
                    color = if (on) colors.onAccent else colors.ink,
                    fontSize = 14.sp,
                    modifier = Modifier
                        .padding(vertical = 6.dp)
                        .clip(RoundedCornerShape(18.dp))
                        .background(if (on) colors.accent else colors.other)
                        .clickable(role = Role.RadioButton) { onFilter(option) }
                        .padding(horizontal = 13.dp, vertical = 8.dp)
                )
                Spacer(Modifier.width(6.dp))
            }
            Spacer(Modifier.weight(1f))
            if (query.isNotBlank()) {
                Text(
                    text = when {
                        position != null -> "$position de $total"
                        loading -> "Buscando…"
                        else -> "Sin resultados"
                    },
                    color = colors.muted,
                    fontSize = 13.sp,
                    maxLines = 1
                )
                if (total > 0) {
                    IconButton(onClick = { onStep(-1) }, modifier = Modifier.size(42.dp)) {
                        Icon(Icons.Filled.KeyboardArrowUp, "Resultado más antiguo", tint = colors.ink)
                    }
                    IconButton(onClick = { onStep(1) }, modifier = Modifier.size(42.dp)) {
                        Icon(Icons.Filled.KeyboardArrowDown, "Resultado más nuevo", tint = colors.ink)
                    }
                }
            }
        }
    }
}

@Composable
private fun OlderRow(uiState: ChatUiState, searching: Boolean, onLoad: () -> Unit) {
    // Loads by itself on getting here; the button is only for trying again.
    LaunchedEffect(uiState.messages.size, uiState.historyFailed, searching) {
        if (!uiState.historyFailed && !searching) onLoad()
    }
    Box(Modifier.fillMaxWidth().padding(8.dp), contentAlignment = Alignment.Center) {
        if (uiState.historyFailed) {
            TextButton(onClick = onLoad) { Text("Reintentar cargar mensajes anteriores") }
        } else {
            Text("Cargando mensajes anteriores…", color = LocalAppColors.current.muted, fontSize = 13.sp)
        }
    }
}

@Composable
private fun EmptyChat(uiState: ChatUiState, onDevices: () -> Unit) {
    val colors = LocalAppColors.current
    Column(
        Modifier.fillMaxSize().padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically)
    ) {
        if (!uiState.isInitialized) return@Column
        Text("Aún no hay mensajes", color = colors.ink, fontSize = 19.sp, fontWeight = FontWeight.Bold)
        if (uiState.peers.isEmpty()) {
            Text("Empareja tu computador u otro equipo de la misma red para empezar.", color = colors.muted)
            Button(
                onClick = onDevices,
                colors = ButtonDefaults.buttonColors(colors.accent, colors.onAccent),
                modifier = Modifier.heightIn(min = 52.dp)
            ) { Text("Emparejar un equipo", fontSize = 16.sp) }
        } else {
            Text("Envía una nota, un enlace o un archivo.", color = colors.muted)
        }
    }
}

@Composable
private fun Notice(text: String, tone: Color, onDismiss: () -> Unit) {
    val colors = LocalAppColors.current
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = 10.dp, vertical = 4.dp)
            .clip(RoundedCornerShape(12.dp))
            .background(colors.other)
            .padding(start = 14.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(text, color = tone, fontSize = 14.sp, modifier = Modifier.weight(1f).padding(vertical = 10.dp))
        IconButton(onClick = onDismiss) { Icon(Icons.Filled.Close, "Cerrar aviso", tint = tone) }
    }
}

/** Shows the size for a moment when it changes with the fingers. */
@Composable
private fun ZoomPill(
    appearance: Appearance,
    settingsOpen: Boolean,
    onChange: (Appearance) -> Unit,
    modifier: Modifier
) {
    val colors = LocalAppColors.current
    var last by remember { mutableIntStateOf(appearance.zoom) }
    var visible by remember { mutableStateOf(false) }
    LaunchedEffect(appearance.zoom) {
        if (appearance.zoom == last) return@LaunchedEffect
        last = appearance.zoom
        visible = true
        delay(2_500)
        visible = false
    }
    if (!visible || settingsOpen) return
    Surface(
        shape = RoundedCornerShape(28.dp),
        color = colors.surface,
        shadowElevation = 6.dp,
        modifier = modifier.padding(top = 10.dp)
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            TextButton(onClick = { onChange(appearance.withZoom(appearance.zoom - 10)) }) {
                Text("−", Modifier.semantics { contentDescription = "Achicar" }, fontSize = 20.sp)
            }
            TextButton(onClick = { onChange(appearance.withZoom(100)) }) {
                Text("${appearance.zoom} %", Modifier.semantics { contentDescription = "Volver a 100 %" }, fontWeight = FontWeight.Bold)
            }
            TextButton(onClick = { onChange(appearance.withZoom(appearance.zoom + 10)) }) {
                Text("+", Modifier.semantics { contentDescription = "Agrandar" }, fontSize = 20.sp)
            }
        }
    }
}

@Composable
private fun Composer(
    uiState: ChatUiState,
    draft: String,
    onDraft: (String) -> Unit,
    actions: ChatActions
) {
    val colors = LocalAppColors.current
    val context = LocalContext.current
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        val files = uris.map { uri ->
            uri to try {
                context.contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                true
            } catch (_: SecurityException) {
                false
            } catch (_: UnsupportedOperationException) {
                false
            }
        }
        if (files.isNotEmpty()) actions.sendAttachments(files)
    }
    Row(
        Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding()
            .padding(horizontal = 6.dp, vertical = 8.dp),
        verticalAlignment = Alignment.Bottom
    ) {
        IconButton(
            onClick = { picker.launch(arrayOf("*/*")) },
            enabled = uiState.isInitialized && !uiState.isSendingAttachment,
            modifier = Modifier.padding(bottom = 4.dp)
        ) {
            if (uiState.isSendingAttachment) {
                CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
            } else {
                Icon(Icons.Filled.Add, "Adjuntar archivos", tint = colors.ink)
            }
        }
        IconButton(
            onClick = actions.sendClipboard,
            enabled = uiState.isInitialized && !uiState.isSendingAttachment,
            modifier = Modifier.padding(bottom = 4.dp).width(40.dp)
        ) { Icon(PasteIcon, "Enviar lo copiado", tint = colors.ink) }
        OutlinedTextField(
            value = draft,
            onValueChange = onDraft,
            placeholder = { Text("Escribe un mensaje", maxLines = 1) },
            shape = RoundedCornerShape(18.dp),
            maxLines = 5,
            enabled = uiState.isInitialized,
            modifier = Modifier.weight(1f)
        )
        FilledIconButton(
            onClick = {
                val text = draft.trim()
                if (text.isNotEmpty()) {
                    actions.sendText(text)
                    onDraft("")
                }
            },
            enabled = uiState.isInitialized && draft.isNotBlank(),
            colors = IconButtonDefaults.filledIconButtonColors(
                containerColor = colors.accent,
                contentColor = colors.onAccent,
                disabledContainerColor = colors.other,
                disabledContentColor = colors.muted
            ),
            modifier = Modifier.padding(start = 6.dp, bottom = 4.dp).size(48.dp)
        ) { Icon(Icons.AutoMirrored.Filled.Send, "Enviar mensaje") }
    }
}

@Composable
private fun DayHeader(day: LocalDate) {
    val today = LocalDate.now()
    val text = when (day) {
        today -> "Hoy"
        today.minusDays(1) -> "Ayer"
        else -> {
            val pattern = if (day.year == today.year) "EEEE d 'de' MMMM" else "EEEE d 'de' MMMM 'de' yyyy"
            day.format(DateTimeFormatter.ofPattern(pattern, SPANISH)).replaceFirstChar { it.titlecase(SPANISH) }
        }
    }
    Text(
        text = text,
        color = LocalAppColors.current.muted,
        fontSize = 13.sp,
        textAlign = androidx.compose.ui.text.style.TextAlign.Center,
        modifier = Modifier.fillMaxWidth().padding(top = 6.dp, bottom = 10.dp)
    )
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun MessageBubble(
    msg: MessageDto,
    parsed: ParsedMessage,
    sender: String?,
    delivery: Delivery,
    cancelled: Boolean,
    /** Several messages are being chosen: a tap anywhere on the row is for that. */
    choosing: Boolean,
    chosen: Boolean,
    onToggle: () -> Unit,
    onLongPress: () -> Unit,
    /** Its text is being selected. */
    selecting: Boolean,
    onSelectEnd: () -> Unit,
    /** How the deletion ordered on other devices goes. */
    deletion: String?,
    maxBubble: Dp,
    scale: Float,
    highlight: Highlight,
    downloadError: String?,
    anyPeerOnline: Boolean,
    images: ImageLoader,
    actions: ChatActions,
    onRead: () -> Unit,
    onOpenImage: (OpenImage) -> Unit,
    onShowInChat: (() -> Unit)?
) {
    val colors = LocalAppColors.current
    val isText = msg.kind == MessageKindDto.TEXT
    // A match inside the hidden part must be visible.
    val short = parsed.preview?.takeIf { highlight.needle.isEmpty() || parsed.countHits(highlight.needle) == 0 }

    Box(Modifier.fillMaxWidth(), contentAlignment = if (msg.isLocal) Alignment.CenterEnd else Alignment.CenterStart) {
        Box(
            // Nor from a keyboard or a screen reader can anything inside be used meanwhile.
            if (choosing) Modifier.focusProperties { canFocus = false }.clearAndSetSemantics {} else Modifier
        ) {
            Column(
                Modifier
                    .widthIn(max = maxBubble)
                    .clip(RoundedCornerShape(16.dp))
                    .background(if (msg.isLocal) colors.mine else colors.other)
                    .longPressFirst(enabled = !selecting, onLongPress)
                    .combinedClickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        // The long press belongs to the selection.
                        enabled = !selecting,
                        onLongClickLabel = "Seleccionar mensaje",
                        onLongClick = onLongPress,
                        onClick = {}
                    )
                    .padding(horizontal = 13.dp, vertical = 9.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                if (sender != null) {
                    Text(
                        sender,
                        color = colors.link,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.combinedClickable(
                            onClickLabel = "Cambiar el nombre de este equipo",
                            onLongClick = onLongPress
                        ) { actions.rename(msg.originDeviceHex) }
                    )
                }
                if (!isText) {
                    Attachment(msg, parsed.fileName.orEmpty(), scale, highlight, downloadError, anyPeerOnline, cancelled, delivery, images, actions, onLongPress, onOpenImage)
                }
                val before = remember(parsed, highlight.needle) {
                    parsed.fileName?.let { ChatSearch.find(it, highlight.needle).size } ?: 0
                }
                if (selecting) {
                    SelectionContainer {
                        MessageBlocks(parsed.blocks, scale, highlight, before, actions.openUrl)
                    }
                    SmallLink("Terminar selección", onSelectEnd)
                } else {
                    MessageBlocks(short ?: parsed.blocks, scale, highlight, before, actions.openUrl)
                }
                if (short != null && !selecting) SmallLink("Leer completo", onRead)
                if (onShowInChat != null) SmallLink("Ver en el chat", onShowInChat)
                deletion?.let { Text(it, color = colors.muted, fontSize = 12.sp) }
                Row(Modifier.align(Alignment.End), verticalAlignment = Alignment.CenterVertically) {
                    delivery.label?.let {
                        Text(it, color = if (delivery.isProblem) colors.error else colors.muted, fontSize = 12.sp)
                        Spacer(Modifier.width(8.dp))
                    }
                    if (delivery.canRetry) {
                        SmallLink("Reintentar", { actions.resend(msg.blake3Hex) })
                        Spacer(Modifier.width(8.dp))
                    }
                    Text(
                        text = remember(msg.createdAtMs) { formatTime(msg.createdAtMs) },
                        color = colors.muted,
                        fontSize = 12.sp
                    )
                }
            }
        }
        if (choosing) {
            // Over everything, so a tap never reaches a link, a picture or a button.
            val label = parsed.fileName ?: msg.text.orEmpty().take(120)
            Box(
                Modifier
                    .matchParentSize()
                    .clip(RoundedCornerShape(12.dp))
                    .background(if (chosen) colors.accent.copy(alpha = 0.22f) else Color.Transparent)
                    .toggleable(chosen, role = Role.Checkbox) { onToggle() }
                    .semantics { contentDescription = label }
            )
        }
    }
}

@Composable
private fun Attachment(
    msg: MessageDto,
    name: String,
    scale: Float,
    highlight: Highlight,
    downloadError: String?,
    anyPeerOnline: Boolean,
    cancelled: Boolean,
    delivery: Delivery,
    images: ImageLoader,
    actions: ChatActions,
    onLongClick: () -> Unit,
    onOpenImage: (OpenImage) -> Unit
) {
    val colors = LocalAppColors.current
    val hash = msg.blake3Hex
    val available = msg.blobState is BlobStateDto.Available
    val locator = msg.localLocator?.takeIf { available && it.isNotBlank() }

    if (locator != null && hash != null && ImageLoader.looksLikeImage(name, msg.sizeBytes)) {
        Thumbnail(images, hash, locator, name, onLongClick) { onOpenImage(OpenImage(locator, name, msg.mimeType)) }
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(
            Modifier.size(width = 42.dp, height = 46.dp).background(colors.accent, RoundedCornerShape(8.dp)),
            contentAlignment = Alignment.Center
        ) {
            val extension = name.substringAfterLast('.', "").takeIf { it.length in 1..4 } ?: "···"
            Text(extension.uppercase(Locale.ROOT), color = colors.onAccent, fontSize = 12.sp, fontWeight = FontWeight.Bold)
        }
        Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f, fill = false)) {
            FileName(name, scale, highlight)
            Text(
                msg.sizeBytes?.let(::formatByteSize) ?: "Tamaño desconocido",
                color = colors.muted,
                fontSize = 13.sp
            )
        }
        if (ApkInstall.isOffered(msg)) {
            TextButton(onClick = { actions.installApk(msg.msgId) }) { Text("Instalar") }
        } else if (locator != null && !ApkInstall.isApk(msg)) {
            TextButton(onClick = { actions.openFile(locator, name, msg.mimeType) }) { Text("Abrir") }
        }
    }

    if (delivery is Delivery.Uploading) {
        Progress("Enviando", delivery.sent, delivery.total) { hash?.let(actions.cancelTransfer) }
        return
    }
    if (cancelled && !available) {
        Text("Descarga cancelada", color = colors.muted, fontSize = 14.sp)
        RetryButton("Reintentar descarga", hash, actions.retryDownload)
        return
    }
    // A failure replaces the progress bar, which would look like it is still advancing.
    if (downloadError != null && !available) {
        DownloadProblem(downloadError, "Reintentar", hash, actions.retryDownload)
        return
    }
    when (val state = msg.blobState) {
        is BlobStateDto.Available -> if (locator == null) {
            Text("Disponible en Descargas", color = colors.muted, fontSize = 13.sp)
        }
        is BlobStateDto.Partial -> {
            val label = if (anyPeerOnline) "Descargando" else "En pausa, sin conexión"
            Progress(label, state.receivedBytes, state.totalBytes) { hash?.let(actions.cancelTransfer) }
        }
        is BlobStateDto.Pending, null -> {
            Text("Pendiente de descarga", color = colors.muted, fontSize = 13.sp)
            RetryButton("Reintentar descarga", hash, actions.retryDownload)
        }
        is BlobStateDto.UnavailableAtSource ->
            DownloadProblem("Archivo no disponible en el origen", "Reintentar descarga", hash, actions.retryDownload)
        is BlobStateDto.SourceChanged -> DownloadProblem(
            "El archivo original cambió después de enviarse. Pide que lo envíen otra vez.",
            "Reintentar descarga",
            hash,
            actions.retryDownload
        )
    }
}

@Composable
private fun Progress(label: String, done: ULong, total: ULong, onCancel: () -> Unit) {
    val fraction = (done.toDouble() / total.toDouble().coerceAtLeast(1.0)).toFloat().coerceIn(0f, 1f)
    LinearProgressIndicator(progress = { fraction }, modifier = Modifier.fillMaxWidth())
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text(
            "$label: ${formatByteSize(done)} de ${formatByteSize(total)}",
            color = LocalAppColors.current.ink,
            fontSize = 13.sp,
            modifier = Modifier.weight(1f)
        )
        SmallLink("Cancelar", onCancel)
    }
}

@Composable
private fun FileName(name: String, scale: Float, highlight: Highlight) {
    val block = remember(name) {
        com.transferencialocal.Block(
            com.transferencialocal.BlockKind.Paragraph,
            name,
            listOf(com.transferencialocal.Span(0, name.length, com.transferencialocal.TextLook(bold = true), null))
        )
    }
    MessageBlocks(listOf(block), scale, highlight, 0) {}
}

@Composable
private fun DownloadProblem(text: String, button: String, hash: String?, onRetry: (String) -> Unit) {
    Text(text, color = LocalAppColors.current.error, fontSize = 14.sp)
    RetryButton(button, hash, onRetry)
}

@Composable
private fun RetryButton(label: String, hash: String?, onRetry: (String) -> Unit) {
    if (hash.isNullOrBlank()) return
    OutlinedButton(onClick = { onRetry(hash) }, contentPadding = PaddingValues(horizontal = 14.dp)) {
        Icon(Icons.Filled.Refresh, null, Modifier.size(16.dp))
        Spacer(Modifier.width(6.dp))
        Text(label)
    }
}

/** Whole message in a comfortable column, where any part can be selected. */
@Composable
private fun Reader(
    msg: MessageDto,
    parsed: ParsedMessage,
    appearance: Appearance,
    actions: ChatActions,
    onClose: () -> Unit
) {
    BackHandler(onBack = onClose)
    FullScreen(
        title = "Mensaje completo",
        onClose = onClose,
        action = { TextButton(onClick = rememberCopy(msg.text.orEmpty(), "Copiado")) { Text("Copiar todo") } }
    ) { modifier ->
        Box(
            modifier
                .fillMaxSize()
                .background(LocalAppColors.current.bg)
                .readingZoom(appearance, actions.setAppearance)
                .verticalScroll(rememberScrollState()),
            contentAlignment = Alignment.TopCenter
        ) {
            SelectionContainer(
                Modifier.widthIn(max = (640 * appearance.zoom / 100).dp).fillMaxWidth().padding(20.dp)
            ) {
                MessageBlocks(parsed.blocks, appearance.zoom / 100f * 1.05f, Highlight.NONE, 0, actions.openUrl)
            }
        }
    }
}

private val SPANISH: Locale = Locale.forLanguageTag("es")

private fun localDay(ms: ULong): LocalDate =
    Instant.ofEpochMilli(safeMillis(ms)).atZone(ZoneId.systemDefault()).toLocalDate()

private fun formatTime(ms: ULong): String =
    DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(safeMillis(ms)))

/** The date comes from another device: an absurd one must not break the chat. */
private fun safeMillis(ms: ULong): Long = ms.coerceAtMost(253_402_300_799_000u).toLong()

internal fun formatByteSize(bytes: ULong): String {
    val value = bytes.toDouble()
    return when {
        value < 1024.0 -> "${bytes} B"
        value < 1024.0 * 1024.0 -> String.format(Locale.US, "%.1f KiB", value / 1024.0)
        value < 1024.0 * 1024.0 * 1024.0 -> String.format(
            Locale.US,
            "%.1f MiB",
            value / (1024.0 * 1024.0)
        )
        else -> String.format(Locale.US, "%.2f GiB", value / (1024.0 * 1024.0 * 1024.0))
    }
}
