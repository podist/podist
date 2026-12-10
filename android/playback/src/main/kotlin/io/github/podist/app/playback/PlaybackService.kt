// SPDX-License-Identifier: GPL-3.0-or-later
@file:OptIn(UnstableApi::class)

package io.github.podist.app.playback

import android.net.Uri
import android.os.Bundle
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
import io.github.podist.app.core.nextSpeedPreset
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import java.io.File

private const val ROOT_ID = "root"

/** The notification's speed button (05, D44). */
private val SPEED = SessionCommand("io.github.podist.app.SPEED", Bundle.EMPTY)

/**
 * Background playback (05): a Media3 library service around [RustPlayer]. Media3 runs the
 * notification and the foreground state from the player's state. A library service from
 * the start, so Android Auto can connect; the browse tree comes in M3.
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
                .setMediaButtonPreferences(buttons())
                .build()
    }

    /**
     * Notification slots (05, R13): back and forward beside play/pause, never previous/next
     * episode. They send seek back/forward, which [SkipInputs] turns into skip presses.
     * Speed sits in the overflow and cycles Rust's presets (D44).
     */
    private fun buttons(): ImmutableList<CommandButton> =
        ImmutableList.of(
            CommandButton
                .Builder(CommandButton.ICON_SKIP_BACK_15)
                .setDisplayName(getString(R.string.notification_skip_back))
                .setPlayerCommand(Player.COMMAND_SEEK_BACK)
                .setSlots(CommandButton.SLOT_BACK)
                .build(),
            CommandButton
                .Builder(CommandButton.ICON_SKIP_FORWARD_30)
                .setDisplayName(getString(R.string.notification_skip_forward))
                .setPlayerCommand(Player.COMMAND_SEEK_FORWARD)
                .setSlots(CommandButton.SLOT_FORWARD)
                .build(),
            CommandButton
                .Builder(CommandButton.ICON_PLAYBACK_SPEED)
                .setDisplayName(getString(R.string.notification_speed))
                .setSessionCommand(SPEED)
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
                        .build(),
                ).build()

        override fun onCustomCommand(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            customCommand: SessionCommand,
            args: Bundle,
        ): ListenableFuture<SessionResult> {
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
            val root =
                MediaItem
                    .Builder()
                    .setMediaId(ROOT_ID)
                    .setMediaMetadata(
                        MediaMetadata
                            .Builder()
                            .setIsBrowsable(true)
                            .setIsPlayable(false)
                            .build(),
                    ).build()
            return Futures.immediateFuture(LibraryResult.ofItem(root, params))
        }

        override fun onGetChildren(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            parentId: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> =
            Futures.immediateFuture(LibraryResult.ofItemList(ImmutableList.of(), params))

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
            Futures.immediateFuture(
                mediaItems.map { item ->
                    // Episodes need no URI: Rust finds their file or stream by id.
                    if (episodeOf(item.mediaId) != null) return@map item
                    val uri = item.requestMetadata.mediaUri?.takeIf(::allowed)
                    item.buildUpon().setUri(uri).build()
                },
            )

        private fun allowed(uri: Uri): Boolean {
            val dir = service.getExternalFilesDir(null) ?: return false
            val path = uri.path ?: return false
            return uri.scheme == "file" && File(path).canonicalFile.parentFile == dir.canonicalFile
        }
    }
}
