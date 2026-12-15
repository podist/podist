// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.BrowseItem
import io.github.podist.app.core.BrowseNode
import io.github.podist.app.core.EpisodeTitles

const val ROOT_ID = "root"
const val IN_PROGRESS_ID = "in_progress"
const val NEW_ID = "new"
const val PODCASTS_ID = "podcasts"
private const val PODCAST_PREFIX = "podcast:"

/** What the browse tree reads from Rust ([App]; a fake in tests). */
interface BrowseSource {
    /** The children of [node], or null for a podcast that isn't there. */
    suspend fun children(node: BrowseNode): List<BrowseItem>?

    suspend fun titles(episode: Long): EpisodeTitles
}

fun App.browseSource() =
    object : BrowseSource {
        override suspend fun children(node: BrowseNode) = browseChildren(node)

        override suspend fun titles(episode: Long) = episodeTitles(episode)
    }

/**
 * Media3 items for the browse tree Rust builds (05): root → in progress, new, podcasts → a
 * podcast → its episodes. Here only media ids and the fixed folders' names. Episodes play
 * by their `episode:<id>` media id, which Rust resolves.
 */
class BrowseTree(
    private val core: BrowseSource,
    /** The app's package, for artwork URIs ([ArtworkProvider]); null: no artwork (tests). */
    private val packageName: String? = null,
    /** A string resource's text. */
    private val text: (Int) -> String,
) {
    fun root(): MediaItem = folder(BrowseNode.Root, "")

    /** The children of [parentId], or null if there's no such node. */
    suspend fun children(parentId: String): List<MediaItem>? {
        val node = nodeOf(parentId) ?: return null
        return core.children(node)?.map { child ->
            when (child) {
                is BrowseItem.Folder -> folder(child.node, child.title, child.artwork)
                is BrowseItem.Episode -> episode(child.id, child.title, child.podcastTitle, child.artwork)
            }
        }
    }

    /** The item [mediaId] names (a folder, or an episode with its titles); null if none. */
    suspend fun item(mediaId: String): MediaItem? {
        episodeOf(mediaId)?.let { id ->
            val titles =
                try {
                    core.titles(id)
                } catch (e: AppException) {
                    return null
                }
            return episode(id, titles.title, titles.podcastTitle)
        }
        val node = nodeOf(mediaId) ?: return null
        if (node !is BrowseNode.Podcast) return folder(node, "")
        // A podcast's name, as its parent lists it.
        return core
            .children(BrowseNode.Podcasts)
            ?.filterIsInstance<BrowseItem.Folder>()
            ?.firstOrNull { it.node == node }
            ?.let { folder(node, it.title, it.artwork) }
    }

    private fun folder(
        node: BrowseNode,
        title: String,
        artwork: String? = null,
    ) = MediaItem
        .Builder()
        .setMediaId(idOf(node))
        .setMediaMetadata(
            MediaMetadata
                .Builder()
                .setTitle(title.ifEmpty { nameOf(node) })
                .setIsBrowsable(true)
                .setIsPlayable(false)
                .apply {
                    if (node is BrowseNode.Podcast && packageName != null && artwork != null) {
                        setArtworkUri(artworkUri(packageName, ArtworkKind.PODCAST, node.id, artwork))
                    }
                }.setMediaType(
                    if (node is BrowseNode.Podcast) MediaMetadata.MEDIA_TYPE_PODCAST else MediaMetadata.MEDIA_TYPE_FOLDER_MIXED,
                ).build(),
        ).build()

    private fun nameOf(node: BrowseNode): String? =
        when (node) {
            BrowseNode.InProgress -> text(R.string.browse_in_progress)
            BrowseNode.New -> text(R.string.browse_new)
            BrowseNode.Podcasts -> text(R.string.browse_podcasts)
            else -> null
        }

    private fun episode(
        id: Long,
        title: String,
        podcastTitle: String,
        artwork: String? = null,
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
                .apply {
                    if (packageName != null && artwork != null) {
                        setArtworkUri(artworkUri(packageName, ArtworkKind.EPISODE, id, artwork))
                    }
                }.setMediaType(MediaMetadata.MEDIA_TYPE_PODCAST_EPISODE)
                .build(),
        ).build()

    companion object {
        fun idOf(node: BrowseNode): String =
            when (node) {
                BrowseNode.Root -> ROOT_ID
                BrowseNode.InProgress -> IN_PROGRESS_ID
                BrowseNode.New -> NEW_ID
                BrowseNode.Podcasts -> PODCASTS_ID
                is BrowseNode.Podcast -> PODCAST_PREFIX + node.id
            }

        fun nodeOf(id: String): BrowseNode? =
            when {
                id == ROOT_ID -> BrowseNode.Root
                id == IN_PROGRESS_ID -> BrowseNode.InProgress
                id == NEW_ID -> BrowseNode.New
                id == PODCASTS_ID -> BrowseNode.Podcasts
                id.startsWith(PODCAST_PREFIX) -> id.removePrefix(PODCAST_PREFIX).toLongOrNull()?.let { BrowseNode.Podcast(it) }
                else -> null
            }
    }
}
