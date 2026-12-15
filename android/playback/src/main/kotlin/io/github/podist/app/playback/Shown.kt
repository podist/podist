// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.core.PlayerState

// Pure mapping from Rust's state to Media3's, apart from RustPlayer so JVM tests can load it.

/** What the player shows for its item: a Media3 playback state and a position. */
internal data class Shown(
    val playbackState: Int,
    val positionMs: Long,
    /** [C.TIME_UNSET] while unknown. */
    val durationMs: Long,
    /** The position moves on its own (playing). */
    val advancing: Boolean,
)

/**
 * Maps Rust's latest [rust] state onto the item [itemId], loaded at [startMs]. Until Rust
 * reports that item, the load is in progress: it shows at its start point, buffering if
 * playback is on and ready otherwise (Rust plays it as soon as it can).
 */
internal fun shown(
    rust: PlayerState?,
    itemId: ULong,
    startMs: Long,
    playWhenReady: Boolean,
): Shown {
    if (rust == null || rust.itemId != itemId || rust.state == PlaybackState.IDLE) {
        val state = if (playWhenReady) Player.STATE_BUFFERING else Player.STATE_READY
        return Shown(state, startMs, C.TIME_UNSET, advancing = false)
    }
    val state =
        when (rust.state) {
            PlaybackState.BUFFERING -> Player.STATE_BUFFERING
            PlaybackState.ENDED -> Player.STATE_ENDED
            else -> Player.STATE_READY
        }
    return Shown(
        playbackState = state,
        positionMs = rust.positionMs?.toLong() ?: startMs,
        durationMs = rust.durationMs?.toLong() ?: C.TIME_UNSET,
        advancing = rust.state == PlaybackState.PLAYING && playWhenReady,
    )
}

/**
 * A library episode arriving without its titles (Android Auto's legacy requests carry only
 * the media id): they're read from the library before it's shown.
 */
internal fun needsTitles(item: MediaItem): Boolean =
    episodeOf(item.mediaId) != null && (item.mediaMetadata.title == null || item.mediaMetadata.artist == null)

/** The item id Media3 carries as the media id; null if it isn't one of ours. */
internal fun itemIdOf(mediaId: String): ULong? = episodeOf(mediaId)?.toULong() ?: mediaId.toULongOrNull()

/** Media ids of library episodes: `episode:<id>`; Rust resolves the file or the stream. */
const val EPISODE_PREFIX = "episode:"

/** Media metadata extra: an episode's saved position, shown while it opens to resume. */
const val EXTRA_POSITION = "io.github.podist.app.POSITION"

/** The library episode a media id names, if it names one. */
fun episodeOf(mediaId: String): Long? =
    mediaId.removePrefix(EPISODE_PREFIX).takeIf { mediaId.startsWith(EPISODE_PREFIX) }?.toLongOrNull()?.takeIf {
        it >=
            0
    }
