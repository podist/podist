// SPDX-License-Identifier: GPL-3.0-or-later
@file:OptIn(UnstableApi::class)

package io.github.podist.app.playback

import android.os.Bundle
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.MediaConstants
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.BrowseItem
import io.github.podist.app.core.BrowseNode
import io.github.podist.app.core.EpisodeDetails
import java.text.BreakIterator

const val ROOT_ID = "root"
const val IN_PROGRESS_ID = "in_progress"
const val NEW_ID = "new"
const val PODCASTS_ID = "podcasts"

/** The most of a podcast's name an episode's line in the car shows (D95). */
internal const val NAME_MAX = 30

/**
 * [name], cut to [NAME_MAX] characters with an ellipsis. Characters as people see them
 * (grapheme clusters): a family emoji, a flag or an accented letter is one, never cut inside.
 */
internal fun capped(name: String): String {
    val chars = BreakIterator.getCharacterInstance().apply { setText(name) }
    var end = 0
    repeat(NAME_MAX) {
        val next = chars.next()
        if (next == BreakIterator.DONE) return name
        if (it < NAME_MAX - 1) end = next
    }
    // Exactly NAME_MAX characters: it fits.
    if (chars.next() == BreakIterator.DONE) return name
    return name.substring(0, end).trimEnd() + "\u2026"
}

private const val MINUTE_MS = 60_000L
private const val PODCAST_PREFIX = "podcast:"

/** What the browse tree reads from Rust ([App]; a fake in tests). */
interface BrowseSource {
    /** The children of [node], or null for a podcast that isn't there. */
    suspend fun children(node: BrowseNode): List<BrowseItem>?

    /** An episode's titles and progress, and its podcast. */
    suspend fun details(episode: Long): EpisodeDetails

    /** Android Auto's search (D99): matching podcasts, then episodes, from the library. */
    suspend fun search(query: String): List<BrowseItem>
}

fun App.browseSource() =
    object : BrowseSource {
        override suspend fun children(node: BrowseNode) = browseChildren(node)

        override suspend fun details(episode: Long) = episodeDetails(episode)

        override suspend fun search(query: String) = browseSearch(query)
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
    /** A plurals resource's text for a count (resource, count). */
    private val quantity: (Int, Int) -> String,
    /** A string resource's text, formatted with the arguments. */
    private val format: (Int, Array<out Any>) -> String,
) {
    private fun text(
        id: Int,
        vararg args: Any,
    ): String = format(id, args)

    fun root(): MediaItem = folder(BrowseNode.Root, "")

    /** The children of [parentId], or null if there's no such node. */
    suspend fun children(parentId: String): List<MediaItem>? {
        val node = nodeOf(parentId) ?: return null
        return core.children(node)?.map(::toItem)
    }

    /** Android Auto's search results (D99), as the browse lists show them. */
    suspend fun search(query: String): List<MediaItem> = core.search(query).map(::toItem)

    private fun toItem(child: BrowseItem): MediaItem =
        when (child) {
            is BrowseItem.Folder -> folder(child.node, child.title, child.artwork, counts(child.newEpisodes, child.inProgress))
            is BrowseItem.Episode -> episode(child.id, child.title, child.podcastTitle, child.artwork, progressOf(child))
        }

    /** The item [mediaId] names (a folder, or an episode with its titles and progress); null if none. */
    suspend fun item(mediaId: String): MediaItem? {
        episodeOf(mediaId)?.let { id ->
            val details =
                try {
                    core.details(id)
                } catch (e: AppException) {
                    return null
                }
            return episode(id, details.title, details.podcastTitle, progress = progressOf(details))
        }
        val node = nodeOf(mediaId) ?: return null
        if (node !is BrowseNode.Podcast) return folder(node, "")
        // A podcast's name, as its parent lists it.
        return core
            .children(BrowseNode.Podcasts)
            ?.filterIsInstance<BrowseItem.Folder>()
            ?.firstOrNull { it.node == node }
            ?.let { folder(node, it.title, it.artwork, counts(it.newEpisodes, it.inProgress)) }
    }

    /** A podcast's subtitle in the car, as its row in the app: "2 new · 1 in progress" (D95). */
    private fun counts(
        new: UInt,
        inProgress: UInt,
    ): String? =
        listOfNotNull(
            new.toInt().takeIf { it > 0 }?.let { quantity(R.plurals.browse_new_episodes, it) },
            inProgress.toInt().takeIf { it > 0 }?.let { quantity(R.plurals.browse_in_progress_episodes, it) },
        ).joinToString(text(R.string.browse_separator)).ifEmpty { null }

    /**
     * An episode's second line: how far it is, as the app's in-progress page says it ("49 min
     * left", "played"; Android Auto draws no progress bar, user 2026-12-17: Audible and Pocket
     * Casts put it in this line too), then its podcast, cut to [NAME_MAX] characters. The time
     * comes first so a narrow screen cuts the name, never the time: the app can't know the
     * car's screen width (D95).
     */
    private fun episodeLine(
        podcastTitle: String,
        progress: Progress?,
    ): String {
        val left = progress?.leftMs()?.let { text(R.string.browse_left, duration(it)) }
        val state = if (progress?.played == true) text(R.string.browse_played) else left
        return listOfNotNull(state, capped(podcastTitle)).joinToString(text(R.string.browse_separator))
    }

    /** As the app writes lengths: "49 min", "1 h 21 min". */
    private fun duration(ms: Long): String {
        val minutes = ((ms + 30_000) / 60_000).toInt()
        return if (minutes < 60) text(R.string.browse_minutes, minutes) else text(R.string.browse_hours_minutes, minutes / 60, minutes % 60)
    }

    private fun folder(
        node: BrowseNode,
        title: String,
        artwork: String? = null,
        subtitle: String? = null,
    ) = MediaItem
        .Builder()
        .setMediaId(idOf(node))
        .setMediaMetadata(
            MediaMetadata
                .Builder()
                .setTitle(title.ifEmpty { nameOf(node) })
                // With a display title, the legacy browser (Android Auto) takes the subtitle as
                // given; without one, it makes its lines from the title, artist, album...
                .setDisplayTitle(title.ifEmpty { nameOf(node) })
                .setSubtitle(subtitle)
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
        progress: Progress? = null,
    ) = MediaItem
        .Builder()
        .setMediaId(EPISODE_PREFIX + id)
        .setMediaMetadata(
            MediaMetadata
                .Builder()
                .setTitle(title)
                .setDisplayTitle(title)
                .setArtist(podcastTitle)
                .setSubtitle(episodeLine(podcastTitle, progress))
                .setIsBrowsable(false)
                .setIsPlayable(true)
                .apply {
                    if (packageName != null && artwork != null) {
                        setArtworkUri(artworkUri(packageName, ArtworkKind.EPISODE, id, artwork))
                    }
                    progress?.let { setExtras(it.extras()) }
                }.setMediaType(MediaMetadata.MEDIA_TYPE_PODCAST_EPISODE)
                .build(),
        ).build()

    /** Where an episode is, for the car's played marks and progress bar (D95). */
    data class Progress(
        val positionMs: ULong,
        val durationMs: Long?,
        val played: Boolean,
    ) {
        /** Played, started or not: Android Auto's completion status. */
        fun status(): Int =
            when {
                played -> MediaConstants.EXTRAS_VALUE_COMPLETION_STATUS_FULLY_PLAYED
                positionMs > 0u -> MediaConstants.EXTRAS_VALUE_COMPLETION_STATUS_PARTIALLY_PLAYED
                else -> MediaConstants.EXTRAS_VALUE_COMPLETION_STATUS_NOT_PLAYED
            }

        /** Time left: for one started and not played, with a known length; at least a minute ("0 min left" reads as done). */
        fun leftMs(): Long? {
            val total = durationMs?.takeIf { it > 0 } ?: return null
            return if (!played && positionMs > 0u) maxOf(total - positionMs.toLong(), MINUTE_MS) else null
        }

        /** The bar's fill, 0–1: only for one started and not played, with a known length. */
        fun fraction(): Double? {
            val total = durationMs?.takeIf { it > 0 } ?: return null
            return if (!played && positionMs > 0u) (positionMs.toDouble() / total).coerceIn(0.0, 1.0) else null
        }

        fun extras(): Bundle =
            Bundle().apply {
                putInt(MediaConstants.EXTRAS_KEY_COMPLETION_STATUS, status())
                fraction()?.let { putDouble(MediaConstants.EXTRAS_KEY_COMPLETION_PERCENTAGE, it) }
            }
    }

    companion object {
        /** An episode's progress for the car, as the browse tree lists it (D95). */
        fun progressOf(e: BrowseItem.Episode) = Progress(e.positionMs, e.durationMs, e.played)

        /**
         * A browsed episode as it goes to the player: its subtitle back to its podcast and no
         * progress extras, which are a snapshot of the browse list ("49 min left") and would
         * otherwise stay on now playing for the whole listen. Other items as they are.
         */
        fun forPlayer(item: MediaItem): MediaItem {
            if (episodeOf(item.mediaId) == null) return item
            val m = item.mediaMetadata
            val extras =
                m.extras?.let {
                    Bundle(it).apply {
                        remove(MediaConstants.EXTRAS_KEY_COMPLETION_STATUS)
                        remove(MediaConstants.EXTRAS_KEY_COMPLETION_PERCENTAGE)
                    }
                }
            return item
                .buildUpon()
                .setMediaMetadata(
                    m
                        .buildUpon()
                        .setSubtitle(m.artist)
                        .setExtras(extras)
                        .build(),
                ).build()
        }

        /** The same, for an item looked up by its id. */
        fun progressOf(d: EpisodeDetails) = Progress(d.positionMs, d.durationMs, d.played)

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

/** One page of a browse list or search result; all of it for a page size of 0 or less. */
internal fun <T> pageOf(
    all: List<T>,
    page: Int,
    pageSize: Int,
): List<T> {
    // Long: a browser's page × size can overflow an Int.
    val from = page.toLong() * pageSize
    return when {
        pageSize <= 0 -> all
        from >= all.size -> emptyList()
        else -> all.subList(from.toInt(), minOf(all.size.toLong(), from + pageSize).toInt())
    }
}
