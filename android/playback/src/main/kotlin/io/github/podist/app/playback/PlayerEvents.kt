// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import android.util.Log
import io.github.podist.app.core.AppEvents
import io.github.podist.app.core.PlayerState
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.getAndUpdate
import kotlinx.coroutines.flow.update

private const val TAG = "podist"

/** A playback failure; [itemId] is null when no item is to blame (e.g. no audio output). */
data class PlaybackError(
    val itemId: ULong?,
    val message: String,
)

/**
 * Receives Rust's callbacks (on a Rust thread) and exposes them as flows, which UI and the
 * playback service collect on the main thread (01).
 */
class PlayerEvents : AppEvents {
    private val state = MutableStateFlow<PlayerState?>(null)

    // Events, not state: the same failure twice must reach collectors twice.
    private val errors =
        MutableSharedFlow<PlaybackError>(
            extraBufferCapacity = 16,
            onBufferOverflow = BufferOverflow.DROP_OLDEST,
        )

    /** The latest player state; null until Rust reports one. */
    val playerState: StateFlow<PlayerState?> = state.asStateFlow()

    /** Playback failures, as they happen. */
    val playbackErrors: SharedFlow<PlaybackError> = errors.asSharedFlow()

    /** The player moved on to [itemId] by itself (auto-play next, R5), after [afterCommand]. */
    data class Advance(
        val itemId: ULong,
        val startMs: ULong,
        val afterCommand: ULong,
    )

    private val advances =
        MutableSharedFlow<Advance>(extraBufferCapacity = 16, onBufferOverflow = BufferOverflow.DROP_OLDEST)

    /** The player moved on to the next episode by itself (auto-play next, R5). */
    val itemAdvanced: SharedFlow<Advance> = advances.asSharedFlow()

    override fun itemAdvanced(
        itemId: ULong,
        startMs: ULong,
        afterCommand: ULong,
    ) {
        advances.tryEmit(Advance(itemId, startMs, afterCommand))
    }

    override fun playerState(state: PlayerState) {
        val before = this.state.value
        // For the long-run test (08): `adb logcat -s podist` shows each rise, by how much.
        val underruns = state.underruns - (before?.underruns ?: 0uL)
        val xruns = state.xruns - (before?.xruns ?: 0uL)
        if (state.underruns > (before?.underruns ?: 0uL) || state.xruns > (before?.xruns ?: 0uL)) {
            Log.w(
                TAG,
                "underruns +$underruns (${state.underruns} in total), xruns +$xruns (${state.xruns}), " +
                    "item ${state.itemId} at ${state.positionMs} ms",
            )
        }
        this.state.value = state
    }

    override fun playbackError(
        itemId: ULong?,
        message: String,
    ) {
        errors.tryEmit(PlaybackError(itemId, message))
    }

    private val landings =
        MutableSharedFlow<Unit>(extraBufferCapacity = 4, onBufferOverflow = BufferOverflow.DROP_OLDEST)

    /** A skip landed on a silence (10): the playback service gives a haptic tick. */
    val smartSkipLandings: SharedFlow<Unit> = landings.asSharedFlow()

    override fun smartSkipLanded() {
        landings.tryEmit(Unit)
    }

    /**
     * Library changes not yet passed on (05: browsers reload): the podcasts whose episodes
     * may have changed, merged, so a burst (marking many played) loses nothing and is told
     * once. Null when there are none.
     */
    val libraryChanges: StateFlow<Set<Long>?>
        get() = changes

    private val changes = MutableStateFlow<Set<Long>?>(null)

    override fun libraryChanged(podcasts: List<Long>) {
        changes.update { (it ?: emptySet()) + podcasts }
    }

    /** The changes so far, cleared. */
    fun takeLibraryChanges(): Set<Long>? = changes.getAndUpdate { null }
}
