// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.runtime.Composable
import androidx.compose.runtime.produceState
import androidx.compose.runtime.withFrameMillis
import androidx.compose.ui.res.stringResource
import io.github.podist.app.core.App
import io.github.podist.app.core.DownloadProgress
import kotlinx.coroutines.delay

/** How often the download is looked at while playback waits for it. */
private const val POLL_MS = 250L

/**
 * While a streamed [episode] waits for its download to reach where it plays (D55): how far
 * the download has got, polled. Null when it isn't waiting or nothing is downloading.
 */
@Composable
fun rememberLoadingProgress(
    core: App,
    episode: Long?,
    waiting: Boolean,
): DownloadProgress? =
    produceState<DownloadProgress?>(null, core, episode, waiting) {
        value = null
        if (episode == null || !waiting) return@produceState
        while (true) {
            // Only while frames are drawn: nothing runs with the screen off.
            withFrameMillis { }
            value = core.downloadProgress(episode)
            delay(POLL_MS)
        }
    }.value

/**
 * "loading · 15% downloaded", with where playback starts ("playing from 24%") when the
 * position and length are known; plain "loading…" without progress.
 */
@Composable
fun loadingText(
    progress: DownloadProgress?,
    positionMs: Long?,
    durationMs: Long?,
): String {
    val total = progress?.total?.takeIf { it > 0uL } ?: return stringResource(R.string.episode_loading)
    val downloaded = (progress.bytes.toDouble() / total.toDouble() * 100).toInt().coerceIn(0, 100)
    val from =
        if (positionMs != null && durationMs != null && durationMs > 0 && positionMs > 0) {
            (positionMs.toDouble() / durationMs * 100).toInt().coerceIn(0, 100)
        } else {
            null
        }
    return if (from != null) {
        stringResource(R.string.loading_progress_from, downloaded, from)
    } else {
        stringResource(R.string.loading_progress, downloaded)
    }
}
