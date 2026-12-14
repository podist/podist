// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.text.format.Formatter
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameMillis
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.DownloadItem
import io.github.podist.app.core.DownloadProgress
import io.github.podist.app.core.DownloadState
import kotlinx.coroutines.delay

/** How often the downloads view reads the list (progress moves). */
private const val REFRESH_MS = 1000L

/**
 * Downloads (06's library pivot `downloads`; interim until M7): what's downloading, with
 * progress, then what's downloaded, newest first. Tapping one plays it.
 */
@Composable
fun DownloadsScreen(
    core: App,
    model: LibraryModel,
    controller: MediaController?,
    style: TextStyle,
    list: LazyListState = rememberLazyListState(),
) {
    var failure by remember { mutableStateOf<Notice.Failed?>(null) }
    val downloads =
        produceState<List<DownloadItem>?>(null, core) {
            while (true) {
                // Only while frames are drawn: nothing runs with the screen off.
                withFrameMillis { }
                try {
                    value = core.downloads()
                    failure = null
                } catch (e: AppException) {
                    failure = Notice.Failed(e.failure(), e.message.orEmpty())
                }
                delay(REFRESH_MS)
            }
        }.value
    val dim = Type.body.copy(color = Palette.secondary)
    LazyColumn(
        Modifier.fillMaxSize(),
        state = list,
        contentPadding = PaddingValues(start = Space.margin, top = 8.dp, bottom = 20.dp),
    ) {
        item(key = "header") {
            Column {
                failure?.let { BasicText(failureText(it.failure, it.detail), style = style, modifier = Modifier.padding(top = 16.dp)) }
                if (downloads?.isEmpty() == true) {
                    BasicText(stringResource(R.string.downloads_empty), style = style, modifier = Modifier.padding(top = 16.dp))
                }
            }
        }
        items(downloads.orEmpty(), key = { it.id }) { d ->
            Column(Modifier.padding(top = 12.dp, end = Space.margin)) {
                BasicText(
                    d.title.ifBlank { stringResource(R.string.podcast_untitled) },
                    style = style,
                    modifier =
                        Modifier.clickable {
                            controller?.let { c ->
                                playEpisode(c, d.id, d.title, d.podcastTitle, d.positionMs.toLong())
                                model.openNowPlaying()
                            }
                        },
                )
                BasicText(d.podcastTitle, style = dim)
                BasicText(downloadStatus(d), style = dim)
            }
        }
    }
}

/** "downloaded · 34 MB", "downloading · 34%", "download stopped · 40 MB file"… */
@Composable
private fun downloadStatus(d: DownloadItem): String {
    val context = LocalContext.current

    fun size(bytes: ULong) = Formatter.formatShortFileSize(context, bytes.toLong())
    val bytes = d.bytes
    val total = d.total
    return when (d.download) {
        DownloadState.COMPLETE ->
            if (bytes != null) stringResource(R.string.download_done_size, size(bytes)) else stringResource(R.string.episode_downloaded)
        DownloadState.QUEUED -> stringResource(R.string.download_queued)
        DownloadState.FAILED -> stringResource(R.string.download_failed)
        DownloadState.PARTIAL, DownloadState.NONE ->
            when {
                // Bytes are only reported while it runs; otherwise it has stopped.
                bytes != null -> downloadingText(DownloadProgress(bytes, total))
                total != null -> stringResource(R.string.download_stopped_size, size(total))
                else -> stringResource(R.string.download_stopped)
            }
    }
}

/** "downloading · 34%" (or the bytes so far, without a known length; "downloading…" before any). */
@Composable
fun downloadingText(progress: DownloadProgress): String {
    val total = progress.total?.takeIf { it > 0uL }
    return if (total == null && progress.bytes == 0uL) {
        stringResource(R.string.episode_downloading)
    } else if (total != null) {
        val percent = (progress.bytes.toDouble() / total.toDouble() * 100).toInt().coerceIn(0, 100)
        stringResource(R.string.download_progress, percent)
    } else {
        stringResource(R.string.download_progress_bytes, Formatter.formatShortFileSize(LocalContext.current, progress.bytes.toLong()))
    }
}
