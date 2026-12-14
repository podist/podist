// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.DownloadState
import io.github.podist.app.core.EpisodeDetails
import kotlinx.coroutines.launch

/** How large the details' artwork is. */
private val EPISODE_ART = 200.dp

/**
 * An episode's details (D67, the user 2026-12-14: reachable from now playing): its artwork,
 * title, podcast (a tap opens it), where you are with it, play or resume (which opens now
 * playing), download, mark played, and its description.
 */
@Composable
fun EpisodeDetailsScreen(
    core: App,
    model: LibraryModel,
    controller: MediaController?,
    episode: Long,
) {
    var failure by remember(episode) { mutableStateOf<Notice.Failed?>(null) }
    var reloads by remember { mutableIntStateOf(0) }
    val scope = rememberCoroutineScope()
    val d by
        produceState<EpisodeDetails?>(null, episode, reloads, model.downloadsChanged) {
            value =
                try {
                    core.episodeDetails(episode)
                } catch (e: AppException) {
                    failure = Notice.Failed(e.failure(), e.message.orEmpty())
                    null
                }
        }
    Column(Modifier.padding(end = Space.margin)) {
        val px = with(LocalDensity.current) { EPISODE_ART.roundToPx() }
        val art = rememberArtwork(episode, px) { core.episodeArtwork(episode, ArtworkSize.MEDIUM) }
        Box(Modifier.size(EPISODE_ART)) { Artwork(art, Modifier.size(EPISODE_ART)) }
        Spacer(Modifier.height(Space.rowGap))
        failure?.let { BasicText(failureText(it.failure, it.detail), style = Type.body) }
        val e = d ?: return@Column
        BasicText(
            e.title.ifBlank { stringResource(R.string.podcast_untitled) },
            style = Type.title,
            maxLines = 4,
            overflow = TextOverflow.Ellipsis,
        )
        BasicText(
            e.podcastTitle,
            style = Type.item.copy(color = Palette.secondary),
            modifier =
                Modifier
                    .tiltPressable {
                        model.podcasts?.firstOrNull { it.id == e.podcast }?.let { model.screen = Screen.Podcast(it) }
                    }.padding(vertical = 8.dp),
        )
        val meta =
            listOfNotNull(
                stringResource(R.string.episode_played).takeIf { e.played },
                formatDate(e.publishedAt),
                durationText(e.durationMs),
            )
        if (meta.isNotEmpty()) BasicText(meta.joinToString(stringResource(R.string.list_separator)), style = Type.meta)
        Spacer(Modifier.height(Space.rowGap))
        val playLabel =
            if (e.positionMs > 0uL && !e.played) {
                stringResource(R.string.episode_resume_from, formatPosition(e.positionMs))
            } else {
                stringResource(R.string.episode_play)
            }
        Action(playLabel) {
            controller?.let { c ->
                playEpisode(c, e.id, e.title, e.podcastTitle, e.positionMs.toLong())
                model.openNowPlaying()
            }
        }
        // A download running: how far it has got; done: said so; else the action.
        val progress = rememberLoadingProgress(core, e.id, e.id in model.downloading || e.download == DownloadState.PARTIAL)
        var wasRunning by remember { mutableStateOf(false) }
        LaunchedEffect(progress != null) {
            if (progress == null && wasRunning) model.downloadEnded()
            wasRunning = progress != null
        }
        when {
            progress != null -> BasicText(downloadingText(progress), style = Type.meta, modifier = Modifier.padding(vertical = 8.dp))
            e.id in model.downloading ->
                BasicText(stringResource(R.string.episode_downloading), style = Type.meta, modifier = Modifier.padding(vertical = 8.dp))
            e.download == DownloadState.COMPLETE ->
                BasicText(stringResource(R.string.episode_downloaded), style = Type.meta, modifier = Modifier.padding(vertical = 8.dp))
            else -> {
                val resume = e.download == DownloadState.FAILED || e.download == DownloadState.PARTIAL
                Action(stringResource(if (resume) R.string.episode_download_resume else R.string.episode_download)) {
                    model.download(e.podcast, e.id)
                }
            }
        }
        Action(stringResource(if (e.played) R.string.episode_mark_unplayed else R.string.episode_mark_played)) {
            scope.launch {
                try {
                    core.markPlayed(e.id, !e.played)
                    reloads++
                } catch (x: AppException) {
                    failure = Notice.Failed(x.failure(), x.message.orEmpty())
                }
            }
        }
        e.description?.let {
            Spacer(Modifier.height(Space.rowGap))
            BasicText(it, style = Type.body.copy(color = Palette.secondary))
        }
    }
}
