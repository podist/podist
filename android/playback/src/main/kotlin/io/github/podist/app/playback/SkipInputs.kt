// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.annotation.OptIn
import androidx.media3.common.ForwardingPlayer
import androidx.media3.common.util.UnstableApi
import io.github.podist.app.core.SkipDirection

/**
 * Routes every back/forward input to Rust as a skip press (05, D14): seek back/forward
 * (app, notification) and previous/next (headsets, cars). Media3 would otherwise decide
 * some of them itself, e.g. ignore "next" on the last item or restart on "previous".
 */
@OptIn(UnstableApi::class)
class SkipInputs(
    private val player: RustPlayer,
) : ForwardingPlayer(player) {
    override fun seekBack() = player.skip(SkipDirection.BACK)

    override fun seekForward() = player.skip(SkipDirection.FORWARD)

    override fun seekToPrevious() = player.skip(SkipDirection.BACK)

    override fun seekToNext() = player.skip(SkipDirection.FORWARD)

    override fun seekToPreviousMediaItem() = player.skip(SkipDirection.BACK)

    override fun seekToNextMediaItem() = player.skip(SkipDirection.FORWARD)
}
