// SPDX-License-Identifier: GPL-3.0-or-later
@file:OptIn(UnstableApi::class)

package io.github.podist.app.playback

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioManager
import android.os.Looper
import android.os.SystemClock
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import androidx.media3.common.util.UnstableApi
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.core.PlayerState
import io.github.podist.app.core.SkipDirection
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException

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
    private val context: Context,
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

    /** The command number of the last load sent to Rust. */
    private var lastLoad = 0uL

    private var item: MediaItem? = null
    private var itemId: ULong = 0uL

    /** Where the item starts, before Rust reports a position for it. */
    private var startMs = 0L

    /** [startMs] was asked for (a seek, an explicit start); otherwise an episode resumes. */
    private var startExplicit = false

    /** Media3's prepared flag: false when idle (new, stopped, failed). */
    private var prepared = false

    /** Rust has the current item (loaded since it was set or since it failed). */
    private var loaded = false
    private var playWhenReady = false
    private var playWhenReadyReason = Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST

    /** Paused by a transient focus loss (a call): resumes when focus comes back. */
    private var suppressed = false

    private val focus = AudioFocus(context, ::onFocusChange)
    private val effects = EffectSession(context)

    /** Headphones unplugged or Bluetooth gone: pause before audio comes out loud (05). */
    private val noisy =
        object : BroadcastReceiver() {
            override fun onReceive(
                context: Context,
                intent: Intent,
            ) {
                if (playWhenReady) stopWanting(Player.PLAY_WHEN_READY_CHANGE_REASON_AUDIO_BECOMING_NOISY)
            }
        }
    private var error: PlaybackException? = null

    init {
        // A protected system broadcast: no export flag needed.
        context.registerReceiver(noisy, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        scope.launch { events.playerState.collect { it?.let(::onRustState) } }
        scope.launch { events.playbackErrors.collect(::onRustError) }
        scope.launch { events.itemAdvanced.collect(::onAdvanced) }
    }

    private fun onRustState(state: PlayerState) {
        rust = state
        rustAt = SystemClock.elapsedRealtime()
        effects.update(state.audioSessionId)
        // Finished: nothing will sound until play again (which asks for focus anew).
        if (state.state == PlaybackState.ENDED && state.itemId == itemId) focus.release()
        while (waiting.isNotEmpty() && waiting.first().first <= state.lastCommand) {
            waiting.removeFirst().second.set(Unit)
        }
        invalidateState()
    }

    /**
     * Rust moved on to the next episode by itself (R5): it becomes Media3's item at once (so
     * the state matches), with its titles once they're read. Unless Media3 has loaded or
     * cleared an item since (Rust has, or will have, that one), or is stopped or failed.
     */
    private fun onAdvanced(advance: PlayerEvents.Advance) {
        if (item == null || !prepared || error != null || lastLoad > advance.afterCommand) return
        val id = advance.itemId
        val placeholder = MediaItem.Builder().setMediaId(EPISODE_PREFIX + id).build()
        item = placeholder
        itemId = id
        startMs = advance.startMs.toLong()
        startExplicit = false
        loaded = true
        invalidateState()
        loadTitles(placeholder.mediaId)
        loadArtwork(placeholder.mediaId)
    }

    /** An episode's title and podcast's, from the library, into the current item. */
    private fun loadTitles(mediaId: String) {
        val episode = episodeOf(mediaId) ?: return
        scope.launch {
            val titles =
                try {
                    core.episodeTitles(episode)
                } catch (e: AppException) {
                    return@launch
                }
            updateMetadata(mediaId) { it.setTitle(titles.title).setArtist(titles.podcastTitle) }
        }
    }

    /** Changes the current item's metadata, if it's still [mediaId]. */
    private fun updateMetadata(
        mediaId: String,
        change: (MediaMetadata.Builder) -> MediaMetadata.Builder,
    ) {
        val current = item?.takeIf { it.mediaId == mediaId } ?: return
        item = current.buildUpon().setMediaMetadata(change(current.mediaMetadata.buildUpon()).build()).build()
        invalidateState()
    }

    /**
     * An episode's 512 px artwork for the notification and lock screen (03, 05): as bytes,
     * since the system UI can't read the app's files.
     */
    private fun loadArtwork(mediaId: String) {
        val episode = episodeOf(mediaId) ?: return
        scope.launch {
            val bytes =
                try {
                    val path = core.episodeArtwork(episode, ArtworkSize.MEDIUM) ?: return@launch
                    withContext(Dispatchers.IO) { File(path).readBytes() }
                } catch (e: AppException) {
                    return@launch
                } catch (e: IOException) {
                    return@launch
                }
            updateMetadata(mediaId) { it.setArtworkData(bytes, MediaMetadata.PICTURE_TYPE_FRONT_COVER) }
        }
    }

    private fun onRustError(e: PlaybackError) {
        // No item to blame (no audio output) still means this player can't play.
        if (e.itemId != null && (item == null || e.itemId != itemId)) return
        error = PlaybackException(errorText, IllegalStateException(e.message), PlaybackException.ERROR_CODE_UNSPECIFIED)
        loaded = false
        prepared = false
        // Media3 is idle now: nothing may sound, e.g. the item before a load that failed.
        core.pause()
        suppressed = false
        focus.release()
        invalidateState()
    }

    private fun onFocusChange(change: FocusChange) {
        when (change) {
            FocusChange.LOSS -> if (playWhenReady) stopWanting(Player.PLAY_WHEN_READY_CHANGE_REASON_AUDIO_FOCUS_LOSS)
            FocusChange.LOSS_TRANSIENT ->
                if (playWhenReady && !suppressed) {
                    suppressed = true
                    sound()
                    invalidateState()
                }
            FocusChange.GAIN ->
                if (suppressed) {
                    suppressed = false
                    sound()
                    invalidateState()
                }
        }
    }

    /** Playback is no longer wanted, for [reason] (not the user's request). */
    private fun stopWanting(reason: Int) {
        playWhenReady = false
        playWhenReadyReason = reason
        suppressed = false
        sound()
        invalidateState()
    }

    /**
     * Makes Rust sound or not to match Media3's state, with audio focus: playing needs it
     * (denied: playback stops being wanted), a suppressed player keeps it to be resumed, and
     * a paused one gives it back.
     */
    private fun sound(): ListenableFuture<*> {
        if (canPlay() && playWhenReady && !suppressed) {
            if (focus.acquire()) return handled(core.play())
            playWhenReady = false
            playWhenReadyReason = Player.PLAY_WHEN_READY_CHANGE_REASON_AUDIO_FOCUS_LOSS
        }
        if (!playWhenReady) focus.release()
        return handled(core.pause())
    }

    /**
     * Nothing loaded any more (its podcast was unsubscribed, D75): the session shows no item.
     * Not a Media3 command: offering item changes would invite queue editing from any
     * controller.
     */
    fun clear() {
        item = null
        error = null
        loaded = false
        lastLoad = ULong.MAX_VALUE
        suppressed = false
        focus.release()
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
        if (!canPlay()) return
        core.skipInput(direction)
        // After the end Rust's transport is still on but focus was given back: ask again.
        sound()
    }

    override fun getState(): State {
        val speed = rust?.speed ?: 1.0f
        val builder =
            State
                .Builder()
                .setAvailableCommands(COMMANDS)
                .setPlayWhenReady(playWhenReady, playWhenReadyReason)
                .setPlaybackSuppressionReason(
                    if (suppressed) {
                        Player.PLAYBACK_SUPPRESSION_REASON_TRANSIENT_AUDIO_FOCUS_LOSS
                    } else {
                        Player.PLAYBACK_SUPPRESSION_REASON_NONE
                    },
                ).setPlaybackParameters(PlaybackParameters(speed))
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
        // Until its load is sent, any advance Rust makes is out of date.
        lastLoad = ULong.MAX_VALUE
        if (next == null) {
            item = null
            suppressed = false
            focus.release()
            return handled(core.pause())
        }
        item = next
        loadArtwork(next.mediaId)
        // Some controllers send only the media id (Android Auto through the legacy API):
        // the titles come from the library, or the notification and now playing show none.
        // A safety net: the service fills them in first (PlaybackService.onAddMediaItems).
        if (needsTitles(next)) loadTitles(next.mediaId)
        itemId = itemIdOf(next.mediaId) ?: 0uL
        startMs = if (startPositionMs == C.TIME_UNSET) 0L else startPositionMs
        startExplicit = startPositionMs != C.TIME_UNSET
        if (!startExplicit) {
            // Shown until Rust reports the item: where it will resume, if the caller knows.
            startMs = next.mediaMetadata.extras?.getLong(EXTRA_POSITION) ?: 0L
        }
        if (!prepared) return done()
        val loading = load()
        // Loading keeps Rust's transport as it was: make it match, with focus.
        return if (canPlay()) sound() else loading
    }

    /** Loads the current item into Rust; a bad item becomes a player error. */
    private fun load(): ListenableFuture<*> {
        val mediaId = item?.mediaId.orEmpty()
        // A library episode: Rust plays its file or streams it while it downloads (D23).
        episodeOf(mediaId)?.let { episode ->
            loaded = true
            // No start asked for: Rust resumes where listening stopped (02).
            return loading(core.loadEpisode(episode, startMs.toULong().takeIf { startExplicit }))
        }
        val path = item?.localConfiguration?.uri?.path
        if (path == null || itemIdOf(mediaId) == null) {
            error = PlaybackException(errorText, null, PlaybackException.ERROR_CODE_IO_FILE_NOT_FOUND)
            prepared = false
            suppressed = false
            focus.release()
            // Idle now: the item before it must not keep sounding.
            return loading(core.pause())
        }
        loaded = true
        return loading(core.loadFile(path, itemId, startMs.toULong()))
    }

    /** A load's command: an advance Rust made before it is out of date. */
    private fun loading(number: ULong): ListenableFuture<Unit> {
        lastLoad = number
        return handled(number)
    }

    override fun handlePrepare(): ListenableFuture<*> {
        prepared = true
        error = null
        var last: ListenableFuture<*> = done()
        if (item != null && !loaded) last = load()
        if (canPlay()) last = sound()
        return last
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        this.playWhenReady = playWhenReady
        playWhenReadyReason = Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST
        suppressed = false
        // Idle or nothing loaded: nothing may sound (Rust may still hold an old item);
        // prepare starts playback if it is still wanted.
        if (!canPlay()) {
            if (!playWhenReady) focus.release()
            return done()
        }
        return sound()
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
            startExplicit = true
            return done()
        }
        core.seekTo(ms.toULong())
        // A seek after the end makes Rust sound again: with focus, or not at all.
        return sound()
    }

    override fun handleSetPlaybackParameters(playbackParameters: PlaybackParameters): ListenableFuture<*> {
        // Rust keeps it (also before anything is loaded) and reports it back, clamped.
        return handled(core.setSpeed(playbackParameters.speed))
    }

    override fun handleStop(): ListenableFuture<*> {
        prepared = false
        suppressed = false
        focus.release()
        return handled(core.pause())
    }

    override fun handleRelease(): ListenableFuture<*> {
        // The App outlives the service: silence it, stop listening.
        core.pause()
        focus.release()
        effects.close()
        context.unregisterReceiver(noisy)
        scope.cancel()
        waiting.forEach { it.second.set(Unit) }
        waiting.clear()
        return done()
    }
}
