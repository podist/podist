// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.InProgressEpisode
import io.github.podist.app.playback.EPISODE_PREFIX
import io.github.podist.app.playback.PlayerEvents
import kotlinx.coroutines.delay

/**
 * In progress (D87): the episodes started and not played, most recently listened first,
 * like `new` with how much is left and a thin progress line. A tap resumes and opens now
 * playing. The same list as Android Auto's "In progress".
 */
@Composable
fun InProgressScreen(
    core: App,
    model: LibraryModel,
    events: PlayerEvents,
    controller: MediaController?,
    playing: String?,
) {
    var failure by remember { mutableStateOf<Notice.Failed?>(null) }
    val state =
        events.playerState
            .collectAsState()
            .value
            ?.state
    var first by remember { mutableStateOf(true) }
    // Again after every load, when what plays changes or stops (positions move on, an
    // episode ends played) and on coming back from now playing, which lies over this page.
    val episodes =
        produceState<List<InProgressEpisode>?>(null, core, model.loads, playing, state, model.screen) {
            // Once Rust has saved where listening stopped.
            if (!first) delay(LISTEN_SETTLE_MS)
            first = false
            value =
                try {
                    core.inProgressEpisodes(IN_PROGRESS_LISTED.toUInt()).also { failure = null }
                } catch (e: AppException) {
                    failure = Notice.Failed(e.failure(), e.message.orEmpty())
                    null
                }
        }.value
    Box(Modifier.fillMaxSize()) {
        LazyColumn(
            Modifier.fillMaxSize(),
            contentPadding = PaddingValues(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 20.dp),
        ) {
            item(key = "title") {
                BasicText(stringResource(R.string.in_progress_title), style = Type.title)
                Spacer(Modifier.height(Space.rowGap))
            }
            if (episodes?.isEmpty() == true) {
                item(key = "empty") { BasicText(stringResource(R.string.in_progress_empty), style = Type.item) }
            }
            items(episodes.orEmpty(), key = { it.id }) { e ->
                InProgressRow(core, e) {
                    val c = controller ?: return@InProgressRow
                    if (EPISODE_PREFIX + e.id == playing) {
                        // Already the player's: carry on from where it really is.
                        c.play()
                    } else {
                        playEpisode(c, e.id, e.title, e.podcastTitle, e.positionMs.toLong())
                    }
                    model.openNowPlaying()
                }
            }
        }
        FailureToast(failure) { failure = null }
    }
}

@Composable
private fun InProgressRow(
    core: App,
    e: InProgressEpisode,
    resume: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .tiltPressable(onClick = resume)
            .padding(vertical = NEW_GAP / 2),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val px = with(LocalDensity.current) { NEW_ART.roundToPx() }
        val art = rememberArtwork(e.id, px) { core.episodeArtwork(e.id, ArtworkSize.SMALL) }
        Box(Modifier.size(NEW_ART)) { Artwork(art, Modifier.size(NEW_ART)) }
        Spacer(Modifier.width(Space.rowGap))
        Column {
            BasicText(
                e.title.ifBlank { stringResource(R.string.podcast_untitled) },
                style = Type.item.copy(fontSize = NEW_TITLE),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            val duration = e.durationMs
            // At least a minute: "0 min left" reads as done.
            val left =
                duration
                    ?.let { durationText(maxOf(it - e.positionMs.toLong(), MINUTE_MS)) }
                    ?.let { stringResource(R.string.in_progress_left, it) }
            BasicText(
                listOfNotNull(e.podcastTitle, left).joinToString(stringResource(R.string.list_separator)),
                style = Type.meta.copy(fontSize = NEW_META),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            // How far in (D87): the accent over the ghost line, when the length is known.
            if (duration != null && duration > 0) {
                val fraction = (e.positionMs.toFloat() / duration).coerceIn(0f, 1f)
                val color = accent
                Canvas(
                    Modifier
                        .padding(top = 6.dp)
                        .fillMaxWidth()
                        .height(PROGRESS_LINE),
                ) {
                    drawRect(Palette.ghost)
                    drawRect(color, size = size.copy(width = size.width * fraction))
                }
            }
        }
    }
}

private val PROGRESS_LINE = 2.dp
private const val MINUTE_MS = 60_000L

/** How many episodes' artwork the podcasts page's row shows (2×2). */
const val IN_PROGRESS_SHOWN = 4

/** As many as the page lists (Rust's IN_PROGRESS_LISTED, also Android Auto's). */
const val IN_PROGRESS_LISTED = 50

/**
 * The podcasts page's way in (D87): the latest in-progress episodes' artwork, up to four in
 * a 2×2 grid where a podcast's artwork would be (the user's pick); one fills it alone.
 */
@Composable
fun InProgressArtwork(
    core: App,
    episodes: List<Long>?,
    size: Dp,
) {
    val gap = 2.dp
    // Not read yet: one dim tile, not an empty grid that then rearranges.
    if (episodes.isNullOrEmpty()) {
        Box(Modifier.size(size).background(Palette.ghost))
        return
    }
    if (episodes.size == 1) {
        val px = with(LocalDensity.current) { size.roundToPx() }
        val art = rememberArtwork(episodes[0], px) { core.episodeArtwork(episodes[0], ArtworkSize.SMALL) }
        Box(Modifier.size(size).background(Palette.ghost)) { Artwork(art, Modifier.size(size)) }
        return
    }
    val cell = (size - gap) / 2
    val px = with(LocalDensity.current) { cell.roundToPx() }
    Column(Modifier.size(size), verticalArrangement = Arrangement.spacedBy(gap)) {
        for (rowIndex in 0..1) {
            Row(horizontalArrangement = Arrangement.spacedBy(gap)) {
                for (col in 0..1) {
                    val id = episodes.getOrNull(rowIndex * 2 + col)
                    // Keyed: a cell's image follows its episode when the order changes.
                    key(id) {
                        Box(Modifier.size(cell).background(Palette.ghost)) {
                            if (id != null) {
                                val art = rememberArtwork(id, px) { core.episodeArtwork(id, ArtworkSize.SMALL) }
                                Artwork(art, Modifier.size(cell))
                            }
                        }
                    }
                }
            }
        }
    }
}
