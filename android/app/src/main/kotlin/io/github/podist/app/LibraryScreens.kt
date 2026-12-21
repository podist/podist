// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.os.Bundle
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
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
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import io.github.podist.app.core.PodcastSummary
import io.github.podist.app.core.SearchResult
import io.github.podist.app.playback.EPISODE_PREFIX
import io.github.podist.app.playback.EXTRA_POSITION
import kotlinx.coroutines.delay
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale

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
        val list = model.podcasts
        // In progress first (D87), when something is: one tap from opening the app.
        // Capped like the page it opens.
        val startedTotal = minOf(list.orEmpty().sumOf { it.inProgress.toInt() }, IN_PROGRESS_LISTED)
        // Their artwork for the row's glyph: the latest four, again after every load.
        // Null until first read; a failed read keeps what was shown.
        val latest =
            produceState<List<Long>?>(null, core, model.loads, startedTotal) {
                try {
                    value =
                        if (startedTotal > 0) {
                            core.inProgressEpisodes(IN_PROGRESS_SHOWN.toUInt()).map { it.id }
                        } else {
                            emptyList()
                        }
                } catch (e: AppException) {
                    // The artwork is decoration: the row still opens the page.
                }
            }.value
        if (startedTotal > 0) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .tiltPressable { model.screen = Screen.InProgress }
                    .padding(top = Space.podcastGap / 2, bottom = Space.podcastGap / 2, end = Space.margin),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                InProgressArtwork(core, latest, Space.podcastArt)
                Spacer(Modifier.width(Space.rowGap))
                Column {
                    BasicText(stringResource(R.string.in_progress_title), style = Type.listTitle)
                    BasicText(
                        pluralStringResource(R.plurals.in_progress_episodes, startedTotal, startedTotal),
                        style = Type.body.copy(color = accent),
                    )
                }
            }
        }
        when {
            list == null -> {}
            list.isEmpty() -> BasicText(stringResource(R.string.library_empty), style = style)
            else ->
                list.forEach { p ->
                    // Your podcasts first (D66): bigger artwork with its reflection, rows
                    // further apart than other lists (D69: further still).
                    Box(
                        Modifier
                            .fillMaxWidth()
                            .tiltPressable { model.screen = Screen.Podcast(p) }
                            .padding(top = Space.podcastGap / 2, bottom = Space.podcastGap / 2),
                    ) {
                        val px = with(LocalDensity.current) { Space.podcastArt.roundToPx() }
                        val art = rememberArtwork(p.id, px) { core.podcastArtwork(p.id, ArtworkSize.SMALL) }
                        // Like now playing: the artwork stands on its reflection; the name lines
                        // up with the artwork, not the reflection.
                        Row(Modifier.padding(end = Space.margin)) {
                            ReflectedArtwork(art, Space.podcastArt, Reflection.FLOOR)
                            Spacer(Modifier.width(Space.rowGap))
                            // At least the artwork's height, centered on it; taller for long names or large text.
                            Column(Modifier.heightIn(min = Space.podcastArt), verticalArrangement = Arrangement.Center) {
                                // Its episodes on `new` (D70) and in progress (D87), one line.
                                val new = p.newEpisodes.toInt()
                                val started = p.inProgress.toInt()
                                val counts =
                                    listOfNotNull(
                                        new.takeIf { it > 0 }?.let { pluralStringResource(R.plurals.podcast_new_episodes, it, it) },
                                        started.takeIf { it > 0 }?.let { pluralStringResource(R.plurals.podcast_in_progress, it, it) },
                                    )
                                BasicText(
                                    p.title.ifBlank { p.feedUrl },
                                    style = Type.listTitle,
                                    maxLines = if (counts.isNotEmpty()) 1 else 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                if (counts.isNotEmpty()) {
                                    BasicText(
                                        counts.joinToString(stringResource(R.string.list_separator)),
                                        style = Type.body.copy(color = accent),
                                    )
                                }
                            }
                        }
                    }
                }
        }
        // Then the actions, set apart from your podcasts (D66); refresh is a pull down.
        Spacer(Modifier.height(Space.sectionGap))
        Action(stringResource(R.string.library_search)) { model.openSearch() }
        Action(stringResource(R.string.library_settings)) { model.screen = Screen.Settings }
    }
}

/** That a library action is under way (failures are toasts, D72). */
@Composable
private fun Notice(
    model: LibraryModel,
    style: TextStyle,
) {
    // Busy only: failures are toasts (D72).
    if (model.notice == Notice.Busy) BasicText(stringResource(R.string.library_busy), style = style)
}

/**
 * Add a podcast by its feed URL (D103): a panel over search, from the line under its field.
 * Back or a tap outside closes it; [onSubscribed] once the subscribe is done.
 */
@Composable
private fun FeedUrlPopover(
    model: LibraryModel,
    style: TextStyle,
    onClose: () -> Unit,
    onSubscribed: () -> Unit,
) {
    var url by rememberSaveable { mutableStateOf("") }
    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current

    fun subscribe() {
        if (url.isBlank()) return
        model.subscribe(url.trim(), onSubscribed)
    }
    Dialog(onDismissRequest = onClose, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        LaunchedEffect(Unit) {
            focus.requestFocus()
            keyboard?.show()
        }
        Column(
            Modifier
                .fillMaxWidth()
                .padding(horizontal = Space.margin)
                .background(Palette.ghost)
                .padding(start = Space.margin, top = 20.dp),
        ) {
            BasicText(stringResource(R.string.library_feed_url), style = Type.title)
            Spacer(Modifier.height(16.dp))
            LineField(
                value = url,
                onValueChange = { url = it },
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { subscribe() }),
                modifier = Modifier.focusRequester(focus).padding(end = Space.margin),
            )
            Notice(model, style)
            Action(stringResource(R.string.library_subscribe)) { subscribe() }
        }
    }
}

/**
 * Find podcasts by name (03, R7) and subscribe, searching as you type (D64). Adding by feed
 * URL is a pop-over from the line under the field (D103).
 */
@Composable
fun SearchScreen(
    core: App,
    model: LibraryModel,
    style: TextStyle,
) {
    var term by rememberSaveable { mutableStateOf(model.searchTerm) }
    var addingUrl by rememberSaveable { mutableStateOf(false) }
    if (addingUrl) {
        FeedUrlPopover(model, style, onClose = { addingUrl = false }) {
            // Only if still waiting on it: closed meanwhile (back, a tap outside) or left
            // search, the user has moved on and stays where they are.
            if (addingUrl && model.screen == Screen.Search) {
                addingUrl = false
                model.screen = Screen.Library
            }
        }
    }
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
                LineField(
                    value = term,
                    onValueChange = { term = it },
                    // Enter puts the keyboard away (the search already runs), and retries a
                    // search that failed.
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions =
                        KeyboardActions(onSearch = {
                            keyboard?.hide()
                            val t = term.trim()
                            if (model.searchFailure != null && t.length >= MIN_SEARCH) model.search(t)
                        }),
                    modifier = Modifier.focusRequester(focus).padding(end = Space.margin),
                )
                // Rarely needed, so quiet: a dim line, not an action.
                Box(
                    Modifier
                        .heightIn(min = Space.touch)
                        .tiltPressable { addingUrl = true },
                    contentAlignment = Alignment.CenterStart,
                ) { BasicText(stringResource(R.string.search_add_feed_url), style = dim) }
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

internal fun formatPosition(ms: ULong?): String {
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
    controller.setMediaItem(episodeItem(id, title, podcastTitle, positionMs))
    controller.prepare()
    controller.play()
}

/** A library episode as the session's item; [positionMs] is shown while it opens. */
fun episodeItem(
    id: Long,
    title: String,
    podcastTitle: String,
    positionMs: Long?,
): MediaItem {
    val metadata =
        MediaMetadata
            .Builder()
            .setTitle(title)
            .setArtist(podcastTitle)
    positionMs?.let { ms -> metadata.setExtras(Bundle().apply { putLong(EXTRA_POSITION, ms) }) }
    return MediaItem
        .Builder()
        .setMediaId(EPISODE_PREFIX + id)
        .setMediaMetadata(metadata.build())
        .build()
}

/**
 * Opened with nothing in the player (the app was gone, D72): the episode played last goes
 * back in, paused where it stopped, so the mini player shows it. Not loaded: nothing is read
 * or fetched until play.
 */
suspend fun restoreLastPlayed(
    controller: MediaController,
    core: App,
) {
    if (controller.currentMediaItem != null) return
    val last =
        try {
            core.lastPlayed()
        } catch (e: AppException) {
            null
        } ?: return
    // Something may have started meanwhile.
    if (controller.currentMediaItem != null) return
    val at = last.positionMs.toLong()
    // No start position: Rust picks where it starts on load (resume, skip intro, R15).
    controller.setMediaItem(episodeItem(last.episode, last.title, last.podcastTitle, at))
}
