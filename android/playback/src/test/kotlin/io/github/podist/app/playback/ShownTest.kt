// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.core.PlayerState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ShownTest {
    private fun rust(
        state: PlaybackState,
        itemId: ULong? = 7uL,
        positionMs: ULong? = 5_000uL,
        durationMs: ULong? = 60_000uL,
    ) = PlayerState(state, itemId, positionMs, durationMs, 1.5f, 3, null, 1uL, 0uL, 0uL, null)

    @Test
    fun beforeRustReportsTheItemItShowsAtItsStart() {
        for (r in listOf(null, rust(PlaybackState.PLAYING, itemId = 6uL), rust(PlaybackState.IDLE))) {
            assertEquals(Shown(Player.STATE_BUFFERING, 2_000, C.TIME_UNSET, false), shown(r, 7uL, 2_000, true))
            assertEquals(Shown(Player.STATE_READY, 2_000, C.TIME_UNSET, false), shown(r, 7uL, 2_000, false))
        }
    }

    @Test
    fun rustStatesMapToMedia3States() {
        assertEquals(Shown(Player.STATE_READY, 5_000, 60_000, true), shown(rust(PlaybackState.PLAYING), 7uL, 0, true))
        assertEquals(Shown(Player.STATE_READY, 5_000, 60_000, false), shown(rust(PlaybackState.PAUSED), 7uL, 0, false))
        assertEquals(Player.STATE_BUFFERING, shown(rust(PlaybackState.BUFFERING), 7uL, 0, true).playbackState)
        assertEquals(Player.STATE_ENDED, shown(rust(PlaybackState.ENDED), 7uL, 0, true).playbackState)
    }

    @Test
    fun playingButPauseRequestedDoesNotAdvance() {
        assertEquals(false, shown(rust(PlaybackState.PLAYING), 7uL, 0, false).advancing)
    }

    @Test
    fun missingPositionOrDurationFallsBack() {
        val s = shown(rust(PlaybackState.PAUSED, positionMs = null, durationMs = null), 7uL, 1_234, false)
        assertEquals(1_234L, s.positionMs)
        assertEquals(C.TIME_UNSET, s.durationMs)
    }

    @Test
    fun mediaIdsAreItemIds() {
        assertEquals(42uL, itemIdOf("42"))
        assertNull(itemIdOf("root"))
        assertNull(itemIdOf("-1"))
        assertEquals(7uL, itemIdOf("episode:7"))
        assertEquals(7L, episodeOf("episode:7"))
        assertNull(episodeOf("7"))
        assertNull(episodeOf("episode:-3"))
        assertNull(episodeOf("episode:x"))
    }

    @Test
    fun anEpisodeWithoutTitlesNeedsThem() {
        val bare = MediaItem.Builder().setMediaId("episode:42").build()
        assertTrue(needsTitles(bare))
        val titled =
            bare
                .buildUpon()
                .setMediaMetadata(
                    MediaMetadata
                        .Builder()
                        .setTitle("A")
                        .setArtist("Show")
                        .build(),
                ).build()
        assertFalse(needsTitles(titled))
        val noPodcast = bare.buildUpon().setMediaMetadata(MediaMetadata.Builder().setTitle("A").build()).build()
        assertTrue(needsTitles(noPodcast))
        // Not a library episode (a debug file): nothing to read.
        assertFalse(needsTitles(MediaItem.Builder().setMediaId("7").build()))
    }
}
