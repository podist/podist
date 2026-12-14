// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.NewEpisode
import io.github.podist.app.playback.EPISODE_PREFIX

/** How many the `new` page lists: as many as Android Auto's "New" (D66, Rust's NEW_LISTED). */
private const val NEW_LIMIT = 30u

/**
 * The library's `new` page (06, user 2026-12-10): episodes never listened to across every
 * podcast, newest first, each with its artwork. A tap plays it. [playing] is the playing
 * item's id.
 */
@Composable
fun NewPage(
    core: App,
    model: LibraryModel,
    controller: MediaController?,
    playing: String?,
    list: LazyListState = rememberLazyListState(),
) {
    var failure by remember { mutableStateOf<Notice.Failed?>(null) }
    // Again after every load (a refresh) and when what plays changes (it's no longer new).
    val episodes =
        produceState<List<NewEpisode>?>(null, core, model.loads, playing) {
            value =
                try {
                    core.newEpisodes(NEW_LIMIT).also { failure = null }
                } catch (e: AppException) {
                    failure = Notice.Failed(e.failure(), e.message.orEmpty())
                    null
                }
        }.value
    // What plays isn't new any more, even before Rust has recorded listening to it.
    val shown = episodes?.filter { EPISODE_PREFIX + it.id != playing }
    // Pull down to refresh, as on `podcasts` (D70).
    Box(Modifier.fillMaxSize()) {
        LazyColumn(
            Modifier.fillMaxSize().pullToRefresh { model.refresh() },
            state = list,
            contentPadding = PaddingValues(start = Space.margin, end = Space.margin, top = 8.dp, bottom = 20.dp),
        ) {
            failure?.let { f -> item(key = "failure") { BasicText(failureText(f.failure, f.detail), style = Type.item) } }
            if (shown?.isEmpty() == true) {
                // 06: an empty state is one line of text plus one action.
                item(key = "empty") {
                    Column {
                        BasicText(stringResource(R.string.new_empty), style = Type.item)
                        BasicText(
                            stringResource(R.string.library_refresh),
                            style = Type.item.copy(color = Palette.secondary),
                            modifier = Modifier.tiltPressable { model.refresh() }.padding(vertical = 12.dp),
                        )
                    }
                }
            }
            items(shown.orEmpty(), key = { it.id }) { e ->
                // Plays it and opens now playing (D67, the user 2026-12-14).
                NewRow(core, e) {
                    controller?.let {
                        playEpisode(it, e.id, e.title, e.podcastTitle, null)
                        model.openNowPlaying()
                    }
                }
            }
        }
        if (model.refreshing) ProgressDots(Modifier.padding(top = 2.dp))
    }
}

@Composable
private fun NewRow(
    core: App,
    e: NewEpisode,
    play: () -> Unit,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .tiltPressable(onClick = play)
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
                // One line (D71, the user: the page was crowded).
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            val meta = listOfNotNull(e.podcastTitle, formatDate(e.publishedAt), durationText(e.durationMs))
            BasicText(
                meta.joinToString(stringResource(R.string.list_separator)),
                style = Type.meta.copy(fontSize = NEW_META),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/** `new`'s rows: a little larger and further apart than other lists (D73, the user). */
private val NEW_ART = 52.dp
private val NEW_GAP = 24.dp
private val NEW_TITLE = 21.sp
private val NEW_META = 14.sp
