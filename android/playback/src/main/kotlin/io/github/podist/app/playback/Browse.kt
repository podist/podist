// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import io.github.podist.app.core.App
import io.github.podist.app.core.EpisodeSummary
import io.github.podist.app.core.EpisodeTitles
import io.github.podist.app.core.ListedEpisode
import io.github.podist.app.core.Listing
import io.github.podist.app.core.PodcastSummary

const val ROOT_ID = "root"
private const val IN_PROGRESS_ID = "in_progress"
private const val NEW_ID = "new"
private const val PODCASTS_ID = "podcasts"
private const val PODCAST_PREFIX = "podcast:"

/** How many episodes "in progress" and "new" show. */
private const val LISTED = 50u

/** What the browse tree reads from the library (Rust's [App]; a fake in tests). */
interface BrowseSource {
    suspend fun podcasts(): List<PodcastSummary>

    suspend fun episodes(podcast: Long): List<EpisodeSummary>

    suspend fun listed(
        listing: Listing,
        limit: UInt,
    ): List<ListedEpisode>

    suspend fun titles(episode: Long): EpisodeTitles
}

fun App.browseSource() =
    object : BrowseSource {
        override suspend fun podcasts() = this@browseSource.podcasts()

        override suspend fun episodes(podcast: Long) = this@browseSource.episodes(podcast)

        override suspend fun listed(
            listing: Listing,
            limit: UInt,
        ) = listedEpisodes(listing, limit)

        override suspend fun titles(episode: Long) = episodeTitles(episode)
    }

/**
 * The browse tree for Android Auto and other media browsers (05): root → in progress, new,
 * podcasts → a podcast → its episodes, in the podcast's order. Episodes play by their
 * `episode:<id>` media id, which Rust resolves.
 */
class BrowseTree(
    private val core: BrowseSource,
    /** A string resource's text. */
    private val text: (Int) -> String,
) {
    fun root(): MediaItem = folder(ROOT_ID, null)

    /** The children of [parentId], or null if there's no such node. */
    suspend fun children(parentId: String): List<MediaItem>? =
        when {
            parentId == ROOT_ID ->
                listOf(
                    folder(IN_PROGRESS_ID, text(R.string.browse_in_progress)),
                    folder(NEW_ID, text(R.string.browse_new)),
                    folder(PODCASTS_ID, text(R.string.browse_podcasts)),
                )
            parentId == IN_PROGRESS_ID -> listed(Listing.IN_PROGRESS)
            parentId == NEW_ID -> listed(Listing.NEW)
            parentId == PODCASTS_ID ->
                core.podcasts().map { folder(PODCAST_PREFIX + it.id, it.title.ifEmpty { it.feedUrl }) }
            parentId.startsWith(PODCAST_PREFIX) -> {
                val id = parentId.removePrefix(PODCAST_PREFIX).toLongOrNull() ?: return null
                val title = core.podcasts().firstOrNull { it.id == id }?.title ?: return null
                core.episodes(id).map { episode(it.id, it.title, title) }
            }
            else -> null
        }

    /** The episode [mediaId] names, with its titles; null for anything else. */
    suspend fun item(mediaId: String): MediaItem? {
        val id = episodeOf(mediaId) ?: return null
        val titles = core.titles(id)
        return episode(id, titles.title, titles.podcastTitle)
    }

    private suspend fun listed(listing: Listing) = core.listed(listing, LISTED).map { episode(it.id, it.title, it.podcastTitle) }

    private fun folder(
        id: String,
        title: String?,
    ) = MediaItem
        .Builder()
        .setMediaId(id)
        .setMediaMetadata(
            MediaMetadata
                .Builder()
                .setTitle(title)
                .setIsBrowsable(true)
                .setIsPlayable(false)
                .setMediaType(
                    if (id.startsWith(PODCAST_PREFIX)) MediaMetadata.MEDIA_TYPE_PODCAST else MediaMetadata.MEDIA_TYPE_FOLDER_MIXED,
                ).build(),
        ).build()

    private fun episode(
        id: Long,
        title: String,
        podcastTitle: String,
    ) = MediaItem
        .Builder()
        .setMediaId(EPISODE_PREFIX + id)
        .setMediaMetadata(
            MediaMetadata
                .Builder()
                .setTitle(title)
                .setArtist(podcastTitle)
                .setIsBrowsable(false)
                .setIsPlayable(true)
                .setMediaType(MediaMetadata.MEDIA_TYPE_PODCAST_EPISODE)
                .build(),
        ).build()
}
