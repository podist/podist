// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.text.format.Formatter
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.DownloadStatus
import io.github.podist.app.core.StatusEpisode
import io.github.podist.app.core.StatusReason
import io.github.podist.app.playback.PodistCore
import io.github.podist.app.work.freeBytes
import io.github.podist.app.work.onMeteredNetwork

/**
 * Settings › downloads › download status (D91): worked out when opened, from the plan as it
 * stands (free space and network now): what's downloaded and why, what will download next,
 * and what's wanted but waiting, and why. Nothing downloads from here.
 */
@Composable
fun DownloadStatusScreen(
    core: App,
    model: LibraryModel,
) {
    val context = LocalContext.current.applicationContext
    var failure by remember { mutableStateOf<Notice.Failed?>(null) }
    // Again after every load (a refresh or a download changes it).
    val status by produceState<DownloadStatus?>(null, core, model.loads) {
        value =
            try {
                val podist = context as PodistCore
                core.downloadStatus(freeBytes(podist), context.onMeteredNetwork()).also { failure = null }
            } catch (e: AppException) {
                failure = Notice.Failed(e.failure(), e.message.orEmpty())
                null
            }
    }
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 20.dp),
    ) {
        item(key = "title") { BasicText(stringResource(R.string.status_title), style = Type.title) }
        failure?.let { f ->
            item(key = "failure") {
                Spacer(Modifier.height(Space.rowGap))
                BasicText(failureText(f.failure, f.detail), style = Type.item)
            }
        }
        val s = status ?: return@LazyColumn
        val sections =
            listOf(
                Triple("downloaded", R.string.status_downloaded, s.downloaded),
                Triple("next", R.string.status_to_download, s.toDownload),
                Triple("waiting", R.string.status_waiting, s.waiting),
            )
        for ((key, title, list) in sections) {
            item(key = key) {
                Spacer(Modifier.height(Space.sectionGap))
                BasicText(stringResource(title, list.size), style = Type.item.copy(color = accent))
                if (key == "downloaded") {
                    val used = Formatter.formatShortFileSize(LocalContext.current, s.usedBytes.toLong())
                    val line =
                        if (s.capBytes == ULong.MAX_VALUE) {
                            stringResource(R.string.status_used_no_limit, used)
                        } else {
                            stringResource(R.string.status_used, used, capText(s.capBytes))
                        }
                    BasicText(line, style = Type.meta)
                }
                if (list.isEmpty()) {
                    BasicText(stringResource(R.string.status_none), style = Type.meta, modifier = Modifier.padding(vertical = 8.dp))
                }
            }
            items(list, key = { "$key:${it.id}" }) { StatusRow(it) }
        }
    }
}

@Composable
private fun StatusRow(e: StatusEpisode) {
    Column(Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
        BasicText(
            e.title.ifBlank { stringResource(R.string.podcast_untitled) },
            style = Type.item,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        BasicText(
            listOf(e.podcastTitle, stringResource(reasonText(e.reason)))
                .filter { it.isNotEmpty() }
                .joinToString(stringResource(R.string.list_separator)),
            style = Type.meta,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

private fun reasonText(reason: StatusReason): Int =
    when (reason) {
        StatusReason.NEXT -> R.string.status_reason_next
        StatusReason.IN_PROGRESS -> R.string.status_reason_in_progress
        StatusReason.UPCOMING -> R.string.status_reason_upcoming
        StatusReason.KEPT -> R.string.status_reason_kept
        StatusReason.PLAYED -> R.string.status_reason_played
        StatusReason.OTHER -> R.string.status_reason_other
        StatusReason.OVER_BUDGET -> R.string.status_reason_over_budget
        StatusReason.METERED -> R.string.status_reason_metered
        StatusReason.FAILED_RECENTLY -> R.string.status_reason_failed
    }
