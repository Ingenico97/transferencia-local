package com.transferencialocal.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.dp
import com.transferencialocal.ImageLoader
import com.transferencialocal.ui.theme.LocalAppColors

data class OpenImage(val locator: String, val name: String, val mimeType: String?)

/** Small version of an image inside a bubble; shows nothing if the file is not a valid image. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun Thumbnail(
    images: ImageLoader,
    hash: String,
    locator: String,
    name: String,
    onLongClick: () -> Unit,
    onOpen: () -> Unit
) {
    var image by remember(hash) { mutableStateOf(images.cachedThumb(hash)) }
    var failed by remember(hash) { mutableStateOf(images.hasFailed(hash)) }
    LaunchedEffect(hash, locator) {
        if (image == null && !failed) {
            image = images.thumb(hash, locator)
            failed = image == null
        }
    }
    val shown = image
    if (shown != null) {
        Image(
            bitmap = shown,
            contentDescription = "Ver imagen $name",
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .heightIn(max = 280.dp)
                .clip(RoundedCornerShape(10.dp))
                .combinedClickable(onLongClick = onLongClick, onClick = onOpen)
        )
    } else if (!failed) {
        Box(
            Modifier
                .size(width = 200.dp, height = 170.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(LocalAppColors.current.code)
        )
    }
}

/** Whole image: two fingers or a double tap to zoom, one finger to move. */
@Composable
fun ImageViewer(images: ImageLoader, open: OpenImage, onCopy: () -> Unit, onOpenFile: () -> Unit, onClose: () -> Unit) {
    BackHandler(onBack = onClose)
    val colors = LocalAppColors.current
    var image by remember(open) { mutableStateOf<ImageBitmap?>(null) }
    var failed by remember(open) { mutableStateOf(false) }
    LaunchedEffect(open) {
        image = images.full(open.locator)
        failed = image == null
    }

    FullScreen(
        title = open.name,
        onClose = onClose,
        action = {
            TextButton(onClick = onCopy) { Text("Copiar") }
            TextButton(onClick = onOpenFile) { Text("Abrir") }
        }
    ) { modifier ->
        var zoom by remember(open) { mutableFloatStateOf(1f) }
        var offset by remember(open) { mutableStateOf(Offset.Zero) }
        var area by remember { mutableStateOf(Size.Zero) }

        fun move(newZoom: Float, focus: Offset, pan: Offset) {
            val shown = image ?: return
            val target = newZoom.coerceIn(1f, 8f)
            // The point under the fingers stays under the fingers.
            val center = Offset(area.width / 2, area.height / 2)
            val moved = (offset - (focus - center)) * (target / zoom) + (focus - center) + pan
            val fit = minOf(area.width / shown.width, area.height / shown.height)
            val maxX = ((shown.width * fit * target - area.width) / 2).coerceAtLeast(0f)
            val maxY = ((shown.height * fit * target - area.height) / 2).coerceAtLeast(0f)
            zoom = target
            offset = Offset(moved.x.coerceIn(-maxX, maxX), moved.y.coerceIn(-maxY, maxY))
        }

        Box(
            modifier
                .fillMaxSize()
                .background(colors.code)
                .clipToBounds()
                .onSizeChanged { area = Size(it.width.toFloat(), it.height.toFloat()) }
                .pointerInput(open) {
                    detectTransformGestures { focus, pan, change, _ -> move(zoom * change, focus, pan) }
                }
                .pointerInput(open) {
                    detectTapGestures(onDoubleTap = { move(if (zoom > 1f) 1f else 2.5f, it, Offset.Zero) })
                },
            contentAlignment = Alignment.Center
        ) {
            val shown = image
            when {
                shown != null -> Image(
                    bitmap = shown,
                    contentDescription = open.name,
                    contentScale = ContentScale.Fit,
                    modifier = Modifier
                        .fillMaxSize()
                        .graphicsLayer {
                            scaleX = zoom
                            scaleY = zoom
                            translationX = offset.x
                            translationY = offset.y
                        }
                )
                failed -> Text("No se pudo mostrar la imagen.", Modifier.padding(24.dp), color = colors.ink)
                else -> CircularProgressIndicator()
            }
        }
    }
}
