// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.content.ComponentName
import android.content.Context
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameMillis
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.media3.common.C
import androidx.media3.common.Player
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import io.github.podist.app.core.App
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.SkipSettings
import io.github.podist.app.playback.EXTRA_POSITION
import io.github.podist.app.playback.PlaybackService
import io.github.podist.app.playback.episodeOf
import kotlinx.coroutines.delay
import java.util.Locale
import java.util.concurrent.ExecutionException

/** What the player views show, read from the Media3 session (the notification's source). */
data class NowPlaying(
    val mediaId: String,
    val title: String,
    val podcast: String,
    val playing: Boolean,
    val buffering: Boolean,
    val positionMs: Long,
    /** [C.TIME_UNSET] while unknown. */
    val durationMs: Long,
    val speed: Float,
    /** Why playback stopped, if it failed. */
    val error: String?,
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
            mediaId = item.mediaId,
            title = meta.title?.toString().orEmpty(),
            podcast = meta.artist?.toString().orEmpty(),
            // Not after an error or the end: Media3 is idle or ended then, whatever was wanted.
            playing =
                c.playWhenReady &&
                    c.playbackState != Player.STATE_ENDED &&
                    c.playbackState != Player.STATE_IDLE,
            buffering = c.playbackState == Player.STATE_BUFFERING,
            // Not loaded yet (restored on open, D72): where it will resume.
            positionMs =
                if (c.playbackState == Player.STATE_IDLE && c.playerError == null) {
                    meta.extras?.getLong(EXTRA_POSITION, c.currentPosition) ?: c.currentPosition
                } else {
                    c.currentPosition
                },
            durationMs = c.duration,
            speed = c.playbackParameters.speed,
            error = c.playerError?.message,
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
        // The position moves on its own while playing: read it a few times a second, and
        // only while the screen draws (no frames in the background: the loop waits).
        while (c.isPlaying) {
            delay(250)
            withFrameMillis { }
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
    core: App,
    onOpen: () -> Unit,
) {
    val loading = rememberLoadingProgress(core, episodeOf(now.mediaId), now.buffering)
    val open by rememberUpdatedState(onOpen)
    Column(
        Modifier
            .fillMaxWidth()
            .background(Palette.background)
            // A swipe up opens now playing too (D71): it slides up from here.
            .pointerInput(Unit) {
                var up = 0f
                detectVerticalDragGestures(onDragStart = { up = 0f }, onDragEnd = { if (up > MINI_SWIPE.toPx()) open() }) { change, dy ->
                    change.consume()
                    up -= dy
                }
            },
    ) {
        ProgressLine(now, Modifier.fillMaxWidth().height(2.dp))
        Row(verticalAlignment = Alignment.CenterVertically) {
            // The episode's artwork, and a little taller than a list row (D67).
            val episode = episodeOf(now.mediaId)
            val px = with(LocalDensity.current) { MINI_ART.roundToPx() }
            val art = rememberArtwork(episode, px) { episode?.let { core.episodeArtwork(it, ArtworkSize.SMALL) } }
            Box(
                Modifier
                    .padding(start = Space.margin, top = 10.dp, bottom = 10.dp)
                    .size(MINI_ART)
                    .clickable(onClick = onOpen),
            ) { Artwork(art, Modifier.size(MINI_ART)) }
            Column(
                Modifier
                    .weight(1f)
                    .clickable(onClick = onOpen)
                    .padding(start = Space.rowGap, top = 10.dp, bottom = 10.dp),
            ) {
                BasicText(
                    now.title,
                    style = Type.item,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                // While a stream catches up with where it plays: how far it has got (D55).
                val second =
                    if (now.buffering && loading != null) {
                        listOf(loadingText(loading, now.positionMs, now.durationMs.takeIf { it != C.TIME_UNSET }))
                    } else {
                        listOf(now.podcast, formatClock(now.positionMs))
                    }
                BasicText(
                    second
                        .filter { it.isNotEmpty() }
                        .joinToString(stringResource(R.string.list_separator)),
                    style = Type.meta,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            PlayPause(now, controller, target = MINI_TARGET, glyph = 32.dp)
        }
    }
}

/** The mini player's artwork and its play/pause target (D67: taller than before). */
private val MINI_ART = 56.dp
private val MINI_TARGET = 76.dp

/** How far up a swipe on the mini player goes to open now playing. */
private val MINI_SWIPE = 24.dp

/**
 * 06 now playing (D68, the user's pick): the podcast as a ghost title bleeding off the right
 * edge, the artwork with its reflection, the episode title (opens its details) and podcast
 * (opens its page), the seek bar with the times and speed (a tap opens a picker), and circled
 * controls in thumb reach.
 */
@Composable
fun NowPlayingScreen(
    now: NowPlaying?,
    controller: MediaController?,
    style: TextStyle,
    skippedIntro: Boolean,
    core: App,
    openPodcast: (Long) -> Unit,
    /** The fixed steps to show on the skip buttons, in seconds; null with smart single tap (D98). */
    steps: Pair<Int, Int>? = null,
    openEpisode: ((Long) -> Unit)? = null,
) {
    // No controller yet (connecting, e.g. after a rotation): nothing to say.
    if (controller == null) return
    if (now == null) {
        BasicText(stringResource(R.string.player_nothing), style = style, modifier = Modifier.padding(Space.margin))
        return
    }
    var pickingSpeed by remember { mutableStateOf(false) }
    val episode = episodeOf(now.mediaId)
    val linked = { open: ((Long) -> Unit)? ->
        if (episode != null && open != null) Modifier.tiltPressable { open(episode) } else Modifier
    }
    // Decoded once at the window's short edge (stable while the layout shifts; the artwork
    // is never larger), shown smaller.
    val px = LocalWindowInfo.current.containerSize.let { minOf(it.width, it.height) }
    val art = rememberArtwork(episode, px) { episode?.let { core.episodeArtwork(it, ArtworkSize.ORIGINAL) } }
    Box(Modifier.fillMaxSize()) {
        BlurredBackdrop(art, Modifier.fillMaxSize())
        Column(Modifier.fillMaxSize().padding(bottom = 20.dp)) {
            // The top gives way first: everything below keeps its size (06), so the artwork
            // shrinks (and the ghost clips) before a long title or a large font pushes the
            // controls off the screen.
            Column(Modifier.weight(1f).clipToBounds()) {
                // Clipped by the screen's right edge, like the pivot headers. Decoration: the
                // podcast's name is read out below.
                BasicText(
                    now.podcast.lowercase(),
                    style = Type.display.copy(color = GHOST, fontSize = GHOST_SIZE),
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Clip,
                    modifier = Modifier.padding(start = Space.margin).clearAndSetSemantics {},
                )
                // Centered, standing on its reflection (D69).
                // A double tap on the artwork plays or pauses (06).
                val now1 by rememberUpdatedState(now)
                BoxWithConstraints(
                    Modifier
                        .weight(1f)
                        .fillMaxWidth()
                        .padding(horizontal = Space.margin),
                    contentAlignment = Alignment.Center,
                ) {
                    val side = minOf(maxWidth, maxHeight / (1 + REFLECTION) - 4.dp).coerceAtLeast(0.dp)
                    Box(Modifier.pointerInput(controller) { detectTapGestures(onDoubleTap = { togglePlay(now1, controller) }) }) {
                        ReflectedArtwork(art, side, Reflection.FLOOR)
                    }
                }
            }
            Column(Modifier.padding(horizontal = Space.margin)) {
                // Generous targets: both lead somewhere (D67).
                BasicText(
                    now.title,
                    style = Type.title,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = linked(openEpisode).fillMaxWidth().padding(top = 8.dp, bottom = 6.dp),
                )
                Box(linked(openPodcast).fillMaxWidth().heightIn(min = Space.touch), contentAlignment = Alignment.CenterStart) {
                    BasicText(
                        now.podcast,
                        style = Type.item.copy(color = Palette.secondary),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                now.error?.let { BasicText(it, style = Type.body, modifier = Modifier.padding(top = 8.dp)) }
                // While a stream catches up with where it plays: how far it has got (D55).
                val loading = rememberLoadingProgress(core, episode, now.buffering)
                if (now.buffering) {
                    BasicText(
                        loadingText(loading, now.positionMs, now.durationMs.takeIf { it != C.TIME_UNSET }),
                        style = Type.body.copy(color = Palette.secondary),
                        modifier = Modifier.padding(top = 8.dp),
                    )
                }
                // An intro was skipped: offer the very start for a moment (06, no accent).
                if (skippedIntro) {
                    Box(
                        Modifier.heightIn(min = Space.touch).clickable { controller.seekTo(0) },
                        contentAlignment = Alignment.CenterStart,
                    ) { BasicText(stringResource(R.string.player_from_start), style = Type.body.copy(color = Palette.secondary)) }
                }
                SeekBar(now, controller)
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    val meta = Type.meta
                    BasicText(formatClock(now.positionMs), style = meta, modifier = Modifier.weight(1f))
                    // The speed, in the accent (06); a tap offers the others.
                    // Read out with its value: "speed 1.4x".
                    val speedLabel = stringResource(R.string.player_speed_label, speedText(now.speed))
                    Box(
                        Modifier
                            .heightIn(min = Space.touch)
                            .widthIn(min = Space.actionRow)
                            // One node for TalkBack: "speed 1.4x, button", which opens the picker.
                            .clearAndSetSemantics {
                                contentDescription = speedLabel
                                role = Role.Button
                                onClick {
                                    pickingSpeed = true
                                    true
                                }
                            }.tiltPressable { pickingSpeed = true },
                        contentAlignment = Alignment.Center,
                    ) { BasicText(speedText(now.speed), style = Type.item.copy(color = accent)) }
                    val left = if (now.durationMs == C.TIME_UNSET) null else (now.durationMs - now.positionMs).coerceAtLeast(0)
                    BasicText(
                        left?.let { stringResource(R.string.player_left, formatClock(it)) }.orEmpty(),
                        style = meta.copy(textAlign = TextAlign.End),
                        modifier = Modifier.weight(1f),
                    )
                }
                Spacer(Modifier.height(16.dp))
                // The controls row spans the width, targets touching, no dead zones (06).
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Control(
                        stringResource(R.string.player_back),
                        88.dp,
                        { controller.seekBack() },
                        Modifier.weight(1f),
                        glyph = 24.dp,
                        ring = 60.dp,
                        caption = steps?.first?.toString(),
                    ) { drawSkip(back = true) }
                    PlayPause(now, controller, target = 96.dp, glyph = 30.dp, ring = 84.dp)
                    Control(
                        stringResource(R.string.player_forward),
                        88.dp,
                        { controller.seekForward() },
                        Modifier.weight(1f),
                        glyph = 24.dp,
                        ring = 60.dp,
                        caption = steps?.second?.toString(),
                    ) { drawSkip(back = false) }
                }
            }
        }
        if (pickingSpeed) {
            val names = SPEED_CHOICES.map { speedText(it) }
            ListPicker(stringResource(R.string.setting_speed), names, speedIndex(now.speed), pick = {
                controller.setPlaybackSpeed(SPEED_CHOICES[it])
                pickingSpeed = false
            }) { pickingSpeed = false }
        }
    }
}

/** 06 `ProgressLine`: 2 dp, accent over a dark track. */
@Composable
private fun ProgressLine(
    now: NowPlaying,
    modifier: Modifier,
) {
    val fraction = fraction(now)
    val color = accent
    Canvas(modifier) {
        drawRect(Palette.ghost)
        drawRect(color, size = size.copy(width = size.width * fraction))
    }
}

/** The progress line with a 48 dp touch strip: tap or drag to seek. */
@Composable
private fun SeekBar(
    now: NowPlaying,
    controller: MediaController,
) {
    var dragged by remember { mutableStateOf<Float?>(null) }
    val shown = dragged ?: fraction(now)
    val description = stringResource(R.string.player_seek)
    // Read fresh in the gestures: they live as long as the bar, across duration changes
    // (a stream learning its length) and a reconnected controller.
    val current by rememberUpdatedState(controller)
    val duration by rememberUpdatedState(now.durationMs)

    fun seek(fraction: Float) {
        val d = duration
        if (d != C.TIME_UNSET && d > 0) current.seekTo((fraction * d).toLong())
    }
    Box(
        Modifier
            .fillMaxWidth()
            .height(48.dp)
            // TalkBack: where it is, and swipe up/down (or set) to move (08: operable end to end).
            .semantics {
                contentDescription = description
                // Whole percent: fewer updates for TalkBack to announce while it plays.
                val known = duration != C.TIME_UNSET && duration > 0
                if (known) {
                    progressBarRangeInfo = ProgressBarRangeInfo(Math.round(shown * PERCENT) / PERCENT, 0f..1f, steps = 0)
                    setProgress { target ->
                        seek(target.coerceIn(0f, 1f))
                        true
                    }
                }
            }.pointerInput(Unit) {
                detectTapGestures { offset -> seek(offset.x / size.width) }
            }.pointerInput(Unit) {
                try {
                    detectHorizontalDragGestures(
                        onDragEnd = { dragged?.let(::seek) },
                    ) { change, _ ->
                        dragged = (change.position.x / size.width).coerceIn(0f, 1f)
                    }
                } finally {
                    dragged = null
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        val color = accent
        Canvas(Modifier.fillMaxWidth().height(2.dp)) {
            drawRect(Palette.ghost)
            drawRect(color, size = size.copy(width = size.width * shown))
        }
    }
}

@Composable
private fun PlayPause(
    now: NowPlaying,
    controller: MediaController,
    target: Dp,
    glyph: Dp,
    ring: Dp? = null,
) {
    val label = stringResource(if (now.playing) R.string.player_pause else R.string.player_play)
    Control(label, target, { togglePlay(now, controller) }, glyph = glyph, ring = ring) {
        if (now.playing) drawPause() else drawPlay()
    }
}

/** Play or pause; a restored item not loaded yet (D72) loads first. */
private fun togglePlay(
    now: NowPlaying,
    controller: MediaController,
) {
    if (now.playing) {
        controller.pause()
    } else {
        if (controller.playbackState == Player.STATE_IDLE && controller.playerError == null) controller.prepare()
        controller.play()
    }
}

/** A glyph in a touch target; with [ring], inside a thin circle (D68, Zune's controls). */
@Composable
private fun Control(
    label: String,
    target: Dp,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    glyph: Dp = target * 0.55f,
    ring: Dp? = null,
    /** A small line under the glyph, inside the ring: a skip button's step (D98). */
    caption: String? = null,
    draw: DrawScope.() -> Unit,
) {
    Box(
        modifier
            .widthIn(min = target)
            .height(target)
            .clickable(onClickLabel = label, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        if (ring != null) {
            Canvas(Modifier.size(ring)) {
                val stroke = RING_STROKE.toPx()
                drawCircle(Palette.primary, radius = (size.minDimension - stroke) / 2, style = Stroke(stroke))
            }
        }
        if (caption == null) {
            Canvas(Modifier.size(glyph), onDraw = draw)
        } else {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Canvas(Modifier.size(glyph * CAPTIONED_GLYPH), onDraw = draw)
                BasicText(caption, style = Type.meta.copy(color = Palette.primary, fontSize = CAPTION_SIZE))
            }
        }
    }
}

/**
 * The skip buttons' fixed steps in seconds, as the system's buttons show them (D98): the
 * app's steps, or none when a single tap goes to a silence for the item heard (its podcast's
 * setting; the app's before anything plays).
 */
fun fixedSteps(
    skip: SkipSettings?,
    itemSmartSingle: Boolean?,
): Pair<Int, Int>? {
    if (skip == null || (itemSmartSingle ?: skip.smartSingleTap)) return null
    return (skip.backMs / 1000u).toInt() to (skip.forwardMs / 1000u).toInt()
}

private const val CAPTIONED_GLYPH = 0.8f
private val CAPTION_SIZE = 12.sp

private val RING_STROKE = 2.dp

private const val PERCENT = 100f

/** The ghost title: larger than a pivot header, background more than text; faint white over the backdrop. */
private val GHOST_SIZE = 80.sp
private val GHOST = Color.White.copy(alpha = 0.16f)

private fun DrawScope.drawPlay() {
    val p =
        Path().apply {
            moveTo(size.width * 0.15f, 0f)
            lineTo(size.width * 0.95f, size.height / 2)
            lineTo(size.width * 0.15f, size.height)
            close()
        }
    drawPath(p, Palette.primary)
}

private fun DrawScope.drawPause() {
    val bar = size.width * 0.28f
    drawRect(Palette.primary, topLeft = Offset(size.width * 0.12f, 0f), size = size.copy(width = bar))
    drawRect(Palette.primary, topLeft = Offset(size.width * 0.60f, 0f), size = size.copy(width = bar))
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
            Palette.primary,
        )
    }
    head(0f)
    head(size.width / 2)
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

/** A controller connected to [PlaybackService]; null until connected (or if it fails). */
@Composable
fun rememberController(context: Context): MediaController? {
    var controller by remember { mutableStateOf<MediaController?>(null) }
    DisposableEffect(context) {
        val token = SessionToken(context, ComponentName(context, PlaybackService::class.java))
        val future = MediaController.Builder(context, token).buildAsync()
        var disposed = false
        future.addListener(
            {
                // Released before it connected: the future is cancelled; get() would throw.
                if (!disposed && !future.isCancelled) {
                    controller =
                        try {
                            future.get()
                        } catch (_: ExecutionException) {
                            null
                        }
                }
            },
            context.mainExecutor,
        )
        onDispose {
            disposed = true
            controller = null
            MediaController.releaseFuture(future)
        }
    }
    return controller
}
