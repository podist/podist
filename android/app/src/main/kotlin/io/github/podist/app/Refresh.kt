// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp

/** How far to pull before letting go refreshes. */
private val PULL_TO_REFRESH = 64.dp

/**
 * Pull down from the top to refresh (D66): the content follows the finger (at half speed)
 * past the top of the list, and letting go after [PULL_TO_REFRESH] calls [onRefresh].
 */
fun Modifier.pullToRefresh(onRefresh: () -> Unit): Modifier =
    composed {
        val threshold = with(LocalDensity.current) { PULL_TO_REFRESH.toPx() }
        // Changed synchronously in the scroll callbacks, never below 0 (a launched update
        // could apply a stale step and leave the content shifted up).
        var pull by remember { mutableFloatStateOf(0f) }
        val refresh by rememberUpdatedState(onRefresh)
        val connection =
            remember {
                object : NestedScrollConnection {
                    override fun onPreScroll(
                        available: Offset,
                        source: NestedScrollSource,
                    ): Offset {
                        // Pushing back up first undoes the pull.
                        if (available.y < 0 && pull > 0) {
                            val used = maxOf(available.y, -pull * 2)
                            pull = (pull + used / 2).coerceAtLeast(0f)
                            return Offset(0f, used)
                        }
                        return Offset.Zero
                    }

                    override fun onPostScroll(
                        consumed: Offset,
                        available: Offset,
                        source: NestedScrollSource,
                    ): Offset {
                        // What the list couldn't scroll at its top, from a finger.
                        if (available.y > 0 && source == NestedScrollSource.UserInput) {
                            pull += available.y / 2
                            return Offset(0f, available.y)
                        }
                        return Offset.Zero
                    }

                    override suspend fun onPreFling(available: Velocity): Velocity {
                        if (pull == 0f) return Velocity.Zero
                        if (pull >= threshold) refresh()
                        animate(pull, 0f, animationSpec = tween(SETTLE_MS)) { value, _ -> pull = value }
                        return available
                    }
                }
            }
        this
            .nestedScroll(connection)
            .graphicsLayer { translationY = pull }
    }

private const val SETTLE_MS = 200

/**
 * Something is under way (06's skip feedback aside, the one busy sign): five accent dots
 * that rush in from the left, bunch up in the middle and rush out right, like Windows
 * Phone's progress dots. Animations off: a still row of dots.
 */
@Composable
fun ProgressDots(modifier: Modifier = Modifier) {
    val color = accent
    val still = animationsOff()
    val time by rememberInfiniteTransition(label = "dots").animateFloat(
        0f,
        1f,
        infiniteRepeatable(tween(CYCLE_MS, easing = LinearEasing), RepeatMode.Restart),
        label = "dots",
    )
    Canvas(modifier.fillMaxWidth().height(DOT * 2)) {
        val r = DOT.toPx() / 2
        for (i in 0 until DOTS) {
            val x =
                if (still) {
                    size.width / 2 + (i - DOTS / 2) * r * 4
                } else {
                    size.width * dotAt(time - i * STAGGER)
                }
            if (x in 0f..size.width) drawCircle(color, r, Offset(x, size.height / 2))
        }
    }
}

/** Where a dot is (0..1 across) at `t` of its cycle: fast in, slow through, fast out. */
private fun dotAt(t: Float): Float {
    val p = ((t % 1f) + 1f) % 1f
    return when {
        p < IN -> {
            val q = p / IN
            MID_START * (1 - (1 - q) * (1 - q))
        }
        p < OUT -> MID_START + (MID_END - MID_START) * (p - IN) / (OUT - IN)
        else -> {
            val q = (p - OUT) / (1 - OUT)
            MID_END + (1 + DOT_EXIT - MID_END) * q * q
        }
    }
}

private val DOT = 4.dp
private const val DOTS = 5
private const val CYCLE_MS = 2400
private const val STAGGER = 0.06f
private const val IN = 0.3f
private const val OUT = 0.65f
private const val MID_START = 0.42f
private const val MID_END = 0.58f
private const val DOT_EXIT = 0.05f
