// SPDX-License-Identifier: GPL-3.0-or-later
@file:OptIn(UnstableApi::class)

package io.github.podist.app.playback

import android.app.PendingIntent
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.VibrationEffect
import android.os.Vibrator
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.CommandButton
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import io.github.podist.app.core.AppException
import io.github.podist.app.core.BrowseNode
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.core.nextSpeedPreset
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import java.io.File

/** The notification's speed button (05, D44). */
private val SPEED = SessionCommand("io.github.podist.app.SPEED", Bundle.EMPTY)

/** The notification's mark played (05, D81): the next episode plays, or playback stops. */
private val MARK_PLAYED = SessionCommand("io.github.podist.app.MARK_PLAYED", Bundle.EMPTY)

/** The app asks: drop the item (its episode is gone, D75). */
val CLEAR = SessionCommand("io.github.podist.app.CLEAR", Bundle.EMPTY)

/** How long library changes gather before browsers are told. */
private const val CHANGES_SETTLE_MS = 500L

/** A haptic tick where the system has none of its own. */
private const val TICK_MS = 10L

/** An activity intent extra: open the app on now playing (from the notification). */
const val EXTRA_OPEN_PLAYER = "io.github.podist.app.OPEN_PLAYER"

/**
 * Background playback (05): a Media3 library service around [RustPlayer]. Media3 runs the
 * notification and the foreground state from the player's state. A library service, so
 * Android Auto and other browsers can browse the library ([BrowseTree], 05).
 */
class PlaybackService : MediaLibraryService() {
    private var session: MediaLibrarySession? = null

    /** For the session callback's suspending calls; ends with the service. */
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    override fun onCreate() {
        super.onCreate()
        val podist = application as PodistCore
        if (!podist.ready) {
            // Nothing to play with; the app shows why.
            stopSelf()
            return
        }
        val player = SkipInputs(RustPlayer(this, podist.core, podist.events))
        session =
            MediaLibrarySession
                .Builder(this, player, Callback(this))
                .setMediaButtonPreferences(buttons(ButtonState(podist.skipSettings.value, null, null)))
                .also { builder -> openPlayer()?.let(builder::setSessionActivity) }
                .build()
        // Browsers (Android Auto) reload what shows positions and played marks (D95) when
        // listening stops or the episode changes: "in progress", "new", the podcasts' counts,
        // and the episode lists of the episode left and the one now playing.
        scope.launch {
            var heard = emptySet<Long>()
            podist.events.playerState
                .map { it?.let { s -> s.itemId to (s.state == PlaybackState.PLAYING) } }
                .distinctUntilChanged()
                .collectLatest { now ->
                    now?.first?.toLong()?.let { heard = heard + it }
                    // After Rust's saver has written the stop or the played mark.
                    delay(CHANGES_SETTLE_MS)
                    val s = session ?: return@collectLatest
                    listOf(IN_PROGRESS_ID, NEW_ID, PODCASTS_ID).forEach { s.notifyChildrenChanged(it, Int.MAX_VALUE, null) }
                    val episodes = heard
                    heard = setOfNotNull(now?.first?.toLong())
                    episodes
                        .mapNotNull { e ->
                            try {
                                podist.core.episodeDetails(e).podcast
                            } catch (_: AppException) {
                                null // gone (unsubscribed)
                            }
                        }.toSet()
                        .forEach { s.notifyChildrenChanged(BrowseTree.idOf(BrowseNode.Podcast(it)), Int.MAX_VALUE, null) }
                }
        }
        // A subscription, refresh or played mark changes the lists, and those podcasts'
        // episodes (05).
        // A burst (marking many played) is told once, after it settles.
        scope.launch {
            podist.events.libraryChanges.filterNotNull().collect {
                delay(CHANGES_SETTLE_MS)
                val podcasts = podist.events.takeLibraryChanges() ?: return@collect
                val s = session ?: return@collect
                listOf(PODCASTS_ID, NEW_ID, IN_PROGRESS_ID).forEach { s.notifyChildrenChanged(it, Int.MAX_VALUE, null) }
                podcasts.forEach { s.notifyChildrenChanged(BrowseTree.idOf(BrowseNode.Podcast(it)), Int.MAX_VALUE, null) }
            }
        }
        // The buttons show the steps set (10), no step when a single tap goes to a silence,
        // and the speed (D97, D98): what they show follows the settings and the item heard.
        scope.launch {
            combine(podist.skipSettings, podist.events.playerState) { skip, state ->
                ButtonState(skip, state?.smartSingleTap, state?.speed)
            }.distinctUntilChanged()
                .collect { session?.setMediaButtonPreferences(buttons(it)) }
        }
        scope.launch {
            if (podist.skipSettings.value == null) {
                try {
                    podist.skipSettings.compareAndSet(null, podist.core.skipSettings())
                } catch (_: AppException) {
                    // The default icons stay.
                }
            }
        }
        // A light tick when a skip lands on a silence, whatever sent it (10, D76).
        val vibrator = getSystemService(Vibrator::class.java)
        scope.launch { podist.events.smartSkipLandings.collect { vibrator?.vibrate(tick()) } }
    }

    /** A light haptic tick: the system's where it has one (API 29). */
    private fun tick(): VibrationEffect =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            VibrationEffect.createPredefined(VibrationEffect.EFFECT_TICK)
        } else {
            VibrationEffect.createOneShot(TICK_MS, VibrationEffect.DEFAULT_AMPLITUDE)
        }

    /**
     * Tapping the notification (or the system's media controls) opens the app on now
     * playing: its launch activity with [EXTRA_OPEN_PLAYER].
     */
    private fun openPlayer(): PendingIntent? {
        val launch = packageManager.getLaunchIntentForPackage(packageName) ?: return null
        launch
            .putExtra(EXTRA_OPEN_PLAYER, true)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        return PendingIntent.getActivity(this, 0, launch, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    /**
     * Notification slots (05, R13): back and forward beside play/pause, never previous/next
     * episode. They send seek back/forward, which [SkipInputs] turns into skip presses.
     * Speed sits in the overflow and cycles Rust's presets (D44).
     */
    private fun buttons(shown: ButtonState): ImmutableList<CommandButton> =
        ImmutableList.of(
            CommandButton
                .Builder(shown.backIcon())
                .setDisplayName(getString(R.string.notification_skip_back))
                .setPlayerCommand(Player.COMMAND_SEEK_BACK)
                .setSlots(CommandButton.SLOT_BACK)
                .build(),
            CommandButton
                .Builder(shown.forwardIcon())
                .setDisplayName(getString(R.string.notification_skip_forward))
                .setPlayerCommand(Player.COMMAND_SEEK_FORWARD)
                .setSlots(CommandButton.SLOT_FORWARD)
                .build(),
            CommandButton
                .Builder(speedIcon(shown.speed))
                .setDisplayName(getString(R.string.notification_speed))
                .setSessionCommand(SPEED)
                .setSlots(CommandButton.SLOT_OVERFLOW)
                .build(),
            CommandButton
                .Builder(CommandButton.ICON_CHECK_CIRCLE_FILLED)
                .setDisplayName(getString(R.string.notification_mark_played))
                .setSessionCommand(MARK_PLAYED)
                .setSlots(CommandButton.SLOT_OVERFLOW)
                .build(),
        )

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaLibrarySession? = session

    override fun onDestroy() {
        session?.run {
            player.release()
            release()
        }
        session = null
        scope.cancel()
        // Into userdata.db for a backup, after the last position is saved (05).
        val podist = application as PodistCore
        if (podist.ready) podist.core.checkpointDb()
        super.onDestroy()
    }

    private class Callback(
        private val service: PlaybackService,
    ) : MediaLibrarySession.Callback {
        /**
         * Playback resumption (05): a media button or the system's resume control after the
         * app was gone (reboot, killed) plays the episode played last, from where it stopped.
         */
        override fun onPlaybackResumption(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            isForPlayback: Boolean,
        ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> {
            val result = SettableFuture.create<MediaSession.MediaItemsWithStartPosition>()
            val podist = service.application as PodistCore
            if (!podist.ready) return Futures.immediateFailedFuture(UnsupportedOperationException())
            val job =
                service.scope.launch {
                    val last =
                        try {
                            podist.core.lastPlayed()
                        } catch (e: AppException) {
                            null
                        }
                    if (last == null) {
                        result.setException(UnsupportedOperationException("nothing played yet"))
                        return@launch
                    }
                    val item =
                        MediaItem
                            .Builder()
                            .setMediaId(EPISODE_PREFIX + last.episode)
                            .setMediaMetadata(
                                MediaMetadata
                                    .Builder()
                                    .setTitle(last.title)
                                    .setArtist(last.podcastTitle)
                                    .build(),
                            ).build()
                    // No start position: Rust resumes where listening stopped.
                    result.set(MediaSession.MediaItemsWithStartPosition(listOf(item), 0, C.TIME_UNSET))
                }
            // Media3 must get an answer: also if the service goes away first, or it failed.
            job.invokeOnCompletion { cause ->
                if (!result.isDone) result.setException(cause ?: UnsupportedOperationException("no answer"))
            }
            return result
        }

        override fun onConnect(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
        ): MediaSession.ConnectionResult =
            MediaSession.ConnectionResult
                .AcceptedResultBuilder(session)
                .setAvailableSessionCommands(
                    MediaSession.ConnectionResult.DEFAULT_SESSION_AND_LIBRARY_COMMANDS
                        .buildUpon()
                        .add(SPEED)
                        .add(MARK_PLAYED)
                        // Only the app itself may clear the player.
                        .apply { if (controller.packageName == service.packageName) add(CLEAR) }
                        .build(),
                ).build()

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
            if (customCommand == CLEAR) {
                (session.player as? SkipInputs)?.player?.clear()
                return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
            }
            if (customCommand == MARK_PLAYED) return markPlayed(session.player)
            if (customCommand != SPEED) {
                return Futures.immediateFuture(SessionResult(SessionError.ERROR_NOT_SUPPORTED))
            }
            val player = session.player
            player.setPlaybackSpeed(nextSpeedPreset(player.playbackParameters.speed))
            return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
        }

        override fun onGetLibraryRoot(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<MediaItem>> {
            val tree = tree() ?: return Futures.immediateFuture(LibraryResult.ofError(SessionError.ERROR_NOT_SUPPORTED))
            return Futures.immediateFuture(LibraryResult.ofItem(tree.root(), params))
        }

        override fun onGetChildren(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            parentId: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> =
            answer { tree ->
                val all = tree.children(parentId) ?: return@answer LibraryResult.ofError(SessionError.ERROR_BAD_VALUE)
                val shown = pageOf(all, page, pageSize)
                grantArtwork(browser, shown)
                LibraryResult.ofItemList(shown, params)
            }

        /**
         * Android Auto's search (D99): the library's matches, counted for the browser, which
         * then asks for them page by page.
         */
        override fun onSearch(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            query: String,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<Void>> {
            // Android Auto waits for this count, so it's always sent: 0 when podist isn't
            // ready or the search fails, or the car's search screen spins forever.
            if (tree() == null) session.notifySearchResultChanged(browser, query, 0, params)
            return answer { tree ->
                val count =
                    try {
                        tree.search(query).size
                    } catch (e: Exception) {
                        if (e is kotlinx.coroutines.CancellationException) throw e
                        0
                    }
                session.notifySearchResultChanged(browser, query, count, params)
                LibraryResult.ofVoid()
            }
        }

        override fun onGetSearchResult(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            query: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> =
            answer { tree ->
                val shown = pageOf(tree.search(query), page, pageSize)
                grantArtwork(browser, shown)
                LibraryResult.ofItemList(shown, params)
            }

        override fun onGetItem(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            mediaId: String,
        ): ListenableFuture<LibraryResult<MediaItem>> =
            answer { tree ->
                val item = tree.item(mediaId) ?: return@answer LibraryResult.ofError(SessionError.ERROR_BAD_VALUE)
                grantArtwork(browser, listOf(item))
                LibraryResult.ofItem(item, null)
            }

        /**
         * The browser asking may read these items' artwork, and only it (D86: the provider
         * isn't open to every app).
         */
        private fun grantArtwork(
            browser: MediaSession.ControllerInfo,
            items: List<MediaItem>,
        ) {
            for (item in items) {
                val uri = item.mediaMetadata.artworkUri ?: continue
                try {
                    service.grantUriPermission(browser.packageName, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
                } catch (e: SecurityException) {
                    // Not a package this app can grant to: it shows no artwork.
                }
            }
        }

        private fun tree(): BrowseTree? {
            val podist = service.application as PodistCore
            return if (podist.ready) {
                BrowseTree(
                    podist.core.browseSource(),
                    service.packageName,
                    { id, n -> service.resources.getQuantityString(id, n, n) },
                    { id, args -> service.getString(id, *args) },
                )
            } else {
                null
            }
        }

        /** Answers a browse request from the library, off the main thread's way. */
        private fun <T : Any> answer(block: suspend (BrowseTree) -> LibraryResult<T>): ListenableFuture<LibraryResult<T>> {
            val tree = tree() ?: return Futures.immediateFuture(LibraryResult.ofError<T>(SessionError.ERROR_NOT_SUPPORTED))
            val result = SettableFuture.create<LibraryResult<T>>()
            val job =
                service.scope.launch {
                    result.set(
                        try {
                            block(tree)
                        } catch (e: Exception) {
                            // Rust's errors and UniFFI's: a browser never crashes the app.
                            if (e is kotlinx.coroutines.CancellationException) throw e
                            LibraryResult.ofError<T>(SessionError.ERROR_UNKNOWN)
                        },
                    )
                }
            // Media3 must get an answer: also if the service goes away first.
            job.invokeOnCompletion { if (!result.isDone) result.set(LibraryResult.ofError<T>(SessionError.ERROR_UNKNOWN)) }
            return result
        }

        /**
         * Media3 strips a controller's item URIs. Library episodes are `episode:<id>` and
         * resolved by Rust. The debug player sends a file URI in the request metadata; only
         * files in the app's external files dir are accepted, so another app can't make us
         * open other paths.
         */
        override fun onAddMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: List<MediaItem>,
        ): ListenableFuture<List<MediaItem>> =
            mediaItems
                .singleOrNull()
                ?.requestMetadata
                ?.searchQuery
                ?.let(::playFromSearch) ?: withTitles(
                mediaItems.map { item ->
                    // Episodes need no URI: Rust finds their file or stream by id. One picked
                    // from the browse list leaves its progress line there (D95).
                    if (episodeOf(item.mediaId) != null) return@map BrowseTree.forPlayer(item)
                    val uri = item.requestMetadata.mediaUri?.takeIf(::allowed)
                    item.buildUpon().setUri(uri).build()
                },
            )

        /**
         * Episodes sent without their titles (Android Auto's legacy requests: only the media
         * id) get them, and their saved position to show while they open, from the library
         * before Media3 shows them. A failed read leaves the item as it came.
         */
        private fun withTitles(items: List<MediaItem>): ListenableFuture<List<MediaItem>> {
            val podist = service.application as PodistCore
            if (!podist.ready || items.none(::needsTitles)) return Futures.immediateFuture(items)
            val result = SettableFuture.create<List<MediaItem>>()
            val job =
                service.scope.launch {
                    result.set(
                        items.map { item ->
                            val episode = episodeOf(item.mediaId)?.takeIf { needsTitles(item) } ?: return@map item
                            val details =
                                try {
                                    podist.core.episodeDetails(episode)
                                } catch (e: CancellationException) {
                                    throw e
                                } catch (e: Exception) {
                                    return@map item
                                }
                            item
                                .buildUpon()
                                .setMediaMetadata(
                                    item.mediaMetadata
                                        .buildUpon()
                                        .setTitle(details.title)
                                        .setArtist(details.podcastTitle)
                                        .setExtras(Bundle().apply { putLong(EXTRA_POSITION, details.positionMs.toLong()) })
                                        .build(),
                                ).build()
                        },
                    )
                }
            job.invokeOnCompletion { cause ->
                if (!result.isDone) result.setException(cause ?: UnsupportedOperationException("no answer"))
            }
            return result
        }

        /**
         * Marks the episode playing played (D81) and moves on as if it had ended: its next
         * episode (R5, auto-play next), playing if it was, or a stop when none follows.
         */
        private fun markPlayed(player: Player): ListenableFuture<SessionResult> {
            val podist = service.application as PodistCore
            val episode = player.currentMediaItem?.mediaId?.let(::episodeOf)
            if (!podist.ready || episode == null) {
                return Futures.immediateFuture(SessionResult(SessionError.ERROR_NOT_SUPPORTED))
            }
            val result = SettableFuture.create<SessionResult>()
            val job =
                service.scope.launch {
                    try {
                        val next = podist.core.nextEpisode(episode).also { podist.core.markPlayed(episode, true) }
                        // Changed meanwhile (another episode chosen, or Rust moved on at the
                        // end before Kotlin heard): that one stays.
                        val heard =
                            podist.events.playerState.value
                                ?.itemId
                        if (player.currentMediaItem?.mediaId?.let(::episodeOf) != episode ||
                            (heard != null && heard != episode.toULong())
                        ) {
                            result.set(SessionResult(SessionResult.RESULT_SUCCESS))
                            return@launch
                        }
                        if (next == null) {
                            // Stopped where a played episode starts over: its start.
                            player.pause()
                            player.seekTo(0)
                        } else {
                            val titles = podist.core.episodeTitles(next)
                            val playing = player.playWhenReady
                            player.setMediaItem(
                                MediaItem
                                    .Builder()
                                    .setMediaId(EPISODE_PREFIX + next)
                                    .setMediaMetadata(
                                        MediaMetadata
                                            .Builder()
                                            .setTitle(titles.title)
                                            .setArtist(titles.podcastTitle)
                                            .build(),
                                    ).build(),
                            )
                            // Paused: shown, not opened (nothing fetched until play, D72).
                            if (playing) {
                                player.prepare()
                                player.play()
                            }
                        }
                        result.set(SessionResult(SessionResult.RESULT_SUCCESS))
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        result.set(SessionResult(SessionError.ERROR_UNKNOWN))
                    }
                }
            job.invokeOnCompletion { cause ->
                if (!result.isDone) result.setException(cause ?: UnsupportedOperationException("no answer"))
            }
            return result
        }

        /**
         * "Play X on podist" (Android Auto's voice, 05, D79): X is a podcast; Rust picks its
         * episode, or the one played last for no name. Fails when nothing matches.
         */
        private fun playFromSearch(query: String): ListenableFuture<List<MediaItem>> {
            val podist = service.application as PodistCore
            if (!podist.ready) return Futures.immediateFailedFuture(UnsupportedOperationException())
            val result = SettableFuture.create<List<MediaItem>>()
            val job =
                service.scope.launch {
                    val found =
                        try {
                            podist.core.voiceSearch(query)
                        } catch (e: CancellationException) {
                            throw e
                        } catch (e: Exception) {
                            // Like answer(): a browser never crashes the app.
                            null
                        }
                    if (found == null) {
                        result.setException(UnsupportedOperationException("no podcast matches"))
                        return@launch
                    }
                    val item =
                        MediaItem
                            .Builder()
                            .setMediaId(EPISODE_PREFIX + found.episode)
                            .setMediaMetadata(
                                MediaMetadata
                                    .Builder()
                                    .setTitle(found.title)
                                    .setArtist(found.podcastTitle)
                                    .build(),
                            ).build()
                    result.set(listOf(item))
                }
            job.invokeOnCompletion { cause ->
                if (!result.isDone) result.setException(cause ?: UnsupportedOperationException("no answer"))
            }
            return result
        }

        private fun allowed(uri: Uri): Boolean {
            val dir = service.getExternalFilesDir(null) ?: return false
            val path = uri.path ?: return false
            return uri.scheme == "file" && File(path).canonicalFile.parentFile == dir.canonicalFile
        }
    }
}
