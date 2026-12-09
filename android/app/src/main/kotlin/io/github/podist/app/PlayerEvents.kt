// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import io.github.podist.app.core.AppEvents
import io.github.podist.app.core.PlayerState
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Receives Rust's callbacks (on Rust threads) and exposes them as state flows, which UI and
 * the playback service collect on the main thread (01).
 */
class PlayerEvents : AppEvents {
    private val state = MutableStateFlow<PlayerState?>(null)
    private val error = MutableStateFlow<String?>(null)

    /** The latest player state; null until Rust reports one. */
    val playerState: StateFlow<PlayerState?> = state.asStateFlow()

    /** The latest playback error message. */
    val lastError: StateFlow<String?> = error.asStateFlow()

    override fun playerState(state: PlayerState) {
        this.state.value = state
    }

    override fun playbackError(
        itemId: ULong,
        message: String,
    ) {
        error.value = message
    }
}
