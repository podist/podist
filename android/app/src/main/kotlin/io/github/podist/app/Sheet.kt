// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

/**
 * Now playing as a sheet over the screen (D71, the user 2026-12-14): it slides up from the
 * mini player when [open] turns true and back down when it turns false, and a drag down
 * follows the finger; let go past a quarter of the way (or flung down) and [onClose] runs,
 * otherwise it springs back. Animations off: it simply appears and goes.
 */
@Composable
fun PlayerSheet(
    open: Boolean,
    onClose: () -> Unit,
    content: @Composable () -> Unit,
) {
    // 0 open, 1 closed (fully below).
    val offset = remember { Animatable(1f) }
    var shown by remember { mutableStateOf(false) }
    val still = animationsOff()
    val close by rememberUpdatedState(onClose)
    val isOpen by rememberUpdatedState(open)
    LaunchedEffect(open) {
        if (open) {
            shown = true
            if (still) offset.snapTo(0f) else offset.animateTo(0f, tween(SLIDE_MS))
        } else {
            // Gone at the end, also if something cut the slide short.
            try {
                if (still) offset.snapTo(1f) else offset.animateTo(1f, tween(SLIDE_MS))
            } finally {
                shown = false
            }
        }
    }
    if (!shown) return
    val scope = rememberCoroutineScope()
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val height by rememberUpdatedState(with(LocalDensity.current) { maxHeight.toPx() }.coerceAtLeast(1f))
        val flingSpeed = with(LocalDensity.current) { FLING.toPx() }

        fun settle(closing: Boolean) {
            if (closing) {
                close()
            } else {
                scope.launch { if (still) offset.snapTo(0f) else offset.animateTo(0f, tween(SLIDE_MS)) }
            }
        }
        Box(
            Modifier
                .fillMaxSize()
                .graphicsLayer { translationY = offset.value * height }
                // Takes every touch, so none reaches the screen underneath (still composed
                // for back). It only watches, consuming nothing, so its controls work as before.
                .pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } }
                .pointerInput(Unit) {
                    val velocity = VelocityTracker()
                    detectVerticalDragGestures(
                        onDragStart = { velocity.resetTracking() },
                        // Closing already: a drag doesn't hold it.
                        onDragEnd = {
                            if (isOpen) settle(offset.value > CLOSE_AT || velocity.calculateVelocity().y > flingSpeed)
                        },
                        onDragCancel = { if (isOpen) settle(false) },
                    ) { change, dy ->
                        if (!isOpen) return@detectVerticalDragGestures
                        change.consume()
                        velocity.addPosition(change.uptimeMillis, change.position)
                        scope.launch { offset.snapTo((offset.value + dy / height).coerceIn(0f, 1f)) }
                    }
                }.background(Palette.background),
        ) { content() }
    }
}

private const val SLIDE_MS = 250

/** Let go below this fraction of the way down: it closes. */
private const val CLOSE_AT = 0.25f

/** Let go moving down at least this fast (per second): a fling, it closes. */
private val FLING = 500.dp
