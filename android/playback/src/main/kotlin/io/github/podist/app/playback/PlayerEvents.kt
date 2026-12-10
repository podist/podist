// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import io.github.podist.app.core.AppEvents
import io.github.podist.app.core.PlayerState
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow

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
        this.state.value = state
    }

    override fun playbackError(
        itemId: ULong?,
        message: String,
    ) {
        errors.tryEmit(PlaybackError(itemId, message))
    }
}
