// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.text.format.Formatter
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameMillis
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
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
import kotlinx.coroutines.launch

/** How often the downloads view reads the list (progress moves). */
private const val REFRESH_MS = 1000L

/**
 * Downloads (06's library pivot `downloads`): what's downloading, with progress, then what's
 * downloaded, newest first. Tapping one plays it. Deleting (D71, the user's design): a long
 * press selects a download, taps then add or remove others, and one delete at the bottom
 * deletes them all; back or cancel leaves selecting. The playing one ([playing]) is kept.
 * A stopped or failed download can be selected too (D101): it says how far it got, and
 * `download` resumes (or retries) the selected ones.
 */
@Composable
fun DownloadsScreen(
    core: App,
    model: LibraryModel,
    controller: MediaController?,
    style: TextStyle,
    playing: Long?,
    list: LazyListState = rememberLazyListState(),
) {
    var selected by remember { mutableStateOf(emptySet<Long>()) }
    // How many of the last delete stayed (playing, or in use): said until the next one.
    var kept by remember { mutableStateOf(0) }
    val scope = rememberCoroutineScope()
    // Only while this page shows: now playing lies over it (D71), and back there closes it.
    BackHandler(enabled = selected.isNotEmpty() && model.screen == Screen.Library) { selected = emptySet() }
    LaunchedEffect(playing) { kept = 0 }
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
    // Gone from the list (deleted, or by cleanup): not selected any more.
    LaunchedEffect(downloads) {
        downloads?.let { list -> selected = selected.filter { id -> list.any { it.id == id && pickable(it, model.downloading) } }.toSet() }
    }
    val dim = Type.body.copy(color = Palette.secondary)
    val color = accent
    Column(Modifier.fillMaxSize()) {
        LazyColumn(
            Modifier.weight(1f),
            state = list,
            contentPadding = PaddingValues(start = Space.margin, top = 8.dp, bottom = 20.dp),
        ) {
            item(key = "header") {
                Column {
                    failure?.let { BasicText(failureText(it.failure, it.detail), style = style, modifier = Modifier.padding(top = 16.dp)) }
                    if (kept > 0) {
                        BasicText(
                            pluralStringResource(R.plurals.downloads_kept, kept, kept),
                            style = dim,
                            modifier = Modifier.padding(top = 16.dp),
                        )
                    }
                    // While selecting: all (or none) of them, at the top in reach (D72).
                    if (selected.isNotEmpty()) {
                        val pickable =
                            downloads
                                .orEmpty()
                                .filter { pickable(it, model.downloading) }
                                .map { it.id }
                                .toSet()
                        val all = selected.containsAll(pickable)
                        Box(
                            Modifier.fillMaxWidth().heightIn(min = Space.touch).tiltPressable {
                                kept = 0
                                selected = if (all) emptySet() else pickable
                            },
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            BasicText(
                                stringResource(if (all) R.string.select_none else R.string.select_all),
                                style = Type.body.copy(color = color),
                            )
                        }
                    }
                    if (downloads?.isEmpty() == true) {
                        BasicText(stringResource(R.string.downloads_empty), style = style, modifier = Modifier.padding(top = 16.dp))
                    }
                }
            }
            items(downloads.orEmpty(), key = { it.id }) { d ->
                // One running or waiting for a slot can't be picked.
                val pickable = pickable(d, model.downloading)
                val picked = d.id in selected
                val toggle = {
                    kept = 0
                    selected = if (picked) selected - d.id else selected + d.id
                }
                Column(
                    Modifier
                        .fillMaxWidth()
                        .combinedClickable(
                            onLongClick = { if (pickable) toggle() },
                            onClick = {
                                when {
                                    selected.isNotEmpty() -> if (pickable) toggle()
                                    else ->
                                        controller?.let { c ->
                                            playEpisode(c, d.id, d.title, d.podcastTitle, d.positionMs.toLong())
                                            model.openNowPlaying()
                                        }
                                }
                            },
                        ).padding(top = 6.dp, bottom = 6.dp, end = Space.margin),
                ) {
                    // Selected: in the accent (06: selection).
                    BasicText(
                        d.title.ifBlank { stringResource(R.string.podcast_untitled) },
                        style = if (picked) style.copy(color = color) else style,
                    )
                    BasicText(d.podcastTitle, style = dim)
                    BasicText(downloadStatus(d, d.id in model.downloading), style = dim)
                }
            }
        }
        // Unfinished ones among those selected: they can be downloaded (resumed or retried).
        val unfinished =
            downloads
                .orEmpty()
                .filter { it.id in selected && it.download != DownloadState.COMPLETE }
                .map { it.id }
        if (unfinished.isNotEmpty()) {
            Action(
                pluralStringResource(R.plurals.downloads_download, unfinished.size, unfinished.size),
                Modifier.padding(start = Space.margin, end = Space.margin),
            ) {
                selected = emptySet()
                kept = 0
                unfinished.forEach(model::resume)
            }
        }
        if (selected.isNotEmpty()) {
            Row(Modifier.padding(start = Space.margin, end = Space.margin)) {
                Action(pluralStringResource(R.plurals.downloads_delete, selected.size, selected.size), Modifier.weight(1f)) {
                    val picked = selected.toList()
                    selected = emptySet()
                    scope.launch {
                        try {
                            val deleted = core.deleteDownloads(picked, listOfNotNull(playing))
                            kept = picked.size - deleted.size
                        } catch (e: AppException) {
                            failure = Notice.Failed(e.failure(), e.message.orEmpty())
                        }
                    }
                }
                Action(stringResource(R.string.downloads_cancel), fill = false) { selected = emptySet() }
            }
        }
    }
}

/**
 * Selectable (to delete, or to download again): not running, not waiting for a slot, and not
 * asked for here with its job yet to start ([asked]: e.g. waiting for a network).
 */
private fun pickable(
    d: DownloadItem,
    asked: Set<Long>,
) = !d.running && d.download != DownloadState.QUEUED && d.id !in asked

/** "downloaded · 34 MB", "downloading · 34%", "stopped at 40% of 52 MB"… */
@Composable
private fun downloadStatus(
    d: DownloadItem,
    asked: Boolean,
): String {
    val context = LocalContext.current

    fun size(bytes: ULong) = Formatter.formatShortFileSize(context, bytes.toLong())
    val bytes = d.bytes
    val total = d.total?.takeIf { it > 0uL }
    if (d.running && bytes != null) return downloadingText(DownloadProgress(bytes, total))
    val failed = d.download == DownloadState.FAILED
    return when {
        d.download == DownloadState.COMPLETE ->
            if (bytes != null) stringResource(R.string.download_done_size, size(bytes)) else stringResource(R.string.episode_downloaded)
        // Asked for, its job yet to run (or waiting for a slot): waiting.
        d.download == DownloadState.QUEUED || asked -> stringResource(R.string.download_queued)
        // How far a stopped or failed one got: kept, and resumed from there.
        bytes != null && total != null -> {
            val percent = (bytes.toDouble() / total.toDouble() * 100).toInt().coerceIn(0, 100)
            stringResource(if (failed) R.string.download_failed_at else R.string.download_stopped_at, percent, size(total))
        }
        bytes != null -> stringResource(if (failed) R.string.download_failed_bytes else R.string.download_stopped_bytes, size(bytes))
        failed -> stringResource(R.string.download_failed)
        else -> stringResource(R.string.download_stopped)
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
