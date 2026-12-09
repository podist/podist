// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.EpisodeSummary
import io.github.podist.app.core.PodcastSummary
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/** Link color until the design pass (M7). */
private val LINK = Color(0xFF33B5E5)

/** Something the library screen reports after an action. */
private sealed interface Notice {
    data object Busy : Notice

    data class Failed(
        val message: String,
    ) : Notice

    data class Refreshed(
        val updated: UInt,
        val newEpisodes: UInt,
        val failed: UInt,
    ) : Notice
}

/**
 * M3 basic library: subscribe by URL, refresh, and the list of podcasts. The design pass
 * (06, M7) replaces the look; search comes in M4.
 */
@Composable
fun LibraryScreen(
    core: App,
    style: TextStyle,
    onOpen: (PodcastSummary) -> Unit,
    onDebug: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var podcasts by remember { mutableStateOf<List<PodcastSummary>?>(null) }
    var url by remember { mutableStateOf("") }
    var notice by remember { mutableStateOf<Notice?>(null) }

    suspend fun reload() {
        podcasts =
            try {
                core.podcasts()
            } catch (e: AppException) {
                notice = Notice.Failed(e.message.orEmpty())
                podcasts.orEmpty()
            }
    }

    /** Runs a library action, showing that it's busy and any failure. */
    fun act(action: suspend () -> Notice?) {
        if (notice == Notice.Busy) return
        notice = Notice.Busy
        scope.launch {
            notice =
                try {
                    action()
                } catch (e: AppException) {
                    Notice.Failed(e.message.orEmpty())
                }
            reload()
        }
    }
    LaunchedEffect(Unit) { reload() }

    val link = style.copy(color = LINK)
    Column {
        BasicText(stringResource(R.string.library_title), style = style.copy(fontSize = 34.sp))
        Spacer(Modifier.height(16.dp))
        BasicText(stringResource(R.string.library_feed_url), style = style.copy(fontSize = 15.sp))
        BasicTextField(
            value = url,
            onValueChange = { url = it },
            singleLine = true,
            textStyle = style,
            cursorBrush = SolidColor(style.color),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
            modifier =
                Modifier
                    .fillMaxWidth()
                    .padding(end = 20.dp)
                    .border(1.dp, Color.Gray)
                    .padding(8.dp),
        )
        Row {
            Action(stringResource(R.string.library_subscribe), link) {
                if (url.isNotBlank()) {
                    act {
                        core.subscribe(url)
                        url = ""
                        null
                    }
                }
            }
            Action(stringResource(R.string.library_refresh), link) {
                act {
                    val r = core.refreshAll()
                    Notice.Refreshed(r.updated, r.newEpisodes, r.failed)
                }
            }
        }
        when (val n = notice) {
            null -> {}
            Notice.Busy -> BasicText(stringResource(R.string.library_busy), style = style)
            is Notice.Failed -> BasicText(n.message, style = style)
            is Notice.Refreshed ->
                BasicText(
                    stringResource(
                        R.string.library_refreshed,
                        n.updated.toInt(),
                        n.newEpisodes.toInt(),
                        n.failed.toInt(),
                    ),
                    style = style,
                )
        }
        Spacer(Modifier.height(16.dp))
        val list = podcasts
        when {
            list == null -> {}
            list.isEmpty() -> BasicText(stringResource(R.string.library_empty), style = style)
            else -> list.forEach { p -> Action(p.title.ifBlank { p.feedUrl }, link) { onOpen(p) } }
        }
        Spacer(Modifier.height(24.dp))
        Action(stringResource(R.string.library_debug_player), link.copy(fontSize = 15.sp), onDebug)
    }
}

/** A podcast and its episodes, newest first. Playing them needs streaming or downloads. */
@Composable
fun PodcastScreen(
    core: App,
    podcast: PodcastSummary,
    style: TextStyle,
) {
    var episodes by remember { mutableStateOf<List<EpisodeSummary>?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(podcast.id) {
        try {
            episodes = core.episodes(podcast.id)
        } catch (e: AppException) {
            error = e.message
        }
    }
    val dim = style.copy(color = Color.Gray, fontSize = 15.sp)
    Column {
        BasicText(podcast.title.ifBlank { podcast.feedUrl }, style = style.copy(fontSize = 28.sp))
        Spacer(Modifier.height(16.dp))
        error?.let { BasicText(it, style = style) }
        val list = episodes
        if (list != null && list.isEmpty()) BasicText(stringResource(R.string.podcast_no_episodes), style = style)
        list?.forEach { e ->
            Column(Modifier.padding(bottom = 12.dp, end = 20.dp)) {
                BasicText(e.title.ifBlank { stringResource(R.string.podcast_untitled) }, style = style)
                val details = listOfNotNull(formatDate(e.publishedAt), durationText(e.durationMs))
                if (details.isNotEmpty()) BasicText(details.joinToString(" · "), style = dim)
            }
        }
    }
}

@Composable
private fun Action(
    label: String,
    style: TextStyle,
    onClick: () -> Unit,
) {
    BasicText(
        label,
        style = style.copy(fontSize = 22.sp),
        modifier = Modifier.clickable(onClick = onClick).padding(end = 24.dp, top = 8.dp, bottom = 8.dp),
    )
}

private val DATE = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)

private fun formatDate(seconds: Long?): String? =
    seconds?.let {
        Instant
            .ofEpochSecond(it)
            .atZone(ZoneId.systemDefault())
            .toLocalDate()
            .format(DATE)
    }

@Composable
private fun durationText(ms: Long?): String? {
    if (ms == null || ms <= 0) return null
    val minutes = ((ms + 30_000) / 60_000).toInt()
    return if (minutes < 60) {
        stringResource(R.string.podcast_minutes, minutes)
    } else {
        stringResource(R.string.podcast_hours_minutes, minutes / 60, minutes % 60)
    }
}
