// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.media3.common.C
import androidx.media3.common.Player
import androidx.media3.session.MediaController
import kotlinx.coroutines.delay
import java.util.Locale

/**
 * 06 tokens the interim screens already use; the full set (font, type scale, user accent)
 * comes with the design pass (M7, D49).
 */
object Tokens {
    /** The default accent: only for progress, the active speed, selection, focus. */
    val accent = Color(0xFFE8559A)
    val secondary = Color(0xFF8A8A8A)
    val track = Color(0xFF2C2C2C)
}

/** What the player views show, read from the Media3 session (the notification's source). */
data class NowPlaying(
    val title: String,
    val podcast: String,
    val playing: Boolean,
    val buffering: Boolean,
    val positionMs: Long,
    /** [C.TIME_UNSET] while unknown. */
    val durationMs: Long,
    val speed: Float,
)

/** The session's current item, kept up to date (4 Hz while playing); null when nothing is loaded. */
@Composable
fun rememberNowPlaying(controller: MediaController?): NowPlaying? {
    var state by remember { mutableStateOf<NowPlaying?>(null) }
    var version by remember { mutableStateOf(0) }

    fun read(c: MediaController): NowPlaying? {
        val item = c.currentMediaItem ?: return null
        val meta = item.mediaMetadata
        return NowPlaying(
            title = meta.title?.toString().orEmpty(),
            podcast = meta.artist?.toString().orEmpty(),
            playing = c.playWhenReady && c.playbackState != Player.STATE_ENDED,
            buffering = c.playbackState == Player.STATE_BUFFERING,
            positionMs = c.currentPosition,
            durationMs = c.duration,
            speed = c.playbackParameters.speed,
        )
    }
    DisposableEffect(controller) {
        val c = controller
        val listener =
            object : Player.Listener {
                override fun onEvents(
                    player: Player,
                    events: Player.Events,
                ) {
                    version++
                }
            }
        c?.addListener(listener)
        onDispose { c?.removeListener(listener) }
    }
    LaunchedEffect(controller, version) {
        val c = controller ?: return@LaunchedEffect
        state = read(c)
        // The position moves on its own while playing: read it a few times a second.
        while (c.isPlaying) {
            delay(250)
            state = read(c)
        }
    }
    return state
}

/** 06 `MiniPlayer`: a one-line strip under every screen, no card. Tap opens now playing. */
@Composable
fun MiniPlayer(
    now: NowPlaying,
    controller: MediaController,
    style: TextStyle,
    onOpen: () -> Unit,
) {
    Column(Modifier.fillMaxWidth().background(Color.Black)) {
        ProgressLine(now, Modifier.fillMaxWidth().height(2.dp))
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(
                Modifier
                    .weight(1f)
                    .clickable(onClick = onOpen)
                    .padding(start = 20.dp, top = 8.dp, bottom = 8.dp),
            ) {
                BasicText(
                    now.title,
                    style = style,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                BasicText(
                    listOf(now.podcast, formatClock(now.positionMs))
                        .filter { it.isNotEmpty() }
                        .joinToString(stringResource(R.string.list_separator)),
                    style = style.copy(color = Tokens.secondary, fontSize = 12.sp),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            PlayPause(now, controller, target = 64.dp, glyph = 32.dp)
        }
    }
}

/** 06 now playing (interim: no artwork until M4, no design pass until M7). */
@Composable
fun NowPlayingScreen(
    now: NowPlaying?,
    controller: MediaController?,
    style: TextStyle,
) {
    if (now == null || controller == null) {
        BasicText(stringResource(R.string.player_nothing), style = style)
        return
    }
    Column(Modifier.fillMaxSize().padding(end = 20.dp)) {
        BasicText(now.podcast, style = style.copy(color = Tokens.secondary, fontSize = 15.sp))
        Spacer(Modifier.height(8.dp))
        BasicText(now.title, style = style.copy(fontSize = 28.sp))
        // Artwork goes here (M4); the controls stay in the bottom third, in thumb reach (06).
        Spacer(Modifier.weight(1f))
        SeekBar(now, controller)
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            val meta = style.copy(color = Tokens.secondary, fontSize = 12.sp)
            BasicText(formatClock(now.positionMs), style = meta)
            val left = if (now.durationMs == C.TIME_UNSET) null else (now.durationMs - now.positionMs).coerceAtLeast(0)
            BasicText(left?.let { "−" + formatClock(it) }.orEmpty(), style = meta)
        }
        Spacer(Modifier.height(32.dp))
        // Controls row spans the width, targets touching (06).
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
            Control(stringResource(R.string.player_back), 80.dp, { controller.seekBack() }) { drawSkip(back = true) }
            PlayPause(now, controller, target = 96.dp, glyph = 56.dp)
            Control(stringResource(R.string.player_forward), 80.dp, { controller.seekForward() }) { drawSkip(back = false) }
        }
        Spacer(Modifier.height(16.dp))
        SpeedControl(now.speed, style) { controller.setPlaybackSpeed(it) }
        Spacer(Modifier.height(24.dp))
    }
}

/** 06 `ProgressLine`: 2 dp, accent over a dark track. */
@Composable
private fun ProgressLine(
    now: NowPlaying,
    modifier: Modifier,
) {
    val fraction = fraction(now)
    Canvas(modifier) {
        drawRect(Tokens.track)
        drawRect(Tokens.accent, size = size.copy(width = size.width * fraction))
    }
}

/** The progress line with a 48 dp touch strip: tap or drag to seek. */
@Composable
private fun SeekBar(
    now: NowPlaying,
    controller: MediaController,
) {
    val duration = now.durationMs
    val seekable = duration != C.TIME_UNSET && duration > 0
    var dragged by remember { mutableStateOf<Float?>(null) }
    val shown = dragged ?: fraction(now)
    val description = stringResource(R.string.player_seek)
    Box(
        Modifier
            .fillMaxWidth()
            .height(48.dp)
            .semantics { contentDescription = description }
            .pointerInput(seekable, duration) {
                if (!seekable) return@pointerInput
                detectTapGestures { offset -> controller.seekTo((offset.x / size.width * duration).toLong()) }
            }.pointerInput(seekable, duration) {
                if (!seekable) return@pointerInput
                detectHorizontalDragGestures(
                    onDragEnd = {
                        dragged?.let { controller.seekTo((it * duration).toLong()) }
                        dragged = null
                    },
                    onDragCancel = { dragged = null },
                ) { change, _ ->
                    dragged = (change.position.x / size.width).coerceIn(0f, 1f)
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.fillMaxWidth().height(2.dp)) {
            drawRect(Tokens.track)
            drawRect(Tokens.accent, size = size.copy(width = size.width * shown))
        }
    }
}

/** 06 `SpeedControl`: the speed in accent, −/+ in 0.1x steps across 0.5–3.0x. */
@Composable
private fun SpeedControl(
    speed: Float,
    style: TextStyle,
    set: (Float) -> Unit,
) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
        val step = { delta: Float -> set((Math.round((speed + delta) * 10) / 10f).coerceIn(0.5f, 3.0f)) }
        Control(stringResource(R.string.player_slower), 64.dp, { step(-0.1f) }) { drawMinus() }
        BasicText(
            stringResource(R.string.player_speed, speed),
            style = style.copy(color = Tokens.accent, fontSize = 19.sp),
            modifier = Modifier.padding(horizontal = 16.dp),
        )
        Control(stringResource(R.string.player_faster), 64.dp, { step(0.1f) }) { drawPlus() }
    }
}

@Composable
private fun PlayPause(
    now: NowPlaying,
    controller: MediaController,
    target: Dp,
    glyph: Dp,
) {
    val label = stringResource(if (now.playing) R.string.player_pause else R.string.player_play)
    Control(label, target, { if (now.playing) controller.pause() else controller.play() }, glyph) {
        if (now.playing) drawPause() else drawPlay()
    }
}

/** A glyph in a touch target, no background or circle (06). */
@Composable
private fun Control(
    label: String,
    target: Dp,
    onClick: () -> Unit,
    glyph: Dp = target * 0.55f,
    draw: DrawScope.() -> Unit,
) {
    Box(
        Modifier
            .size(target)
            .clickable(onClickLabel = label, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.size(glyph), onDraw = draw)
    }
}

private fun DrawScope.drawPlay() {
    val p =
        Path().apply {
            moveTo(size.width * 0.15f, 0f)
            lineTo(size.width * 0.95f, size.height / 2)
            lineTo(size.width * 0.15f, size.height)
            close()
        }
    drawPath(p, Color.White)
}

private fun DrawScope.drawPause() {
    val bar = size.width * 0.28f
    drawRect(Color.White, topLeft = Offset(size.width * 0.12f, 0f), size = size.copy(width = bar))
    drawRect(Color.White, topLeft = Offset(size.width * 0.60f, 0f), size = size.copy(width = bar))
}

/** Two arrowheads pointing back or forward. */
private fun DrawScope.drawSkip(back: Boolean) {
    fun head(from: Float) {
        val w = size.width / 2
        val x0 = if (back) from + w else from
        val x1 = if (back) from else from + w
        drawPath(
            Path().apply {
                moveTo(x0, size.height * 0.15f)
                lineTo(x1, size.height / 2)
                lineTo(x0, size.height * 0.85f)
                close()
            },
            Color.White,
        )
    }
    head(0f)
    head(size.width / 2)
}

private fun DrawScope.drawMinus() {
    drawRect(Color.White, topLeft = Offset(0f, size.height * 0.45f), size = size.copy(height = size.height * 0.1f))
}

private fun DrawScope.drawPlus() {
    drawMinus()
    drawRect(Color.White, topLeft = Offset(size.width * 0.45f, 0f), size = size.copy(width = size.width * 0.1f))
}

private fun fraction(now: NowPlaying): Float =
    if (now.durationMs == C.TIME_UNSET || now.durationMs <= 0) {
        0f
    } else {
        (now.positionMs.toFloat() / now.durationMs).coerceIn(0f, 1f)
    }

/** `m:ss` or `h:mm:ss`. */
fun formatClock(ms: Long): String {
    val total = (ms.coerceAtLeast(0) / 1000)
    val h = total / 3600
    val m = total % 3600 / 60
    val s = total % 60
    return if (h > 0) String.format(Locale.ROOT, "%d:%02d:%02d", h, m, s) else String.format(Locale.ROOT, "%d:%02d", m, s)
}
