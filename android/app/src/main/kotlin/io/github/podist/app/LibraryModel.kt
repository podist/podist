// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.os.SystemClock
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.OpmlImport
import io.github.podist.app.core.PodcastSummary
import io.github.podist.app.core.SearchResult
import io.github.podist.app.work.UserDownloads
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.IOException

/** The app's screens: the library pivot is home, everything else one level deep (06). */
sealed interface Screen {
    /** The library pivot (`podcasts`, `new`, `downloads`): [LibraryModel.pivotPage]. */
    data object Library : Screen

    data class Podcast(
        val podcast: PodcastSummary,
    ) : Screen

    data object Debug : Screen

    data object Search : Screen

    /** An episode's details (D67); back returns to [from]. */
    data class EpisodeDetails(
        val episode: Long,
        val from: Screen,
    ) : Screen

    /** A search result's details (D65): what the podcast is, its newest episodes. */
    data class SearchDetails(
        val result: SearchResult,
    ) : Screen

    /** Less-used things: add by feed URL, settings, the debug player (later about). */
    data object More : Screen

    /** Settings (06), from [More]. */
    data object Settings : Screen

    /** In progress (D87), from the top of the `podcasts` page. */
    data object InProgress : Screen

    /** About (06), from [Settings]. */
    data object About : Screen

    /** Settings › downloads › download status (D91). */
    data object DownloadStatus : Screen

    /** About › third-party licenses (06). */
    data object Licenses : Screen

    /** Settings › android auto (06): how to show podist in the car. */
    data object AndroidAuto : Screen

    data object NowPlaying : Screen
}

/** The last OPML import or export (R8). */
sealed interface Opml {
    data object Importing : Opml

    data class Imported(
        val report: OpmlImport,
    ) : Opml

    data object NotOpml : Opml

    data object Exported : Opml
}

/** The library pivot's `new` page (06: `podcasts · new · downloads`). */
const val NEW_PAGE = 1

/** Why a library action failed, shown from string resources. */
enum class Failure { NETWORK, NOT_A_FEED, INTERNAL }

/** Something the library screen reports after an action. */
sealed interface Notice {
    data object Busy : Notice

    /** [detail] is Rust's message, shown only for internal errors (for bug reports). */
    data class Failed(
        val failure: Failure,
        val detail: String,
    ) : Notice

    /** Podcasts a refresh couldn't read (D72: said only when some failed). */
    data class RefreshFailed(
        val failed: UInt,
    ) : Notice
}

fun AppException.failure(): Failure =
    when (this) {
        is AppException.Network -> Failure.NETWORK
        is AppException.NotAFeed -> Failure.NOT_A_FEED
        is AppException.Internal -> Failure.INTERNAL
    }

/**
 * Library state and navigation, owned by the application: an action keeps running when the
 * user leaves the screen or rotates the phone (a screen's own scope would cancel it, and
 * with it the Rust work). Lives on the main thread.
 */
class LibraryModel(
    private val core: App,
    private val scope: CoroutineScope,
    /** Starts a tapped download that outlives the app (04): [UserDownloads.start]. */
    private val startDownload: (Long) -> Unit,
) {
    var screen by mutableStateOf<Screen>(Screen.Library)

    /** The library pivot's page, kept while a podcast or now playing is open. */
    var pivotPage by mutableStateOf(0)

    /** Where back goes from now playing: the screen it was opened from. */
    var returnTo: Screen = Screen.Library
        private set

    fun openNowPlaying() {
        val s = screen
        // Details opened from now playing go back to it: keep where now playing returns to,
        // or back would bounce between the two.
        val fromNowPlaying = s is Screen.EpisodeDetails && s.from == Screen.NowPlaying
        if (s != Screen.NowPlaying && !fromNowPlaying) returnTo = s
        screen = Screen.NowPlaying
    }

    /** The library's `new` page (from the new-episode notification, D85). */
    fun openNew() {
        screen = Screen.Library
        pivotPage = NEW_PAGE
    }

    /** Back: from now playing to where it was opened, from anything else to the library. */
    fun back() {
        val s = screen
        screen =
            when (s) {
                Screen.NowPlaying -> returnTo
                is Screen.SearchDetails -> Screen.Search
                is Screen.EpisodeDetails -> s.from
                Screen.Settings -> Screen.More
                Screen.About, Screen.AndroidAuto, Screen.DownloadStatus -> Screen.Settings
                Screen.Licenses -> Screen.About
                else -> Screen.Library
            }
    }

    var podcasts by mutableStateOf<List<PodcastSummary>?>(null)
        private set
    var notice by mutableStateOf<Notice?>(null)
        private set

    /** The last search: its term, its results (null while it runs) and any failure. */
    var searchTerm by mutableStateOf("")
        private set
    var searchResults by mutableStateOf<List<SearchResult>?>(emptyList())
        private set
    var searchFailure by mutableStateOf<Notice.Failed?>(null)
        private set

    private var searchJob: Job? = null

    /** A subscribe from search that failed, and its feed: shown where it was tapped. */
    var subscribeFailure by mutableStateOf<Pair<String, Notice.Failed>?>(null)
        private set

    /** Search's results list, kept across going to a result's details and back. */
    val searchList = LazyListState()

    /** Set when search is opened: it then focuses its field with the keyboard up (D64). */
    var focusSearch = false

    /** Opens the page of [episode]'s podcast (from now playing, D67). */
    fun openPodcastOf(episode: Long) {
        scope.launch {
            try {
                openPodcastNow(core.episodeDetails(episode).podcast)
            } catch (e: AppException) {
                notice = Notice.Failed(e.failure(), e.message.orEmpty())
            }
        }
    }

    /** Opens [podcast]'s page (from an episode's details, D67). */
    fun openPodcast(podcast: Long) {
        scope.launch {
            try {
                openPodcastNow(podcast)
            } catch (e: AppException) {
                notice = Notice.Failed(e.failure(), e.message.orEmpty())
            }
        }
    }

    private suspend fun openPodcastNow(podcast: Long) {
        (podcasts ?: core.podcasts()).firstOrNull { it.id == podcast }?.let { screen = Screen.Podcast(it) }
    }

    /** Opens search, ready to type. */
    fun openSearch() {
        focusSearch = true
        screen = Screen.Search
    }

    /** Back to no search (the field is cleared or too short to search). */
    fun clearSearch() {
        searchJob?.cancel()
        searchTerm = ""
        searchResults = emptyList()
        searchFailure = null
    }

    /** Searches [term]; an earlier search still running is dropped (its answer is stale). */
    fun search(term: String) {
        searchJob?.cancel()
        searchTerm = term
        searchResults = null
        searchFailure = null
        searchJob =
            scope.launch {
                searchResults =
                    try {
                        core.search(term)
                    } catch (e: AppException) {
                        searchFailure = Notice.Failed(e.failure(), e.message.orEmpty())
                        emptyList()
                    }
            }
    }

    /** Search results being subscribed to now, by feed URL (several can run at once). */
    var subscribing by mutableStateOf(emptySet<String>())
        private set

    /** Subscribes to a search result; independent of the library screen's actions. */
    fun subscribeResult(url: String) {
        if (url in subscribing) return
        subscribing = subscribing + url
        subscribeFailure = null
        scope.launch {
            try {
                val id = core.subscribe(url)
                subscribedFrom = subscribedFrom + (url to id)
            } catch (e: AppException) {
                subscribeFailure = url to Notice.Failed(e.failure(), e.message.orEmpty())
            }
            subscribing = subscribing - url
            load()
        }
    }

    /** Where an OPML import or export stands (R8): kept here, so it goes on off settings. */
    var opml by mutableStateOf<Opml?>(null)
        private set

    /** An OPML import or export that failed, until shown (a toast). */
    var opmlFailure by mutableStateOf<Notice.Failed?>(null)

    /**
     * Imports the OPML file [read] returns (null: it couldn't be opened), subscribing to its
     * podcasts. Keeps going if the screen goes away.
     */
    fun importOpml(read: suspend () -> String?) {
        if (opml == Opml.Importing) return
        opml = Opml.Importing
        scope.launch {
            opml =
                try {
                    val xml = read() ?: throw IOException("can't open the file")
                    Opml.Imported(core.importOpml(xml))
                } catch (e: AppException.NotAFeed) {
                    Opml.NotOpml
                } catch (e: AppException) {
                    opmlFailure = Notice.Failed(e.failure(), e.message.orEmpty())
                    null
                } catch (e: IOException) {
                    opmlFailure = Notice.Failed(Failure.INTERNAL, e.message.orEmpty())
                    null
                } catch (e: SecurityException) {
                    opmlFailure = Notice.Failed(Failure.INTERNAL, e.message.orEmpty())
                    null
                }
            load()
        }
    }

    /** Exports the subscriptions with [write] (false: it couldn't be saved). */
    fun exportOpml(write: suspend (String) -> Boolean) {
        scope.launch {
            try {
                if (!write(core.exportOpml())) throw IOException("can't save the file")
                opml = Opml.Exported
            } catch (e: AppException) {
                opmlFailure = Notice.Failed(e.failure(), e.message.orEmpty())
            } catch (e: IOException) {
                opmlFailure = Notice.Failed(Failure.INTERNAL, e.message.orEmpty())
            } catch (e: SecurityException) {
                opmlFailure = Notice.Failed(Failure.INTERNAL, e.message.orEmpty())
            }
        }
    }

    private var unsubscribing = emptySet<Long>()

    /** Unsubscribes and returns to the library (keeps going if the screen goes away). */
    fun unsubscribe(podcast: Long) {
        if (podcast in unsubscribing) return
        unsubscribing = unsubscribing + podcast
        scope.launch {
            try {
                core.unsubscribe(podcast)
                screen = Screen.Library
            } catch (e: AppException) {
                podcastFailure = podcast to Notice.Failed(e.failure(), e.message.orEmpty())
            }
            unsubscribing = unsubscribing - podcast
            load()
        }
    }

    /** Forgets the last notice once it's been shown (a toast) or its screen has gone. */
    fun clearNotice() {
        if (notice != Notice.Busy) notice = null
    }

    /** Forgets the last podcast-screen failure once it's been shown (a toast, D72). */
    fun clearPodcastFailure() {
        podcastFailure = null
    }

    /** Episodes downloading now, started from the podcast screen. */
    var downloading by mutableStateOf(emptySet<Long>())
        private set

    /** Which podcast each tapped download belongs to, for its failure notice. */
    private val podcastOf = mutableMapOf<Long, Long>()

    /**
     * A voice search to play ("play X on podist" from the Assistant, D79) and when it came
     * (elapsed ms), until played. One not played soon after isn't played at all.
     */
    var voiceQuery by mutableStateOf<Pair<String, Long>?>(null)

    /** The accent color chosen (06); magenta until read. */
    var accent by mutableStateOf(Accent.MAGENTA)
        private set

    /** Picked this session: the stored one, read at start, no longer applies. */
    private var accentChosen = false

    /** One write at a time, in the order picked: the last pick is what's stored. */
    private val accentWrites = Mutex()

    fun chooseAccent(chosen: Accent) {
        val before = accent
        accent = chosen
        accentChosen = true
        scope.launch {
            accentWrites.withLock {
                try {
                    core.setAccent(chosen.name.lowercase())
                } catch (e: AppException) {
                    // Not stored: show what is, unless a later pick took over.
                    if (accent == chosen) accent = before
                    notice = Notice.Failed(e.failure(), e.message.orEmpty())
                }
            }
        }
    }

    init {
        scope.launch {
            try {
                val name = core.accent()
                val stored = Accent.entries.find { it.name.equals(name, ignoreCase = true) }
                if (stored != null && !accentChosen) accent = stored
            } catch (_: AppException) {
                // The default stays.
            }
        }
        scope.launch {
            UserDownloads.running.collect { downloading = it }
        }
        scope.launch {
            UserDownloads.ended.collect { (episode, e) ->
                downloadsChanged++
                val podcast = podcastOf.remove(episode)
                if (e != null && podcast != null) podcastFailure = podcast to Notice.Failed(e.failure(), e.message.orEmpty())
            }
        }
    }

    /** Bumped when a download ends, so the podcast screen reloads its episodes. */
    var downloadsChanged by mutableStateOf(0)
        private set

    /** A download seen running has ended (e.g. one started by playback): reload. */
    fun downloadEnded() {
        downloadsChanged++
    }

    /** The last failure of a podcast-screen action and its podcast (shown only there). */
    var podcastFailure by mutableStateOf<Pair<Long, Notice.Failed>?>(null)
        private set

    /** Downloads an episode of [podcast] in the background (it keeps going if the app closes). */
    fun download(
        podcast: Long,
        episode: Long,
    ) {
        if (episode in downloading) return
        podcastFailure = null
        podcastOf[episode] = podcast
        startDownload(episode)
    }

    /** Downloads [episode] again from the downloads page: resumes a stopped one, retries a failed one. */
    fun resume(episode: Long) {
        if (episode in downloading) return
        startDownload(episode)
    }

    fun reload() {
        scope.launch { load() }
    }

    /** Bumped by every load, which follows every refresh: lists across podcasts reload. */
    var loads by mutableStateOf(0)
        private set

    private suspend fun load() {
        loads++
        try {
            podcasts = core.podcasts()
        } catch (e: AppException) {
            notice = Notice.Failed(e.failure(), e.message.orEmpty())
        }
    }

    /**
     * Search results subscribed to this session, by the URL search gave, with the podcast
     * it became: a feed often moves on subscribe (redirect, `itunes:new-feed-url`), so the
     * stored URL can differ from the result's.
     */
    var subscribedFrom by mutableStateOf(emptyMap<String, Long>())
        private set

    /** Subscribes to [url]; [onDone] runs if it worked (e.g. to clear the field). */
    fun subscribe(
        url: String,
        onDone: () -> Unit,
    ) = act {
        val id = core.subscribe(url)
        subscribedFrom = subscribedFrom + (url to id)
        onDone()
        null
    }

    fun refresh() =
        act {
            // After a quiet one still running: one refresh at a time (then a cheap second,
            // feeds answer "not modified"), and this one reports.
            quietRefresh?.join()
            // Counts for the open's 5 minutes too: coming back right after doesn't redo it.
            lastQuietRefresh = SystemClock.elapsedRealtime()
            val r = core.refreshAll()
            // Not seen here: only on the `new` page (D100), where a load marks it.
            // Nothing to say when it worked: the "new" marks show what it found (D72).
            if (r.failed > 0u) Notice.RefreshFailed(r.failed) else null
        }

    /** Set when the activity stops for a rotation: its next start isn't an open. */
    var rotating = false

    private var restoreChecked = false

    /** When the last quiet refresh started ([SystemClock.elapsedRealtime]). */
    private var lastQuietRefresh = Long.MIN_VALUE / 2

    /** The quiet refresh on open, while it runs: shown with the dots, but blocks nothing. */
    private var quietRefresh by mutableStateOf<Job?>(null)

    /** A refresh is under way, reported or quiet: the dots run. */
    val refreshing: Boolean
        get() = notice == Notice.Busy || quietRefresh != null

    /**
     * The app was opened (D70, the user 2026-12-14: refresh on every open). Its first open
     * after a restored backup rebuilds the episodes with a reported refresh (03); otherwise
     * a quiet one: no notice when it ends, and none offline. The "new" marks show what it
     * found. Not through [act]: the user's own actions don't wait for it.
     */
    fun opened() {
        if (rotating) {
            rotating = false
            return
        }
        if (quietRefresh != null || notice == Notice.Busy) return
        // At most every 5 minutes (D71): coming back from another app or waking the screen
        // counts as an open. A refresh the user asks for always runs.
        val now = SystemClock.elapsedRealtime()
        if (now - lastQuietRefresh < QUIET_REFRESH_EVERY_MS && restoreChecked) return
        lastQuietRefresh = now
        quietRefresh =
            scope.launch {
                val restored =
                    !restoreChecked &&
                        try {
                            core.cacheMissing()
                        } catch (e: AppException) {
                            false
                        }
                restoreChecked = true
                if (restored) {
                    quietRefresh = null
                    refresh()
                    return@launch
                }
                try {
                    core.refreshAll()
                } catch (e: AppException.Network) {
                    // Opening the app offline isn't worth a notice.
                } catch (e: AppException) {
                    notice = Notice.Failed(e.failure(), e.message.orEmpty())
                }
                quietRefresh = null
                load()
            }
    }

    /** The `new` page is on screen: what's on it has been seen (D100). */
    fun lookingAtNew(): Boolean = screen == Screen.Library && pivotPage == NEW_PAGE

    /**
     * Looking at `new` is seeing it (D100): the background won't announce what's there. Only
     * then, not on every open, so episodes the app's own refresh found are still announced
     * until the user looks.
     */
    fun newSeen() {
        scope.launch { seen() }
    }

    private suspend fun seen() {
        try {
            core.newEpisodesSeen()
        } catch (e: AppException) {
            // At worst it's announced later.
        }
    }

    /** Runs one action at a time, showing that it's busy and how it ended. */
    private fun act(action: suspend () -> Notice?) {
        if (notice == Notice.Busy) return
        notice = Notice.Busy
        scope.launch {
            notice =
                try {
                    action()
                } catch (e: AppException) {
                    Notice.Failed(e.failure(), e.message.orEmpty())
                }
            load()
        }
    }
}

private const val QUIET_REFRESH_EVERY_MS = 5 * 60 * 1000L
