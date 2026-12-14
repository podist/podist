// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.os.Bundle
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.DownloadState
import io.github.podist.app.core.EpisodeOrder
import io.github.podist.app.core.EpisodeSummary
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.core.PodcastSettings
import io.github.podist.app.core.PodcastSummary
import io.github.podist.app.core.SearchResult
import io.github.podist.app.playback.EPISODE_PREFIX
import io.github.podist.app.playback.EXTRA_POSITION
import io.github.podist.app.playback.PlayerEvents
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale

/** Link color until the design pass (M7). */
private val LINK = Color(0xFF33B5E5)

/**
 * The pivot's `podcasts` page: search, refresh, the podcasts, and `more` (D64). State lives
 * in [LibraryModel].
 */
@Composable
fun LibraryScreen(
    model: LibraryModel,
    style: TextStyle,
    core: App,
) {
    Column {
        Action(stringResource(R.string.library_search)) { model.openSearch() }
        Action(stringResource(R.string.library_refresh)) { model.refresh() }
        Notice(model, style)
        Spacer(Modifier.height(Space.rowGap))
        val list = model.podcasts
        when {
            list == null -> {}
            list.isEmpty() -> BasicText(stringResource(R.string.library_empty), style = style)
            else ->
                list.forEach { p ->
                    // Row artwork: 44 dp, square, no rounded corners (06); rows 14 dp apart.
                    Row(
                        Modifier
                            .fillMaxWidth()
                            .tiltPressable { model.screen = Screen.Podcast(p) }
                            .padding(end = Space.margin, top = Space.rowGap / 2, bottom = Space.rowGap / 2),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        val px = with(LocalDensity.current) { Space.rowArt.roundToPx() }
                        val art = rememberArtwork(p.id, px) { core.podcastArtwork(p.id, ArtworkSize.SMALL) }
                        Box(Modifier.size(Space.rowArt)) { Artwork(art, Modifier.size(Space.rowArt)) }
                        Spacer(Modifier.width(Space.rowGap))
                        BasicText(
                            p.title.ifBlank { p.feedUrl },
                            style = Type.listTitle,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
        }
        Spacer(Modifier.height(Space.rowGap))
        Action(stringResource(R.string.library_more)) { model.screen = Screen.More }
    }
}

/** The library's last notice (busy, a failure, what a refresh did). */
@Composable
private fun Notice(
    model: LibraryModel,
    style: TextStyle,
) {
    when (val n = model.notice) {
        null -> {}
        Notice.Busy -> BasicText(stringResource(R.string.library_busy), style = style)
        is Notice.Failed -> BasicText(failureText(n.failure, n.detail), style = style)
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
}

/** Less-used things (D64): add a podcast by its feed URL, the debug player. */
@Composable
fun MoreScreen(
    model: LibraryModel,
    style: TextStyle,
) {
    var url by rememberSaveable { mutableStateOf("") }
    // Its own notices only: not what the library's last action left.
    LaunchedEffect(Unit) { model.clearNotice() }
    Column {
        BasicText(stringResource(R.string.more_title), style = Type.title)
        Spacer(Modifier.height(Space.rowGap))
        BasicText(stringResource(R.string.library_feed_url), style = Type.body.copy(color = Palette.secondary))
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
                    .padding(end = Space.margin)
                    .border(1.dp, Palette.secondary)
                    .padding(8.dp),
        )
        Action(stringResource(R.string.library_subscribe)) {
            // Done: back to the library, where the new podcast shows.
            if (url.isNotBlank()) {
                model.subscribe(url) {
                    url = ""
                    model.screen = Screen.Library
                }
            }
        }
        Notice(model, style)
        Spacer(Modifier.height(Space.rowGap))
        Action(stringResource(R.string.library_debug_player)) { model.screen = Screen.Debug }
    }
}

/**
 * Find podcasts by name (03, R7) and subscribe, searching as you type (D64). Adding by feed
 * URL is on `more`.
 */
@Composable
fun SearchScreen(
    core: App,
    model: LibraryModel,
    style: TextStyle,
) {
    var term by rememberSaveable { mutableStateOf(model.searchTerm) }
    val dim = Type.body.copy(color = Palette.secondary)
    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    LaunchedEffect(Unit) {
        model.clearNotice()
        model.reload()
        // Ready to type (D64): the cursor in the field, the keyboard up, each time search is
        // opened; not when coming back to the results from a result's details.
        if (model.focusSearch) {
            model.focusSearch = false
            focus.requestFocus()
            keyboard?.show()
        }
    }
    // Search as you type (D64): once typing pauses, from two characters; a newer term
    // cancels the search before it.
    LaunchedEffect(term) {
        val t = term.trim()
        // Already searched, unless it failed: then typing it again retries.
        if (t == model.searchTerm && model.searchFailure == null) return@LaunchedEffect
        if (t.length < MIN_SEARCH) {
            model.clearSearch()
            return@LaunchedEffect
        }
        delay(SEARCH_PAUSE_MS)
        model.search(t)
    }
    val results = model.searchResults
    val podcasts = model.podcasts.orEmpty()
    val byUrl = podcasts.associateBy { it.feedUrl }
    val byId = podcasts.associateBy { it.id }
    // Lazy (D65): only the rows on screen fetch their artwork.
    LazyColumn(
        Modifier.fillMaxSize(),
        state = model.searchList,
        contentPadding = PaddingValues(start = Space.margin, top = 20.dp, bottom = 20.dp),
    ) {
        item(key = "field") {
            Column {
                BasicText(stringResource(R.string.search_title), style = Type.title)
                Spacer(Modifier.height(16.dp))
                BasicTextField(
                    value = term,
                    onValueChange = { term = it },
                    singleLine = true,
                    textStyle = style,
                    cursorBrush = SolidColor(style.color),
                    // Enter puts the keyboard away (the search already runs), and retries a
                    // search that failed.
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions =
                        KeyboardActions(onSearch = {
                            keyboard?.hide()
                            val t = term.trim()
                            if (model.searchFailure != null && t.length >= MIN_SEARCH) model.search(t)
                        }),
                    modifier =
                        Modifier
                            .focusRequester(focus)
                            .fillMaxWidth()
                            .padding(end = Space.margin)
                            .border(1.dp, Palette.secondary)
                            .padding(8.dp),
                )
                model.searchFailure?.let {
                    val text =
                        if (it.failure == Failure.NETWORK) {
                            stringResource(R.string.error_search_network)
                        } else {
                            failureText(it.failure, it.detail)
                        }
                    BasicText(text, style = style)
                }
                model.subscribeFailure?.let { (_, f) -> BasicText(failureText(f.failure, f.detail), style = style) }
                Spacer(Modifier.height(16.dp))
                when {
                    results == null -> BasicText(stringResource(R.string.search_searching), style = dim)
                    results.isEmpty() && model.searchTerm.isNotBlank() && model.searchFailure == null ->
                        BasicText(stringResource(R.string.search_nothing), style = style)
                }
            }
        }
        items(results.orEmpty(), key = { it.feedUrl }) { r ->
            SearchRow(core, model, r, byUrl[r.feedUrl] ?: model.subscribedFrom[r.feedUrl]?.let { byId[it] })
        }
    }
}

/** Order, speed and unsubscribe (06; more settings come with their features). */
@Composable
private fun PodcastSettingsSection(
    s: PodcastSettings,
    dim: TextStyle,
    link: TextStyle,
    change: (suspend () -> Unit) -> Unit,
    core: App,
    podcast: Long,
    model: LibraryModel,
) {
    var confirming by remember(podcast) { mutableStateOf(false) }
    // A second tap confirms only soon after the first.
    LaunchedEffect(confirming) {
        if (confirming) {
            delay(4_000)
            confirming = false
        }
    }
    val effective =
        stringResource(
            if (s.effectiveOrder == EpisodeOrder.OLDEST_FIRST) R.string.order_oldest_first else R.string.order_newest_first,
        )
    val order = if (s.order == null) stringResource(R.string.order_from_feed, effective) else effective
    Column(Modifier.padding(top = 8.dp)) {
        // Cycles: from the feed → oldest first → newest first → from the feed.
        BasicText(
            stringResource(R.string.settings_order, order),
            style = link,
            modifier =
                Modifier
                    .clickable {
                        val next =
                            when (s.order) {
                                null -> EpisodeOrder.OLDEST_FIRST
                                EpisodeOrder.OLDEST_FIRST -> EpisodeOrder.NEWEST_FIRST
                                EpisodeOrder.NEWEST_FIRST -> null
                            }
                        change { core.setPodcastOrder(podcast, next) }
                    }.padding(vertical = 6.dp),
        )
        Row {
            BasicText(
                stringResource(R.string.settings_speed, s.speed),
                style = dim,
                modifier = Modifier.padding(vertical = 6.dp, horizontal = 0.dp),
            )
            for ((label, step) in listOf(R.string.settings_slower to -0.1f, R.string.settings_faster to 0.1f)) {
                BasicText(
                    stringResource(label),
                    style = link.copy(fontSize = Type.item.fontSize),
                    modifier =
                        Modifier
                            .heightIn(min = Space.touch)
                            .wrapContentHeight()
                            .clickable {
                                // Steps of 0.1x within 0.5–3.0x (06); rounded so steps don't drift.
                                val next = (Math.round((s.speed + step) * 10) / 10f).coerceIn(0.5f, 3.0f)
                                change { core.setPodcastSpeed(podcast, next) }
                            }.padding(horizontal = 16.dp),
                )
            }
        }
        BasicText(
            stringResource(if (s.autoPlayNext) R.string.settings_auto_play_on else R.string.settings_auto_play_off),
            style = link,
            modifier =
                Modifier
                    .clickable { change { core.setPodcastAutoPlay(podcast, !s.autoPlayNext) } }
                    .padding(vertical = 6.dp),
        )
        // Skip intro: off · 15 · 30 · 45 · 60 · 90 s (06); count as played near the end.
        val skips = listOf(0u, 15u, 30u, 45u, 60u, 90u)
        val tails = listOf(0u, 15u, 30u, 60u, 120u)

        fun next(
            options: List<UInt>,
            current: UInt,
        ) = options.firstOrNull { it > current } ?: options.first()
        BasicText(
            if (s.skipStartS == 0u) {
                stringResource(R.string.settings_skip_off)
            } else {
                stringResource(R.string.settings_skip, s.skipStartS.toInt())
            },
            style = link,
            modifier =
                Modifier
                    .clickable {
                        change { core.setPodcastSkipAndTail(podcast, next(skips, s.skipStartS), s.playedTailS) }
                    }.padding(vertical = 6.dp),
        )
        BasicText(
            if (s.playedTailS == 0u) {
                stringResource(R.string.settings_tail_off)
            } else {
                stringResource(R.string.settings_tail, s.playedTailS.toInt())
            },
            style = link,
            modifier =
                Modifier
                    .clickable {
                        change { core.setPodcastSkipAndTail(podcast, s.skipStartS, next(tails, s.playedTailS)) }
                    }.padding(vertical = 6.dp),
        )
        BasicText(
            stringResource(if (confirming) R.string.settings_unsubscribe_confirm else R.string.settings_unsubscribe),
            style = link,
            modifier =
                Modifier
                    .clickable {
                        if (confirming) model.unsubscribe(podcast) else confirming = true
                    }.padding(vertical = 6.dp),
        )
    }
}

@Composable
internal fun failureText(
    failure: Failure,
    detail: String,
): String =
    when (failure) {
        Failure.NETWORK -> stringResource(R.string.error_network)
        Failure.NOT_A_FEED -> stringResource(R.string.error_not_a_feed)
        Failure.INTERNAL -> stringResource(R.string.error_internal, detail)
    }

/**
 * A podcast and its episodes in its order. An episode can be downloaded here; playing
 * comes with streaming (D45).
 */
@Composable
fun PodcastScreen(
    core: App,
    model: LibraryModel,
    events: PlayerEvents,
    controller: MediaController?,
    podcast: PodcastSummary,
    style: TextStyle,
) {
    val player by events.playerState.collectAsState()

    /** Plays through the playback service, like every other control (05). */
    fun play(e: EpisodeSummary) {
        val c = controller ?: return
        playEpisode(c, e.id, e.title, podcast.title, e.positionMs.toLong())
        model.openNowPlaying()
    }
    var episodes by remember { mutableStateOf<List<EpisodeSummary>?>(null) }
    var error by remember { mutableStateOf<Notice.Failed?>(null) }
    var settings by remember { mutableStateOf<PodcastSettings?>(null) }
    val scope = rememberCoroutineScope()

    var changing by remember { mutableStateOf(false) }

    /**
     * Runs a settings change, then reloads the settings (and with them the episode order).
     * One at a time: each change steps from the settings the last one left, so quick taps
     * neither lose steps nor undo each other.
     */
    fun change(action: suspend () -> Unit) {
        if (changing) return
        changing = true
        scope.launch {
            try {
                action()
                settings = core.podcastSettings(podcast.id)
            } catch (e: AppException) {
                error = Notice.Failed(e.failure(), e.message.orEmpty())
            }
            changing = false
        }
    }
    // Also when the player's speed changes: D39 saves it from the notification too.
    LaunchedEffect(podcast.id, player?.speed) {
        try {
            settings = core.podcastSettings(podcast.id)
        } catch (e: AppException) {
            error = Notice.Failed(e.failure(), e.message.orEmpty())
        }
    }
    // Also when playback pauses or stops: the "resume" positions change then.
    LaunchedEffect(podcast.id, model.downloadsChanged, settings?.effectiveOrder, player?.state) {
        try {
            episodes = core.episodes(podcast.id)
            // Positions are saved off the player's thread: read once more after that lands.
            delay(700)
            episodes = core.episodes(podcast.id)
        } catch (e: AppException) {
            error = Notice.Failed(e.failure(), e.message.orEmpty())
        }
    }
    val dim = Type.body.copy(color = Palette.secondary)
    val link = dim.copy(color = LINK)
    val list = episodes
    val separator = stringResource(R.string.list_separator)
    // Lazy: only the rows on screen are laid out (a podcast can have hundreds of episodes),
    // and only they follow the player's state while it plays.
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = Space.margin, top = 20.dp, bottom = 20.dp),
    ) {
        item(key = "header") {
            Column {
                val px = with(LocalDensity.current) { 160.dp.roundToPx() }
                val art = rememberArtwork(podcast.id, px) { core.podcastArtwork(podcast.id, ArtworkSize.MEDIUM) }
                Artwork(art, Modifier.padding(bottom = 12.dp).size(160.dp))
                BasicText(podcast.title.ifBlank { podcast.feedUrl }, style = Type.title)
                settings?.let { s -> PodcastSettingsSection(s, dim, link, ::change, core, podcast.id, model) }
                Spacer(Modifier.height(16.dp))
                val podcastFailure = model.podcastFailure?.takeIf { it.first == podcast.id }?.second
                (error ?: podcastFailure)?.let { BasicText(failureText(it.failure, it.detail), style = style) }
                if (list != null && list.isEmpty()) BasicText(stringResource(R.string.podcast_no_episodes), style = style)
            }
        }
        items(list.orEmpty(), key = { it.id }) { e ->
            Column(Modifier.padding(bottom = 12.dp, end = Space.margin)) {
                BasicText(
                    e.title.ifBlank { stringResource(R.string.podcast_untitled) },
                    style = style,
                    modifier = Modifier.clickable { play(e) },
                )
                val current = player?.itemId == e.id.toULong()
                if (!current && e.positionMs > 0uL) {
                    BasicText(
                        stringResource(R.string.episode_resume, formatPosition(e.positionMs)),
                        style = dim,
                    )
                }
                player?.takeIf { it.itemId == e.id.toULong() }?.let { p ->
                    val at = formatPosition(p.positionMs)
                    val text =
                        when (p.state) {
                            PlaybackState.PLAYING -> stringResource(R.string.episode_playing, at)
                            PlaybackState.PAUSED -> stringResource(R.string.episode_paused, at)
                            PlaybackState.BUFFERING -> stringResource(R.string.episode_loading)
                            PlaybackState.ENDED -> stringResource(R.string.episode_finished)
                            PlaybackState.IDLE -> null
                        }
                    text?.let { BasicText(it, style = Type.body.copy(color = LINK)) }
                }
                val details = listOfNotNull(formatDate(e.publishedAt), durationText(e.durationMs))
                if (details.isNotEmpty()) BasicText(details.joinToString(separator), style = dim)
                Row {
                    if (e.played) BasicText(stringResource(R.string.episode_played), style = dim)
                    BasicText(
                        stringResource(if (e.played) R.string.episode_mark_unplayed else R.string.episode_mark_played),
                        style = link,
                        modifier =
                            Modifier
                                .clickable {
                                    scope.launch {
                                        try {
                                            core.markPlayed(e.id, !e.played)
                                            episodes = core.episodes(podcast.id)
                                        } catch (x: AppException) {
                                            error = Notice.Failed(x.failure(), x.message.orEmpty())
                                        }
                                    }
                                }.padding(start = if (e.played) 16.dp else 0.dp, top = 2.dp, bottom = 2.dp),
                    )
                }
                // A download running (started here, or by playing it): how far it has got.
                val progress =
                    rememberLoadingProgress(
                        core,
                        e.id,
                        e.id in model.downloading || e.download == DownloadState.PARTIAL,
                    )
                // It ended (finished or failed): the row's state is stale until a reload.
                var wasRunning by remember { mutableStateOf(false) }
                LaunchedEffect(progress != null) {
                    if (progress == null && wasRunning) model.downloadEnded()
                    wasRunning = progress != null
                }
                when {
                    progress != null -> BasicText(downloadingText(progress), style = dim)
                    e.id in model.downloading -> BasicText(stringResource(R.string.episode_downloading), style = dim)
                    e.download == DownloadState.COMPLETE ->
                        BasicText(stringResource(R.string.episode_downloaded), style = dim)
                    else -> {
                        val label =
                            if (e.download == DownloadState.FAILED || e.download == DownloadState.PARTIAL) {
                                R.string.episode_download_resume
                            } else {
                                R.string.episode_download
                            }
                        BasicText(
                            stringResource(label),
                            style = link,
                            modifier = Modifier.clickable { model.download(podcast.id, e.id) }.padding(vertical = 4.dp),
                        )
                    }
                }
            }
        }
    }
}

/**
 * A search result (D65): artwork, the name and who makes it, and the action beside them;
 * a tap on the rest opens its details. [mine]: the podcast it already is in the library.
 */
@Composable
private fun SearchRow(
    core: App,
    model: LibraryModel,
    r: SearchResult,
    mine: PodcastSummary?,
) {
    Row(
        Modifier
            .fillMaxWidth()
            .tiltPressable { model.screen = Screen.SearchDetails(r) }
            .padding(end = Space.margin, top = Space.rowGap / 2, bottom = Space.rowGap / 2),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        SearchArtwork(core, r.artworkUrl, Space.rowArt)
        Spacer(Modifier.width(Space.rowGap))
        Column(Modifier.weight(1f)) {
            BasicText(r.title, style = Type.listTitle, maxLines = 2, overflow = TextOverflow.Ellipsis)
            val details =
                listOfNotNull(
                    r.author,
                    r.episodeCount?.let { pluralStringResource(R.plurals.search_episodes, it.toInt(), it.toInt()) },
                )
            if (details.isNotEmpty()) {
                BasicText(details.joinToString(stringResource(R.string.list_separator)), style = Type.meta, maxLines = 1)
            }
        }
        SubscribeAction(model, r.feedUrl, mine, fill = false)
    }
}

/** Subscribe, or open it if it's in the library, or that it's being subscribed to. */
@Composable
fun SubscribeAction(
    model: LibraryModel,
    feedUrl: String,
    mine: PodcastSummary?,
    fill: Boolean,
) {
    when {
        feedUrl in model.subscribing ->
            BasicText(
                stringResource(R.string.search_subscribing),
                style = Type.meta,
                modifier = Modifier.padding(start = Space.rowGap),
            )
        mine != null -> Action(stringResource(R.string.search_open), fill = fill) { model.screen = Screen.Podcast(mine) }
        else -> Action(stringResource(R.string.library_subscribe), fill = fill) { model.subscribeResult(feedUrl) }
    }
}

/** A search result's artwork at [size], square; nothing while loading or when there's none. */
@Composable
fun SearchArtwork(
    core: App,
    url: String?,
    size: Dp,
) {
    val px = with(LocalDensity.current) { size.roundToPx() }
    val art =
        rememberArtwork(url, px) {
            url?.let {
                val size =
                    when {
                        px > MEDIUM_PX -> ArtworkSize.LARGE
                        px > SMALL_PX -> ArtworkSize.MEDIUM
                        else -> ArtworkSize.SMALL
                    }
                core.artworkForUrl(it, size)
            }
        }
    Box(Modifier.size(size)) { Artwork(art, Modifier.size(size)) }
}

/** The stored sizes' edges: above one, the next size up. */
private const val SMALL_PX = 192
private const val MEDIUM_PX = 512

/** Search waits for typing to pause this long, and needs this many characters (D64). */
private const val SEARCH_PAUSE_MS = 400L
private const val MIN_SEARCH = 2

private val DATE = DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM)

private fun formatPosition(ms: ULong?): String {
    val total = ((ms ?: 0uL) / 1000uL).toLong()
    val h = total / 3600
    val m = total % 3600 / 60
    val sec = total % 60
    return if (h > 0) String.format(Locale.ROOT, "%d:%02d:%02d", h, m, sec) else String.format(Locale.ROOT, "%d:%02d", m, sec)
}

internal fun formatDate(seconds: Long?): String? =
    seconds?.let {
        Instant
            .ofEpochSecond(it)
            .atZone(ZoneId.systemDefault())
            .toLocalDate()
            .format(DATE)
    }

@Composable
internal fun durationText(ms: Long?): String? {
    if (ms == null || ms <= 0) return null
    val minutes = ((ms + 30_000) / 60_000).toInt()
    return if (minutes < 60) {
        stringResource(R.string.podcast_minutes, minutes)
    } else {
        stringResource(R.string.podcast_hours_minutes, minutes / 60, minutes % 60)
    }
}

/** Plays a library episode; [positionMs] is shown while it opens, until Rust reports where it resumed. */
fun playEpisode(
    controller: MediaController,
    id: Long,
    title: String,
    podcastTitle: String,
    positionMs: Long?,
) {
    val metadata =
        MediaMetadata
            .Builder()
            .setTitle(title)
            .setArtist(podcastTitle)
    positionMs?.let { ms -> metadata.setExtras(Bundle().apply { putLong(EXTRA_POSITION, ms) }) }
    controller.setMediaItem(
        MediaItem
            .Builder()
            .setMediaId(EPISODE_PREFIX + id)
            .setMediaMetadata(metadata.build())
            .build(),
    )
    controller.prepare()
    controller.play()
}
