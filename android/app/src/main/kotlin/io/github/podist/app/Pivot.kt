// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.database.ContentObserver
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.PagerState
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import kotlin.math.floor
import kotlin.math.roundToInt

/**
 * Whether the system's "remove animations" is on (06: then crossfades only, no tilt);
 * follows the setting while shown.
 */
@Composable
fun animationsOff(): Boolean {
    val resolver = LocalContext.current.contentResolver

    fun read() = Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f
    var off by remember(resolver) { mutableStateOf(read()) }
    DisposableEffect(resolver) {
        val observer =
            object : ContentObserver(Handler(Looper.getMainLooper())) {
                override fun onChange(selfChange: Boolean) {
                    off = read()
                }
            }
        resolver.registerContentObserver(Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE), false, observer)
        onDispose { resolver.unregisterContentObserver(observer) }
    }
    return off
}

/**
 * 06 `PivotScreen`: a row of lowercase [labels] over swipeable pages. Tapping a label goes
 * to its page. The header follows the swipe from label to label, so it travels less than
 * the content (the parallax), and runs on past the right edge.
 */
@Composable
fun PivotScreen(
    labels: List<String>,
    state: PagerState,
    modifier: Modifier = Modifier,
    page: @Composable (Int) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val still = animationsOff()
    Column(modifier) {
        PivotHeader(labels, state) {
            scope.launch { if (still) state.scrollToPage(it) else state.animateScrollToPage(it) }
        }
        HorizontalPager(state, Modifier.fillMaxWidth().weight(1f), key = { it }) { page(it) }
    }
}

/** 06 `PivotHeader`. Positions are worked out in layout, so a swipe only re-places it. */
@Composable
private fun PivotHeader(
    labels: List<String>,
    state: PagerState,
    select: (Int) -> Unit,
) {
    val gap = with(LocalDensity.current) { 24.dp.roundToPx() }
    val margin = with(LocalDensity.current) { Space.margin.roundToPx() }
    Layout(
        content = {
            labels.forEachIndexed { i, label ->
                BasicText(
                    label,
                    style = Type.display.copy(color = if (i == state.currentPage) Palette.primary else Palette.secondary),
                    maxLines = 1,
                    softWrap = false,
                    modifier = Modifier.clickable { select(i) },
                )
            }
        },
        modifier = Modifier.fillMaxWidth().clipToBounds(),
    ) { measurables, constraints ->
        val placeables = measurables.map { it.measure(Constraints()) }
        val starts = placeables.runningFold(0) { x, p -> x + p.width + gap }
        val at = (state.currentPage + state.currentPageOffsetFraction).coerceIn(0f, (labels.size - 1).toFloat())
        val i = floor(at).toInt()
        val next = (i + 1).coerceAtMost(labels.size - 1)
        val offset = starts[i] + (starts[next] - starts[i]) * (at - i)
        layout(constraints.maxWidth, placeables.maxOf { it.height }) {
            placeables.forEachIndexed { k, p -> p.placeRelative(margin + starts[k] - offset.roundToInt(), 0) }
        }
    }
}

/**
 * 06 tilt on press: the item shrinks to 0.97 and tilts toward the touch point (at most 6°)
 * over 120 ms, then [onClick]. No tilt when animations are off.
 */
fun Modifier.tiltPressable(
    onClickLabel: String? = null,
    onClick: () -> Unit,
): Modifier =
    composed {
        val source = remember { MutableInteractionSource() }
        var pressed by remember { mutableStateOf(false) }
        var at by remember { mutableStateOf(Offset.Zero) }
        LaunchedEffect(source) {
            source.interactions.collect {
                when (it) {
                    is PressInteraction.Press -> {
                        at = it.pressPosition
                        pressed = true
                    }
                    is PressInteraction.Release, is PressInteraction.Cancel -> pressed = false
                }
            }
        }
        val off = animationsOff()
        val amount by animateFloatAsState(if (pressed && !off) 1f else 0f, tween(TILT_MS), label = "tilt")
        var size by remember { mutableStateOf(IntSize.Zero) }
        this
            .onSizeChanged { size = it }
            .graphicsLayer {
                val scale = 1f - (1f - PRESSED_SCALE) * amount
                scaleX = scale
                scaleY = scale
                if (size.width > 0 && size.height > 0) {
                    // -1..1 from the center; the pressed side goes in.
                    val dx = (at.x / size.width - 0.5f) * 2f
                    val dy = (at.y / size.height - 0.5f) * 2f
                    rotationY = dx * MAX_TILT * amount
                    rotationX = -dy * MAX_TILT * amount
                }
                cameraDistance = CAMERA * density
            }.clickable(interactionSource = source, indication = null, onClickLabel = onClickLabel, onClick = onClick)
    }

private const val TILT_MS = 120
private const val PRESSED_SCALE = 0.97f
private const val MAX_TILT = 6f
private const val CAMERA = 12f
