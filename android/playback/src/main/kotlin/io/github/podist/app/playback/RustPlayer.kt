// SPDX-License-Identifier: GPL-3.0-or-later
@file:OptIn(UnstableApi::class)

package io.github.podist.app.playback

import android.content.Context
import android.os.Looper
import android.os.SystemClock
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import androidx.media3.common.util.UnstableApi
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import io.github.podist.app.core.App
import io.github.podist.app.core.PlayerState
import io.github.podist.app.core.SkipDirection
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/** Fixed skip steps until smart skip (M8); Rust applies them, Media3 only displays them. */
private const val BACK_MS = 15_000L
private const val FORWARD_MS = 30_000L

private val COMMANDS =
    Player.Commands
        .Builder()
        .addAll(
            Player.COMMAND_PLAY_PAUSE,
            Player.COMMAND_PREPARE,
            Player.COMMAND_STOP,
            Player.COMMAND_RELEASE,
            Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM,
            Player.COMMAND_SEEK_TO_DEFAULT_POSITION,
            Player.COMMAND_SEEK_BACK,
            Player.COMMAND_SEEK_FORWARD,
            // Headsets and cars send next/previous: skip inputs too (05, D14).
            Player.COMMAND_SEEK_TO_NEXT,
            Player.COMMAND_SEEK_TO_PREVIOUS,
            Player.COMMAND_SET_SPEED_AND_PITCH,
            Player.COMMAND_SET_MEDIA_ITEM,
            Player.COMMAND_GET_CURRENT_MEDIA_ITEM,
            Player.COMMAND_GET_METADATA,
            Player.COMMAND_GET_TIMELINE,
        ).build()

/**
 * Media3's view of the Rust player (05, L3). Rust owns playback; this class forwards
 * Media3's calls and builds Media3's state from Rust's [PlayerState] pushes. One item at a
 * time (the queue comes with the library in M3).
 *
 * Each Rust control call returns a command number, and its future completes once a pushed
 * state has handled it: until then Media3 shows the expected state (e.g. the seek target),
 * not a stale one. Runs on the main looper, where the flows are collected.
 */
class RustPlayer(
    context: Context,
    private val core: App,
    events: PlayerEvents,
) : SimpleBasePlayer(Looper.getMainLooper()) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var rust: PlayerState? = events.playerState.value

    /** When [rust] arrived (elapsed realtime), to extrapolate its position from. */
    private var rustAt = SystemClock.elapsedRealtime()

    /** The message Media3 shows (system media UI, Android Auto); Rust's detail is the cause. */
    private val errorText = context.getString(R.string.playback_error)
    private val waiting = ArrayDeque<Pair<ULong, SettableFuture<Unit>>>()

    private var item: MediaItem? = null
    private var itemId: ULong = 0uL

    /** Where the item starts, before Rust reports a position for it. */
    private var startMs = 0L

    /** Media3's prepared flag: false when idle (new, stopped, failed). */
    private var prepared = false

    /** Rust has the current item (loaded since it was set or since it failed). */
    private var loaded = false
    private var playWhenReady = false
    private var error: PlaybackException? = null

    init {
        scope.launch { events.playerState.collect { it?.let(::onRustState) } }
        scope.launch { events.playbackErrors.collect(::onRustError) }
    }

    private fun onRustState(state: PlayerState) {
        rust = state
        rustAt = SystemClock.elapsedRealtime()
        while (waiting.isNotEmpty() && waiting.first().first <= state.lastCommand) {
            waiting.removeFirst().second.set(Unit)
        }
        invalidateState()
    }

    private fun onRustError(e: PlaybackError) {
        // No item to blame (no audio output) still means this player can't play.
        if (e.itemId != null && (item == null || e.itemId != itemId)) return
        error = PlaybackException(errorText, IllegalStateException(e.message), PlaybackException.ERROR_CODE_UNSPECIFIED)
        loaded = false
        prepared = false
        // Media3 is idle now: nothing may sound, e.g. the item before a load that failed.
        core.pause()
        invalidateState()
    }

    /** A future that completes once Rust has handled command [number]. */
    private fun handled(number: ULong): ListenableFuture<Unit> {
        if ((rust?.lastCommand ?: 0uL) >= number) return Futures.immediateFuture(Unit)
        return SettableFuture.create<Unit>().also { waiting.addLast(number to it) }
    }

    private fun done(): ListenableFuture<Unit> = Futures.immediateFuture(Unit)

    /** Rust holds the current item and Media3 is prepared: Rust may sound. */
    private fun canPlay() = prepared && item != null && loaded

    /** One skip press (back or forward) from any source; [SkipInputs] routes them here. */
    fun skip(direction: SkipDirection) {
        if (canPlay()) core.skipInput(direction)
    }

    override fun getState(): State {
        val speed = rust?.speed ?: 1.0f
        val builder =
            State
                .Builder()
                .setAvailableCommands(COMMANDS)
                .setPlayWhenReady(playWhenReady, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
                .setPlaybackParameters(PlaybackParameters(speed))
                .setSeekBackIncrementMs(BACK_MS)
                .setSeekForwardIncrementMs(FORWARD_MS)
                .setPlayerError(error)
        val current = item ?: return builder.build()
        val s = shown(rust, itemId, startMs, playWhenReady)
        val position =
            if (s.advancing) {
                // From when Rust's state arrived, not from now: getState runs at other times too.
                val at = rustAt
                PositionSupplier { s.positionMs + ((SystemClock.elapsedRealtime() - at) * speed).toLong() }
            } else {
                PositionSupplier.getConstant(s.positionMs)
            }
        val durationUs = if (s.durationMs == C.TIME_UNSET) C.TIME_UNSET else s.durationMs * 1000
        return builder
            .setPlaylist(
                listOf(
                    MediaItemData
                        .Builder(itemId.toLong())
                        .setMediaItem(current)
                        .setDurationUs(durationUs)
                        .setIsSeekable(true)
                        .build(),
                ),
            ).setCurrentMediaItemIndex(0)
            .setContentPositionMs(position)
            .setPlaybackState(if (prepared && error == null) s.playbackState else Player.STATE_IDLE)
            .build()
    }

    override fun handleSetMediaItems(
        mediaItems: List<MediaItem>,
        startIndex: Int,
        startPositionMs: Long,
    ): ListenableFuture<*> {
        val next = mediaItems.getOrNull(if (startIndex == C.INDEX_UNSET) 0 else startIndex)
        error = null
        loaded = false
        if (next == null) {
            item = null
            return handled(core.pause())
        }
        item = next
        itemId = itemIdOf(next.mediaId) ?: 0uL
        startMs = if (startPositionMs == C.TIME_UNSET) 0L else startPositionMs
        return if (prepared) load() else done()
    }

    /** Loads the current item into Rust; a bad item becomes a player error. */
    private fun load(): ListenableFuture<*> {
        val path = item?.localConfiguration?.uri?.path
        if (path == null || itemIdOf(item?.mediaId.orEmpty()) == null) {
            error = PlaybackException(errorText, null, PlaybackException.ERROR_CODE_IO_FILE_NOT_FOUND)
            prepared = false
            // Idle now: the item before it must not keep sounding.
            return handled(core.pause())
        }
        loaded = true
        return handled(core.loadFile(path, itemId, startMs.toULong()))
    }

    override fun handlePrepare(): ListenableFuture<*> {
        prepared = true
        error = null
        var last: ListenableFuture<*> = done()
        if (item != null && !loaded) last = load()
        if (canPlay() && playWhenReady) last = handled(core.play())
        return last
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        this.playWhenReady = playWhenReady
        // Idle or nothing loaded: nothing may sound (Rust may still hold an old item);
        // prepare starts playback if it is still wanted.
        if (!canPlay()) return done()
        return handled(if (playWhenReady) core.play() else core.pause())
    }

    override fun handleSeek(
        mediaItemIndex: Int,
        positionMs: Long,
        seekCommand: Int,
    ): ListenableFuture<*> {
        if (seekCommand == Player.COMMAND_SEEK_BACK || seekCommand == Player.COMMAND_SEEK_TO_PREVIOUS) {
            skip(SkipDirection.BACK)
            return done()
        }
        if (seekCommand == Player.COMMAND_SEEK_FORWARD || seekCommand == Player.COMMAND_SEEK_TO_NEXT) {
            skip(SkipDirection.FORWARD)
            return done()
        }
        // The default position is the start (skip at start comes with the library, M3).
        val ms = if (positionMs == C.TIME_UNSET) 0L else positionMs
        if (!loaded) {
            startMs = ms
            return done()
        }
        return handled(core.seekTo(ms.toULong()))
    }

    override fun handleSetPlaybackParameters(playbackParameters: PlaybackParameters): ListenableFuture<*> {
        // Rust keeps it (also before anything is loaded) and reports it back, clamped.
        return handled(core.setSpeed(playbackParameters.speed))
    }

    override fun handleStop(): ListenableFuture<*> {
        prepared = false
        return handled(core.pause())
    }

    override fun handleRelease(): ListenableFuture<*> {
        // The App outlives the service: silence it, stop listening.
        core.pause()
        scope.cancel()
        waiting.forEach { it.second.set(Unit) }
        waiting.clear()
        return done()
    }
}
