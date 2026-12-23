package com.transferencialocal.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.transferencialocal.Block
import com.transferencialocal.BlockKind
import com.transferencialocal.ChatSearch
import com.transferencialocal.ui.theme.AppColors
import com.transferencialocal.ui.theme.LocalAppColors

private const val BASE_SP = 15.5f
private val HIT = Color(0xffffe066)
private val CURRENT_HIT = Color(0xffff9f43)
private val HIT_INK = Color(0xff1b1b1b)

/** Search in progress over a message. [current] is the selected match inside it, if any. */
data class Highlight(val needle: String, val current: Int?) {
    companion object {
        val NONE = Highlight("", null)
    }
}

private fun annotate(
    block: Block,
    colors: AppColors,
    hits: List<IntRange>,
    currentInBlock: Int?,
    onOpenUrl: (String) -> Unit
): AnnotatedString = buildAnnotatedString {
    append(block.text)
    for (span in block.spans) {
        val link = span.link
        if (link != null) {
            addLink(
                LinkAnnotation.Clickable(
                    tag = "http_url",
                    styles = TextLinkStyles(
                        SpanStyle(color = colors.link, textDecoration = TextDecoration.Underline)
                    ),
                    linkInteractionListener = { onOpenUrl(link) }
                ),
                span.start,
                span.end
            )
        }
        if (span.look.bold || span.look.italic || span.look.code) {
            val inline = span.look.code && block.kind != BlockKind.Code
            addStyle(
                SpanStyle(
                    fontWeight = if (span.look.bold) FontWeight.Bold else null,
                    fontStyle = if (span.look.italic) FontStyle.Italic else null,
                    fontFamily = if (span.look.code) FontFamily.Monospace else null,
                    background = if (inline) colors.code else Color.Unspecified
                ),
                span.start,
                span.end
            )
        }
    }
    hits.forEachIndexed { n, range ->
        addStyle(
            SpanStyle(color = HIT_INK, background = if (n == currentInBlock) CURRENT_HIT else HIT),
            range.first,
            range.last + 1
        )
    }
}

/** A single block of text; brings its selected match into view. */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun BlockText(
    block: Block,
    scale: Float,
    highlight: Highlight,
    firstHit: Int,
    onOpenUrl: (String) -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = LocalAppColors.current
    val hits = remember(block, highlight.needle) { ChatSearch.find(block.text, highlight.needle) }
    val current = highlight.current?.minus(firstHit)?.takeIf { it in hits.indices }
    val text = remember(block, colors, hits, current, onOpenUrl) {
        annotate(block, colors, hits, current, onOpenUrl)
    }
    val factor = when (val k = block.kind) {
        is BlockKind.Heading -> when (k.level) {
            1 -> 1.3f
            2 -> 1.18f
            else -> 1.06f
        }
        BlockKind.Code -> 0.9f
        else -> 1f
    }
    val size = BASE_SP * scale * factor
    val requester = remember { BringIntoViewRequester() }
    var layout by remember { mutableStateOf<TextLayoutResult?>(null) }
    if (current != null) {
        LaunchedEffect(current, hits, layout) {
            val position = hits[current].first
            layout?.takeIf { position < it.layoutInput.text.length }?.let {
                // Some air around it, so the match does not end up under the edge.
                requester.bringIntoView(it.getBoundingBox(position).inflate(160f))
            }
        }
    }
    Text(
        text = text,
        color = if (block.kind == BlockKind.Quote) colors.muted else colors.ink,
        style = TextStyle(
            fontSize = size.sp,
            lineHeight = (size * 1.35f).sp,
            fontWeight = if (block.kind is BlockKind.Heading) FontWeight.Bold else FontWeight.Normal
        ),
        onTextLayout = { layout = it },
        modifier = modifier.bringIntoViewRequester(requester)
    )
}

/** Message text with its formats. [hitsBefore] counts the matches in the file name above it. */
@Composable
fun MessageBlocks(
    blocks: List<Block>,
    scale: Float,
    highlight: Highlight,
    hitsBefore: Int,
    onOpenUrl: (String) -> Unit
) {
    val colors = LocalAppColors.current
    val firstHits = remember(blocks, highlight.needle, hitsBefore) {
        var total = hitsBefore
        blocks.map { b -> total.also { total += ChatSearch.find(b.text, highlight.needle).size } }
    }
    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
        blocks.forEachIndexed { index, block ->
            val text: @Composable (Modifier) -> Unit = { modifier ->
                BlockText(block, scale, highlight, firstHits[index], onOpenUrl, modifier)
            }
            when (val kind = block.kind) {
                BlockKind.Gap -> Spacer(Modifier.height((6 * scale).dp))
                BlockKind.Paragraph, is BlockKind.Heading -> text(Modifier)
                is BlockKind.Bullet -> ListRow("•", kind.indent, scale, text)
                is BlockKind.Numbered -> ListRow(kind.label, kind.indent, scale, text)
                BlockKind.Quote -> Row(Modifier.height(IntrinsicSize.Min)) {
                    Spacer(
                        Modifier
                            .padding(start = 2.dp, end = 9.dp)
                            .width(2.dp)
                            .fillMaxHeight()
                            .background(colors.muted)
                    )
                    text(Modifier)
                }
                BlockKind.Code -> Column(
                    Modifier
                        .clip(RoundedCornerShape(8.dp))
                        .background(colors.code)
                        .padding(horizontal = 10.dp, vertical = 7.dp),
                    horizontalAlignment = Alignment.End
                ) {
                    text(Modifier.align(Alignment.Start))
                    SmallLink("Copiar código", rememberCopy(block.text, "Código copiado"))
                }
            }
        }
    }
}

@Composable
private fun ListRow(mark: String, indent: Int, scale: Float, text: @Composable (Modifier) -> Unit) {
    val size = BASE_SP * scale
    Row(Modifier.padding(start = (2 + indent * 16).dp)) {
        Text(
            text = mark,
            color = LocalAppColors.current.ink,
            style = TextStyle(fontSize = size.sp, lineHeight = (size * 1.35f).sp)
        )
        Spacer(Modifier.width(7.dp))
        text(Modifier)
    }
}
