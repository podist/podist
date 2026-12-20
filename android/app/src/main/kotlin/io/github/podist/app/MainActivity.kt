// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.app.SearchManager
import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.provider.MediaStore
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp
import androidx.media3.session.MediaController
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.version
import io.github.podist.app.playback.CLEAR
import io.github.podist.app.playback.EXTRA_OPEN_PLAYER
import io.github.podist.app.playback.PlayerEvents
import io.github.podist.app.playback.episodeOf
import io.github.podist.app.work.EXTRA_OPEN_NEW
import io.github.podist.app.work.cancelNewEpisodes
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay

/** M0 check URL: the search API host the app will use (03). */
private const val HTTPS_CHECK_URL = "https://api.podcastindex.org/"

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val app = application as PodistApplication
        // Opened from the notification: straight to now playing (not on a recreate).
        if (savedInstanceState == null) {
            openPlayerIfAsked(intent)
            openNewIfAsked(intent)
            playIfSearched(intent)
        }
        setContent { PodistTheme(if (app.ready) app.library.accent else Accent.MAGENTA) { Root(app) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        openPlayerIfAsked(intent)
        openNewIfAsked(intent)
        playIfSearched(intent)
    }

    /** From the new-episode notification (D85): the `new` page. Once, like the player's. */
    private fun openNewIfAsked(intent: Intent?) {
        val app = application as PodistApplication
        if (intent == null || !intent.getBooleanExtra(EXTRA_OPEN_NEW, false)) return
        intent.removeExtra(EXTRA_OPEN_NEW)
        val fromRecents = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (app.ready && !fromRecents) app.library.openNew()
    }

    /**
     * "Play X on podist" from the Assistant (05, D79): played once the player is connected.
     * Once, like the notification's extra: a relaunch from Recents doesn't count.
     */
    private fun playIfSearched(intent: Intent?) {
        val app = application as PodistApplication
        if (intent?.action != MediaStore.INTENT_ACTION_MEDIA_PLAY_FROM_SEARCH) return
        val fromRecents = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        val query = intent.getStringExtra(SearchManager.QUERY).orEmpty()
        intent.action = Intent.ACTION_MAIN
        if (app.ready && !fromRecents) app.library.voiceQuery = query to SystemClock.elapsedRealtime()
    }

    /**
     * From the notification: now playing, if something is loaded. Once: the extra goes, and
     * a relaunch from Recents (which replays the task's first intent) doesn't count.
     */
    private fun openPlayerIfAsked(intent: Intent?) {
        val app = application as PodistApplication
        if (intent == null || !intent.getBooleanExtra(EXTRA_OPEN_PLAYER, false)) return
        intent.removeExtra(EXTRA_OPEN_PLAYER)
        val fromRecents = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (app.ready &&
            !fromRecents &&
            app.events.playerState.value
                ?.itemId != null
        ) {
            app.library.openNowPlaying()
        }
    }

    /** Every open refreshes, quietly (D70); a rotation isn't an open. */
    override fun onStart() {
        super.onStart()
        val app = application as PodistApplication
        if (app.ready) {
            app.library.opened()
            // Back on `new`: what it shows has been seen, its notice too (D100).
            if (app.library.lookingAtNew()) {
                app.library.newSeen()
                cancelNewEpisodes(this)
            }
        }
    }

    /** In the background a backup may copy userdata.db: its log goes into it first (05). */
    override fun onStop() {
        super.onStop()
        val app = application as PodistApplication
        if (app.ready) {
            app.core.checkpointDb()
            if (isChangingConfigurations) app.library.rotating = true
        }
    }
}

/** The app's screens (06): the library pivot as home, a podcast, search, the debug player, now playing over them. */
@Composable
private fun Root(app: PodistApplication) {
    val style = Type.item
    val error = app.startupError
    val model = if (error == null) app.library else null
    model?.let { BackHandler(enabled = it.screen != Screen.Library) { it.back() } }
    val screen = model?.screen
    // One controller for every view: they show what the session (and notification) shows.
    val controller = rememberController(LocalContext.current)
    val now = rememberNowPlaying(controller)
    Column(
        Modifier
            .fillMaxSize()
            .background(Palette.background)
            .safeDrawingPadding(),
    ) {
        Box(Modifier.weight(1f)) {
            // Now playing lies over the screen it was opened from, which stays as it was
            // (scroll position, loaded episodes) for back.
            val base = if (screen == Screen.NowPlaying) model?.returnTo else screen
            // Each screen has its own scroll position. Switching screens animates (D72): going
            // deeper rises and fades in, coming back sinks; animations off, it just switches.
            val still = animationsOff()
            AnimatedContent(
                targetState = base,
                // Under now playing: hidden from TalkBack too, not only from the eye.
                modifier = if (screen == Screen.NowPlaying) Modifier.clearAndSetSemantics {} else Modifier,
                transitionSpec = { screenTransition(depth(initialState), depth(targetState), still) },
                label = "screen",
            ) { base ->
                key(base) {
                    if (error == null && model != null && base is Screen.Podcast) {
                        // A lazy list of its own (hundreds of episodes): not in the scrolling column.
                        PodcastScreen(app.core, model, app.events, controller, base.podcast, style)
                    } else if (error == null && model != null && base == Screen.Search) {
                        // A lazy list of its own: not in the scrolling column.
                        SearchScreen(app.core, model, style)
                    } else if (error == null && model != null && base == Screen.InProgress) {
                        // A lazy list of its own: not in the scrolling column.
                        InProgressScreen(app.core, model, app.events, controller, now?.mediaId)
                    } else if (error == null && model != null && base == Screen.DownloadStatus) {
                        // A lazy list of its own (every download and wanted episode).
                        DownloadStatusScreen(app.core, model)
                    } else if (error == null && model != null && base == Screen.Licenses) {
                        // A lazy list of its own (hundreds of entries).
                        LicensesScreen()
                    } else if (error == null && model != null && base == Screen.Settings) {
                        // Its own scrolling column, under its list pickers.
                        SettingsScreen(app.core, model, app.events) { app.skipSettings.value = it }
                    } else if (error == null && model != null && base == Screen.Library) {
                        LibraryPivot(app.core, model, controller, now?.mediaId, style)
                    } else {
                        Column(
                            Modifier
                                .fillMaxSize()
                                .verticalScroll(rememberScrollState())
                                .padding(start = Space.margin, top = 20.dp, bottom = 20.dp),
                        ) {
                            when {
                                error != null -> BasicText(stringResource(R.string.startup_failed, error), style = style)
                                model == null -> {}
                                base == Screen.Debug -> DebugScreen(app.core, app.events, style)
                                base is Screen.SearchDetails -> SearchDetailsScreen(app.core, model, base.result)
                                base is Screen.EpisodeDetails -> EpisodeDetailsScreen(app.core, model, controller, base.episode)
                                base == Screen.More -> MoreScreen(model, style)
                                base == Screen.About -> AboutScreen(model)
                                base == Screen.AndroidAuto -> AndroidAutoScreen()
                            }
                        }
                    }
                }
            }
            // Nothing in the player (the app was gone): the last episode back, paused (D72).
            LaunchedEffect(controller) { controller?.let { restoreLastPlayed(it, app.core) } }
            LaunchedEffect(controller, model?.voiceQuery) {
                val c = controller ?: return@LaunchedEffect
                val (query, at) = model?.voiceQuery ?: return@LaunchedEffect
                // Cleared once done: clearing changes this effect's key, which would cancel it.
                val found =
                    try {
                        // Asked a while ago (the app was stopped meanwhile): not now, unasked.
                        if (SystemClock.elapsedRealtime() - at > VOICE_FRESH_MS) null else app.core.voiceSearch(query)
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        // A failed search plays nothing; it never crashes the app.
                        null
                    }
                model.voiceQuery = null
                if (found == null) return@LaunchedEffect
                // Shown from where it resumes while it opens; Rust picks the start.
                playEpisode(c, found.episode, found.title, found.podcastTitle, found.positionMs.toLong())
                model.openNowPlaying()
            }
            // Its podcast unsubscribed: the player's episode is gone, so it goes too (D75; a
            // play would fail). Only a missing episode counts: a failing library leaves it be.
            LaunchedEffect(controller, model?.podcasts) {
                val c = controller ?: return@LaunchedEffect
                val episode = c.currentMediaItem?.mediaId?.let(::episodeOf) ?: return@LaunchedEffect
                val gone =
                    try {
                        !app.core.episodeExists(episode)
                    } catch (e: AppException) {
                        false
                    }
                if (gone && c.currentMediaItem?.mediaId?.let(::episodeOf) == episode) {
                    c.sendCustomCommand(CLEAR, Bundle.EMPTY)
                }
            }
            // The library's failures, wherever you are (D72).
            if (model != null) {
                when (val n = model.notice) {
                    is Notice.Failed -> FailureToast(n) { model.clearNotice() }
                    is Notice.RefreshFailed -> {
                        val text = pluralStringResource(R.plurals.refresh_failed, n.failed.toInt(), n.failed.toInt())
                        val context = LocalContext.current
                        LaunchedEffect(n) {
                            Toast.makeText(context, text, Toast.LENGTH_LONG).show()
                            model.clearNotice()
                        }
                    }
                    else -> {}
                }
            }
            // Now playing slides up over the screen it was opened from (D71).
            PlayerSheet(open = screen == Screen.NowPlaying, onClose = { model?.back() }) {
                val rust by app.events.playerState.collectAsState()
                val skip by app.skipSettings.collectAsState()
                NowPlayingScreen(
                    now,
                    controller,
                    style,
                    skippedIntro = rust?.skippedIntroMs != null,
                    steps = fixedSteps(skip, rust?.smartSingleTap),
                    core = app.core,
                    openPodcast = { episode -> model?.openPodcastOf(episode) },
                    openEpisode = { episode -> model?.screen = Screen.EpisodeDetails(episode, Screen.NowPlaying) },
                )
            }
        }
        if (model != null && now != null && controller != null && screen != Screen.NowPlaying) {
            MiniPlayer(now, controller, style, app.core) { model.openNowPlaying() }
        }
    }
}

private sealed interface HttpsCheck {
    data object Pending : HttpsCheck

    data class Ok(
        val status: UShort,
    ) : HttpsCheck

    data class Failed(
        val message: String,
    ) : HttpsCheck
}

/** The Rust version, whether TLS works on this device, and the M2 debug player. */
@Composable
private fun DebugScreen(
    core: App,
    events: PlayerEvents,
    style: TextStyle,
) {
    var check by remember { mutableStateOf<HttpsCheck>(HttpsCheck.Pending) }
    LaunchedEffect(Unit) {
        check =
            try {
                HttpsCheck.Ok(core.httpStatus(HTTPS_CHECK_URL))
            } catch (e: AppException) {
                HttpsCheck.Failed(e.message.orEmpty())
            }
    }
    Column {
        BasicText(stringResource(R.string.version_label, version()), style = style)
        val line =
            when (val c = check) {
                HttpsCheck.Pending -> stringResource(R.string.https_check_pending)
                is HttpsCheck.Ok -> stringResource(R.string.https_check_ok, c.status.toString())
                is HttpsCheck.Failed -> stringResource(R.string.https_check_failed, c.message)
            }
        BasicText(line, style = style)
        DebugPlayer(events, style)
    }
}

/** How long Rust takes to record listening to what starts playing. */
internal const val LISTEN_SETTLE_MS = 700L

/** 06 library pivot: `podcasts` · `new` · `downloads`, on the page last open. */
@Composable
private fun LibraryPivot(
    core: App,
    model: LibraryModel,
    controller: MediaController?,
    playing: String?,
    style: TextStyle,
) {
    val labels =
        listOf(
            stringResource(R.string.library_title),
            stringResource(R.string.library_new),
            stringResource(R.string.library_downloads),
        )
    val state = rememberPivotState(labels.size, model.pivotPage)
    // Each page's scroll position, out here: the pages loop, so one page is shown by many
    // pager slots, which must all show it the same.
    val podcastsScroll = rememberScrollState()
    val newList = rememberLazyListState()
    val downloadsList = rememberLazyListState()
    // Once per entry to the library, not per page shown.
    LaunchedEffect(Unit) { model.reload() }
    // What plays stops being new: once Rust has recorded listening, the "N new" marks follow
    // (D70); also on coming back from now playing, which lies over this pivot.
    LaunchedEffect(playing, model.screen) {
        delay(LISTEN_SETTLE_MS)
        model.reload()
    }
    LaunchedEffect(state.currentPage) { model.pivotPage = state.pivotPage(labels.size) }
    // Looking at `new` is seeing it (D100): moving to it, or a load while on it, counts its
    // episodes as seen and clears their notice.
    val context = LocalContext.current
    LaunchedEffect(model.pivotPage, model.screen, model.loads) {
        if (model.lookingAtNew()) {
            model.newSeen()
            cancelNewEpisodes(context)
        }
    }
    // Asked for from outside (the new-episode notification, D85): the nearest slot showing it.
    LaunchedEffect(model.pivotPage) {
        val shown = state.pivotPage(labels.size)
        if (shown != model.pivotPage) state.scrollToPage(state.currentPage + model.pivotPage - shown)
    }
    PivotScreen(labels, state, Modifier.fillMaxSize().padding(top = 8.dp)) { page ->
        when (page) {
            0 ->
                Box(Modifier.fillMaxSize()) {
                    Column(
                        Modifier
                            .fillMaxSize()
                            .pullToRefresh { model.refresh() }
                            .verticalScroll(podcastsScroll)
                            .padding(start = Space.margin, top = 8.dp, bottom = 20.dp),
                    ) { LibraryScreen(model, style, core) }
                    // A refresh under way (pulled, or the empty `new` page's action).
                    if (model.refreshing) ProgressDots(Modifier.padding(top = 2.dp))
                }
            NEW_PAGE -> NewPage(core, model, controller, playing, newList)
            else -> DownloadsScreen(core, model, controller, style, playing?.let(::episodeOf), downloadsList)
        }
    }
}

/** How long a voice search waits for the player before it's dropped. */
private const val VOICE_FRESH_MS = 30_000L

/** How deep a screen is: the library, one level in, details beyond (for the transition). */
private fun depth(screen: Screen?): Int =
    when (screen) {
        null, Screen.Library -> 0
        is Screen.SearchDetails, is Screen.EpisodeDetails, Screen.Settings -> 2
        Screen.About, Screen.AndroidAuto, Screen.DownloadStatus -> 3
        Screen.Licenses -> 4
        else -> 1
    }

/** Deeper: the new screen rises 48 dp into place as it fades in; back: it sinks in. */
private fun screenTransition(
    from: Int,
    to: Int,
    still: Boolean,
): ContentTransform {
    if (still) return ContentTransform(EnterTransition.None, ExitTransition.None)
    // No enter delay: the new screen takes taps at once, so it shows at once.
    val rise = if (to >= from) 1 else -1
    return (
        fadeIn(tween(ENTER_MS)) +
            slideInVertically(tween(ENTER_MS)) { rise * it / SLIDE_PART }
    ).togetherWith(fadeOut(tween(EXIT_MS)))
}

private const val ENTER_MS = 200
private const val EXIT_MS = 90

/** How far a screen slides in: this fraction of its height (about 48 dp on a phone). */
private const val SLIDE_PART = 16
