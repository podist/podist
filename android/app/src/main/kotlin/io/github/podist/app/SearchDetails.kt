// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.PodcastPreview
import io.github.podist.app.core.SearchResult

/** How many of its newest episodes the details show. */
private const val RECENT = 5u

/** How tall the details' artwork is. */
private val DETAILS_ART = 200.dp

/**
 * A search result's details (D65, the user 2026-12-14): its artwork, name, who makes it,
 * subscribe (or open), what it's about and its newest episodes, read from its feed without
 * subscribing. Back returns to the results.
 */
@Composable
fun SearchDetailsScreen(
    core: App,
    model: LibraryModel,
    result: SearchResult,
) {
    var failure by remember(result.feedUrl) { mutableStateOf<Notice.Failed?>(null) }
    val preview by
        produceState<PodcastPreview?>(null, result.feedUrl) {
            value =
                try {
                    core.previewPodcast(result.feedUrl, RECENT)
                } catch (e: AppException) {
                    failure = Notice.Failed(e.failure(), e.message.orEmpty())
                    null
                }
        }
    val podcasts = model.podcasts.orEmpty()
    val mine =
        podcasts.firstOrNull { it.feedUrl == result.feedUrl }
            ?: model.subscribedFrom[result.feedUrl]?.let { id -> podcasts.firstOrNull { it.id == id } }
    Column(Modifier.padding(end = Space.margin)) {
        SearchArtwork(core, preview?.artworkUrl ?: result.artworkUrl, DETAILS_ART)
        Spacer(Modifier.height(Space.rowGap))
        BasicText(preview?.title ?: result.title, style = Type.title, maxLines = 3, overflow = TextOverflow.Ellipsis)
        (preview?.author ?: result.author)?.let { BasicText(it, style = Type.meta) }
        SubscribeAction(model, result.feedUrl, mine, fill = true)
        // A subscribe tapped here that failed: said here.
        model.subscribeFailure
            ?.takeIf { it.first == result.feedUrl }
            ?.let { (_, f) -> BasicText(failureText(f.failure, f.detail), style = Type.body) }
        val p = preview
        when {
            p != null -> {
                p.description?.let {
                    BasicText(
                        it,
                        style = Type.body.copy(color = Palette.secondary),
                        maxLines = DESCRIPTION_LINES,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                if (p.episodes.isNotEmpty()) {
                    Spacer(Modifier.height(Space.rowGap))
                    BasicText(stringResource(R.string.details_recent), style = Type.title)
                    p.episodes.forEach { e ->
                        Column(Modifier.padding(vertical = Space.rowGap / 2)) {
                            BasicText(
                                e.title.ifBlank { stringResource(R.string.podcast_untitled) },
                                style = Type.item,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                            val meta = listOfNotNull(formatDate(e.publishedAt), durationText(e.durationMs))
                            if (meta.isNotEmpty()) {
                                BasicText(meta.joinToString(stringResource(R.string.list_separator)), style = Type.meta)
                            }
                        }
                    }
                }
            }
            failure != null -> failure?.let { BasicText(failureText(it.failure, it.detail), style = Type.body) }
            else -> BasicText(stringResource(R.string.details_loading), style = Type.meta)
        }
    }
}

/** How many lines of description the details show. */
private const val DESCRIPTION_LINES = 8
