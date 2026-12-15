// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.activity.compose.BackHandler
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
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
import io.github.podist.app.playback.PlayerEvents
import io.github.podist.app.work.DownloadWorker
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Skip intro's choices, in seconds (D67: up to 5 min). */
private val SKIPS = listOf(0u, 15u, 30u, 45u, 60u, 90u, 120u, 150u, 180u, 240u, 300u)

/** Count as played's choices: seconds before the end. */
private val TAILS = listOf(0u, 15u, 30u, 60u, 120u)

/**
 * A podcast (06, D67 first pass): its artwork and name over an `episodes · settings` pivot.
 * An episode's row plays it and opens now playing; its chevron opens its details. Settings
 * with several values open a list picker.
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
    var episodes by remember { mutableStateOf<List<EpisodeSummary>?>(null) }
    var error by remember { mutableStateOf<Notice.Failed?>(null) }
    var settings by remember { mutableStateOf<PodcastSettings?>(null) }
    var picking by remember { mutableStateOf<Picking?>(null) }
    // A picker belongs to this screen: gone when another (now playing) is drawn over it,
    // or its back handler would take that screen's back.
    LaunchedEffect(model.screen) { if (model.screen !is Screen.Podcast) picking = null }
    val scope = rememberCoroutineScope()
    var changing by remember { mutableStateOf(false) }
    // Played episodes are hidden until asked for (D72).
    var showPlayed by remember(podcast.id) { mutableStateOf(false) }
    // Episodes picked with a long press, for one action on them all (D72).
    var selected by remember(podcast.id) { mutableStateOf(emptySet<Long>()) }
    var reloads by remember { mutableIntStateOf(0) }
    val shown = if (showPlayed) episodes.orEmpty() else episodes.orEmpty().filter { !it.played }
    // What's no longer shown (hidden as played, or gone in a reload) isn't selected.
    LaunchedEffect(shown) { selected = selected.filter { id -> shown.any { it.id == id } }.toSet() }
    BackHandler(enabled = selected.isNotEmpty() && model.screen is Screen.Podcast) { selected = emptySet() }

    /**
     * Runs a settings change, then reloads the settings (and with them the episode order).
     * One at a time: each change steps from the settings the last one left.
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

    /** Plays through the playback service, like every other control (05), and opens it. */
    fun play(e: EpisodeSummary) {
        val c = controller ?: return
        playEpisode(c, e.id, e.title, podcast.title, e.positionMs.toLong())
        model.openNowPlaying()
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
    LaunchedEffect(podcast.id, model.downloadsChanged, settings?.effectiveOrder, player?.state, reloads) {
        try {
            episodes = core.episodes(podcast.id)
            // Positions are saved off the player's thread: read once more after that lands.
            delay(SAVE_SETTLE_MS)
            episodes = core.episodes(podcast.id)
        } catch (e: AppException) {
            error = Notice.Failed(e.failure(), e.message.orEmpty())
        }
    }
    Box(Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize()) {
            PodcastHeader(core, podcast)
            // Failures are toasts (D72).
            FailureToast(error) { error = null }
            FailureToast(model.podcastFailure?.takeIf { it.first == podcast.id }?.second) { model.clearPodcastFailure() }
            val labels = listOf(stringResource(R.string.podcast_episodes), stringResource(R.string.podcast_settings))
            val pivot = rememberPivotState(labels.size, 0)
            // Selecting belongs to the episodes page: leaving it ends it (the bar would cover
            // settings, and back would clear a selection out of sight).
            // Settled: a drag that snaps back keeps the selection.
            val onEpisodes = pivot.settledPage.mod(labels.size) == 0
            LaunchedEffect(onEpisodes) { if (!onEpisodes) selected = emptySet() }
            PivotScreen(labels, pivot, Modifier.weight(1f)) { page ->
                if (page == 0) {
                    EpisodesPage(
                        core,
                        model,
                        player,
                        podcast,
                        episodes,
                        style,
                        ::play,
                        showPlayed,
                        { showPlayed = !showPlayed },
                        selected,
                        { selected = it },
                    ) {
                        selected = if (it in selected) selected - it else selected + it
                    }
                } else {
                    settings?.let { s ->
                        SettingsPage(s, core, model, podcast.id, ::change) { picking = it }
                    }
                }
            }
        }
        if (selected.isNotEmpty()) {
            // Only what's shown: hidden played ones aren't acted on.
            val picked = shown.filter { it.id in selected }
            // All played: the action undoes it; otherwise it marks them all played.
            val allPlayed = picked.isNotEmpty() && picked.all { it.played }
            SelectionBar(
                Modifier.align(Alignment.BottomStart),
                listOf(
                    stringResource(R.string.select_download) to {
                        picked.filter { it.download != DownloadState.COMPLETE }.forEach { model.download(podcast.id, it.id) }
                        selected = emptySet()
                    },
                    stringResource(if (allPlayed) R.string.select_mark_unplayed else R.string.select_mark_played) to {
                        selected = emptySet()
                        scope.launch {
                            try {
                                picked.forEach { core.markPlayed(it.id, !allPlayed) }
                            } catch (e: AppException) {
                                error = Notice.Failed(e.failure(), e.message.orEmpty())
                            }
                            reloads++
                        }
                    },
                    stringResource(R.string.downloads_cancel) to { selected = emptySet() },
                ),
            )
        }
        picking?.let { p ->
            ListPicker(p.title, p.options, p.selected, pick = {
                p.pick(it)
                picking = null
            }) { picking = null }
        }
    }
}

private const val SAVE_SETTLE_MS = 700L

@Composable
private fun PodcastHeader(
    core: App,
    podcast: PodcastSummary,
) {
    Row(
        Modifier.padding(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val px = with(LocalDensity.current) { HEADER_ART.roundToPx() }
        val art = rememberArtwork(podcast.id, px) { core.podcastArtwork(podcast.id, ArtworkSize.SMALL) }
        ReflectedArtwork(art, HEADER_ART)
        Spacer(Modifier.width(Space.rowGap / 2))
        BasicText(
            podcast.title.ifBlank { podcast.feedUrl },
            style = Type.title,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

private val HEADER_ART = 72.dp

/** Between episodes (D72: a little more than other lists). */
private val EPISODE_GAP = 24.dp

/** A played episode, when shown: greyed. */
private const val PLAYED_ALPHA = 0.45f

@Composable
private fun EpisodesPage(
    core: App,
    model: LibraryModel,
    player: io.github.podist.app.core.PlayerState?,
    podcast: PodcastSummary,
    episodes: List<EpisodeSummary>?,
    style: TextStyle,
    play: (EpisodeSummary) -> Unit,
    showPlayed: Boolean,
    togglePlayed: () -> Unit,
    selected: Set<Long>,
    select: (Set<Long>) -> Unit,
    toggle: (Long) -> Unit,
) {
    val played = episodes.orEmpty().count { it.played }
    val shown = if (showPlayed) episodes.orEmpty() else episodes.orEmpty().filter { !it.played }
    val list = rememberLazyListState()
    // The top line (played, or select all) arriving above the first row lands just out of
    // sight (a list keeps its first row in place): near the top, bring it into view.
    val topLine = selected.isNotEmpty() || played > 0
    LaunchedEffect(topLine) {
        if (topLine && list.firstVisibleItemIndex <= 1) list.scrollToItem(0)
    }
    LazyColumn(
        Modifier.fillMaxSize(),
        state = list,
        // Room at the end for the selection bar.
        contentPadding = PaddingValues(start = Space.margin, top = 8.dp, bottom = if (selected.isEmpty()) 20.dp else 96.dp),
    ) {
        if (episodes?.isEmpty() == true) {
            item(key = "empty") { BasicText(stringResource(R.string.podcast_no_episodes), style = style) }
        }
        // Played ones hidden until asked for (D72): the switch is at the top, in reach.
        // The top line, in reach: while selecting, select all (or none) of what's shown
        // (D72); otherwise played ones hidden until asked for (D72).
        if (selected.isNotEmpty() || played > 0) {
            item(key = "played") {
                val all = shown.isNotEmpty() && shown.all { it.id in selected }
                Box(
                    Modifier.fillMaxWidth().heightIn(min = Space.touch).tiltPressable {
                        when {
                            selected.isEmpty() -> togglePlayed()
                            all -> select(emptySet())
                            else -> select(shown.map { it.id }.toSet())
                        }
                    },
                    contentAlignment = Alignment.CenterStart,
                ) {
                    BasicText(
                        when {
                            selected.isNotEmpty() -> stringResource(if (all) R.string.select_none else R.string.select_all)
                            showPlayed -> stringResource(R.string.podcast_hide_played)
                            else -> pluralStringResource(R.plurals.podcast_show_played, played, played)
                        },
                        style = Type.body.copy(color = if (selected.isNotEmpty()) accent else Palette.secondary),
                    )
                }
            }
        }
        items(shown, key = { it.id }) { e ->
            EpisodeRow(core, model, player, podcast, e, play, e.id in selected, selecting = selected.isNotEmpty()) { toggle(e.id) }
        }
    }
}

/** Actions on what's selected, along the bottom (D72): text buttons, evenly spread. */
@Composable
private fun SelectionBar(
    modifier: Modifier,
    actions: List<Pair<String, () -> Unit>>,
) {
    Row(
        modifier
            .fillMaxWidth()
            .background(Palette.background)
            .padding(horizontal = Space.margin / 2),
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        for ((label, act) in actions) {
            Box(
                Modifier.heightIn(min = Space.actionRow).tiltPressable(onClick = act).padding(horizontal = Space.margin / 2),
                contentAlignment = Alignment.Center,
            ) {
                BasicText(label, style = Type.listTitle)
            }
        }
    }
}

@Composable
private fun EpisodeRow(
    core: App,
    model: LibraryModel,
    player: io.github.podist.app.core.PlayerState?,
    podcast: PodcastSummary,
    e: EpisodeSummary,
    play: (EpisodeSummary) -> Unit,
    picked: Boolean,
    selecting: Boolean,
    toggle: () -> Unit,
) {
    val current = player?.itemId == e.id.toULong()
    Row(
        Modifier
            .fillMaxWidth()
            // A long press selects (D72); while selecting, a tap adds or removes.
            .tiltPressable(onLongClick = toggle) { if (selecting) toggle() else play(e) }
            // Played: greyed (D72).
            .alpha(if (e.played) PLAYED_ALPHA else 1f)
            .padding(top = EPISODE_GAP / 2, bottom = EPISODE_GAP / 2),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            BasicText(
                e.title.ifBlank { stringResource(R.string.podcast_untitled) },
                // Selected, or the one playing, in the accent (06: selection).
                style = if (picked || (current && !selecting)) Type.item.copy(color = accent) else Type.item,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            BasicText(
                episodeStatus(core, model, player, e).joinToString(stringResource(R.string.list_separator)),
                style = Type.meta,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        val details = stringResource(R.string.episode_details)
        Box(
            Modifier
                .size(Space.touch)
                .semantics { contentDescription = details }
                .tiltPressable {
                    // While selecting, it selects like the row (details would drop the selection).
                    if (selecting) toggle() else model.screen = Screen.EpisodeDetails(e.id, Screen.Podcast(podcast))
                },
            contentAlignment = Alignment.Center,
        ) { Chevron() }
    }
}

/** An episode's one status line: where it is with you, then its date and length. */
@Composable
private fun episodeStatus(
    core: App,
    model: LibraryModel,
    player: io.github.podist.app.core.PlayerState?,
    e: EpisodeSummary,
): List<String> {
    // A download running (started here, or by playing it): how far it has got.
    val progress = rememberLoadingProgress(core, e.id, e.id in model.downloading || e.download == DownloadState.PARTIAL)
    // It ended (finished or failed): the row's state is stale until a reload.
    var wasRunning by remember { mutableStateOf(false) }
    LaunchedEffect(progress != null) {
        if (progress == null && wasRunning) model.downloadEnded()
        wasRunning = progress != null
    }
    val now = player?.takeIf { it.itemId == e.id.toULong() }
    val state =
        when {
            now != null ->
                when (now.state) {
                    PlaybackState.PLAYING -> stringResource(R.string.episode_playing, formatPosition(now.positionMs))
                    PlaybackState.PAUSED -> stringResource(R.string.episode_paused, formatPosition(now.positionMs))
                    PlaybackState.BUFFERING -> stringResource(R.string.episode_loading)
                    PlaybackState.ENDED -> stringResource(R.string.episode_finished)
                    PlaybackState.IDLE -> null
                }
            e.played -> stringResource(R.string.episode_played)
            e.positionMs > 0uL -> stringResource(R.string.episode_resume, formatPosition(e.positionMs))
            else -> null
        }
    val download =
        when {
            progress != null -> downloadingText(progress)
            e.id in model.downloading -> stringResource(R.string.episode_downloading)
            e.download == DownloadState.COMPLETE -> stringResource(R.string.episode_downloaded)
            else -> null
        }
    return listOfNotNull(state, download, formatDate(e.publishedAt), durationText(e.durationMs))
}

/** A small chevron: "more about this". */
@Composable
private fun Chevron() {
    Canvas(Modifier.size(16.dp)) {
        val w = 2.dp.toPx()
        drawLine(Palette.secondary, Offset(size.width * 0.3f, 0f), Offset(size.width * 0.75f, size.height / 2), w)
        drawLine(Palette.secondary, Offset(size.width * 0.75f, size.height / 2), Offset(size.width * 0.3f, size.height), w)
    }
}

@Composable
private fun SettingsPage(
    s: PodcastSettings,
    core: App,
    model: LibraryModel,
    podcast: Long,
    change: (suspend () -> Unit) -> Unit,
    open: (Picking) -> Unit,
) {
    var confirming by remember(podcast) { mutableStateOf(false) }
    // A second tap confirms only soon after the first.
    LaunchedEffect(confirming) {
        if (confirming) {
            delay(CONFIRM_MS)
            confirming = false
        }
    }
    val oldest = stringResource(R.string.order_oldest_first)
    val newest = stringResource(R.string.order_newest_first)
    val effective = if (s.effectiveOrder == EpisodeOrder.OLDEST_FIRST) oldest else newest
    val fromFeed = stringResource(R.string.order_from_feed, effective)
    val orders = listOf(null, EpisodeOrder.OLDEST_FIRST, EpisodeOrder.NEWEST_FIRST)
    val orderNames = listOf(fromFeed, oldest, newest)
    val skipNames = SKIPS.map { secondsText(it) }
    val tailNames = TAILS.map { tailText(it) }
    val orderTitle = stringResource(R.string.setting_order)
    val speedTitle = stringResource(R.string.setting_speed)
    val speedNames = SPEED_CHOICES.map { speedText(it) }
    val skipTitle = stringResource(R.string.setting_skip)
    val tailTitle = stringResource(R.string.setting_tail)
    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(start = Space.margin, end = Space.margin, top = 8.dp, bottom = 20.dp),
    ) {
        SettingRow(orderTitle, orderNames[orders.indexOf(s.order)]) {
            open(Picking(orderTitle, orderNames, orders.indexOf(s.order)) { i -> change { core.setPodcastOrder(podcast, orders[i]) } })
        }
        SettingRow(speedTitle, speedText(s.speed)) {
            open(Picking(speedTitle, speedNames, speedIndex(s.speed)) { i -> change { core.setPodcastSpeed(podcast, SPEED_CHOICES[i]) } })
        }
        SettingRow(stringResource(R.string.setting_auto_play), onOff(s.autoPlayNext)) {
            change { core.setPodcastAutoPlay(podcast, !s.autoPlayNext) }
        }
        SettingRow(skipTitle, secondsText(s.skipStartS)) {
            open(
                Picking(skipTitle, skipNames, SKIPS.indexOf(s.skipStartS)) { i ->
                    change { core.setPodcastSkipAndTail(podcast, SKIPS[i], s.playedTailS) }
                },
            )
        }
        // Snapping only means something with an intro to skip (06).
        if (s.skipStartS > 0u) {
            SettingRow(stringResource(R.string.setting_snap), onOff(s.skipStartSnap)) {
                change { core.setPodcastSkip(podcast, s.smartSingleTap, !s.skipStartSnap) }
            }
        }
        val smartTitle = stringResource(R.string.setting_smart_single)
        val smartChoices = listOf(null, true, false)
        val smartNames =
            listOf(stringResource(R.string.value_as_in_settings), onOff(true), onOff(false))
        SettingRow(smartTitle, smartNames[smartChoices.indexOf(s.smartSingleTap)]) {
            open(
                Picking(smartTitle, smartNames, smartChoices.indexOf(s.smartSingleTap)) { i ->
                    change { core.setPodcastSkip(podcast, smartChoices[i], s.skipStartSnap) }
                },
            )
        }
        val context = LocalContext.current.applicationContext
        SettingRow(stringResource(R.string.setting_auto_download), onOff(s.autoDownload)) {
            change {
                core.setPodcastDownloads(podcast, !s.autoDownload, s.keepDownloaded)
                // What's wanted changed: the plan runs now, not at the next refresh.
                DownloadWorker.start(context)
            }
        }
        // How many only matters while it downloads automatically.
        if (s.autoDownload) {
            val keepTitle = stringResource(R.string.setting_keep)
            val keepNames = KEEPS.map { keepText(it) }
            SettingRow(keepTitle, keepText(s.keepDownloaded)) {
                open(
                    Picking(keepTitle, keepNames, KEEPS.indexOf(s.keepDownloaded)) { i ->
                        change {
                            core.setPodcastDownloads(podcast, true, KEEPS[i])
                            DownloadWorker.start(context)
                        }
                    },
                )
            }
        }
        // Only while new-episode notifications are on in settings (D85).
        if (s.notificationsOn) {
            SettingRow(stringResource(R.string.setting_podcast_notify), onOff(s.notify)) {
                change { core.setPodcastNotify(podcast, !s.notify) }
            }
        }
        SettingRow(tailTitle, tailText(s.playedTailS)) {
            open(
                Picking(tailTitle, tailNames, TAILS.indexOf(s.playedTailS)) { i ->
                    change { core.setPodcastSkipAndTail(podcast, s.skipStartS, TAILS[i]) }
                },
            )
        }
        Spacer(Modifier.height(Space.sectionGap))
        Action(stringResource(if (confirming) R.string.settings_unsubscribe_confirm else R.string.settings_unsubscribe)) {
            if (confirming) model.unsubscribe(podcast) else confirming = true
        }
    }
}

private const val CONFIRM_MS = 4_000L

@Composable
private fun tailText(seconds: UInt): String =
    if (seconds == 0u) {
        stringResource(R.string.value_at_end)
    } else {
        stringResource(R.string.value_before_end, secondsText(seconds))
    }
