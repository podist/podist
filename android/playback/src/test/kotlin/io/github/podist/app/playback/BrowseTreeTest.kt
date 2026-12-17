// SPDX-License-Identifier: GPL-3.0-or-later
@file:OptIn(UnstableApi::class)

package io.github.podist.app.playback

import androidx.annotation.OptIn
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.MediaConstants
import io.github.podist.app.core.AppException
import io.github.podist.app.core.BrowseItem
import io.github.podist.app.core.BrowseNode
import io.github.podist.app.core.DownloadState
import io.github.podist.app.core.EpisodeDetails
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class BrowseTreeTest {
    private val source =
        object : BrowseSource {
            override suspend fun children(node: BrowseNode) =
                when (node) {
                    BrowseNode.Root ->
                        listOf(
                            BrowseItem.Folder(BrowseNode.InProgress, "", null, 0u, 0u),
                            BrowseItem.Folder(BrowseNode.New, "", null, 0u, 0u),
                            BrowseItem.Folder(BrowseNode.Podcasts, "", null, 0u, 0u),
                        )
                    BrowseNode.InProgress -> listOf(BrowseItem.Episode(11, "Ep 2", "Serial", null, 30_000u, 120_000, false))
                    BrowseNode.New -> emptyList()
                    BrowseNode.Podcasts ->
                        listOf(
                            BrowseItem.Folder(BrowseNode.Podcast(1), "Serial", null, 2u, 1u),
                            BrowseItem.Folder(BrowseNode.Podcast(2), "Quiet", null, 0u, 0u),
                        )
                    is BrowseNode.Podcast ->
                        if (node.id == 1L) {
                            listOf(
                                BrowseItem.Episode(10, "Ep 1", "Serial", null, 0u, null, false),
                                BrowseItem.Episode(12, "Ep 0", "Serial", null, 5_000u, 60_000, true),
                            )
                        } else {
                            null
                        }
                }

            override suspend fun search(query: String) =
                if (query == "serial") listOf(BrowseItem.Folder(BrowseNode.Podcast(1), "Serial", null, 2u, 1u)) else emptyList()

            override suspend fun details(episode: Long) =
                if (episode == 10L) {
                    EpisodeDetails(10, 1, "Serial", "Ep 1", null, null, 60_000, DownloadState.NONE, 15_000u, false)
                } else {
                    throw AppException.Internal("gone")
                }
        }

    private val tree =
        BrowseTree(source, quantity = { id, n -> "q$id:$n" }) { id, args ->
            "text $id" +
                args.joinToString(prefix = if (args.isEmpty()) "" else ":", separator = ",")
        }

    private fun children(parent: String) = runBlocking { tree.children(parent) }

    private fun item(id: String) = runBlocking { tree.item(id) }

    @Test
    fun the_tree_goes_from_root_to_episodes() {
        val sep = "text ${R.string.browse_separator}"
        val root = children(ROOT_ID)!!
        assertEquals(listOf("in_progress", "new", "podcasts"), root.map { it.mediaId })
        assertEquals("text ${R.string.browse_in_progress}", root[0].mediaMetadata.title)
        assertEquals(true, root[0].mediaMetadata.isBrowsable)
        assertEquals(listOf("episode:11"), children("in_progress")!!.map { it.mediaId })
        assertEquals(emptyList<String>(), children("new")!!.map { it.mediaId })
        val podcasts = children("podcasts")!!
        assertEquals("podcast:1", podcasts[0].mediaId)
        assertEquals("Serial", podcasts[0].mediaMetadata.title)
        // A podcast's subtitle, as its row in the app (D95); none with nothing new or started.
        assertEquals(
            "q${R.plurals.browse_new_episodes}:2${sep}q${R.plurals.browse_in_progress_episodes}:1",
            podcasts[0].mediaMetadata.subtitle,
        )
        assertNull(podcasts[1].mediaMetadata.subtitle)
        val episodes = children("podcast:1")!!
        assertEquals(listOf("episode:10", "episode:12"), episodes.map { it.mediaId })

        // The car's played marks and progress bar (D95).
        // What each listed episode and a looked-up one carry.
        val listed = runBlocking { source.children(BrowseNode.Podcast(1)) }!!.filterIsInstance<BrowseItem.Episode>()
        assertEquals(
            listOf(BrowseTree.Progress(0u, null, false), BrowseTree.Progress(5_000u, 60_000, true)),
            listed.map(BrowseTree::progressOf),
        )
        assertEquals(
            BrowseTree.Progress(15_000u, 60_000, false),
            BrowseTree.progressOf(runBlocking { source.details(10) }),
        )
        val started = BrowseTree.Progress(30_000u, 120_000, false)
        assertEquals(MediaConstants.EXTRAS_VALUE_COMPLETION_STATUS_PARTIALLY_PLAYED, started.status())
        assertEquals(0.25, started.fraction()!!, 1e-9)
        val done = BrowseTree.Progress(5_000u, 60_000, true)
        assertEquals(MediaConstants.EXTRAS_VALUE_COMPLETION_STATUS_FULLY_PLAYED, done.status())
        assertNull(done.fraction())
        val fresh = BrowseTree.Progress(0u, null, false)
        assertEquals(MediaConstants.EXTRAS_VALUE_COMPLETION_STATUS_NOT_PLAYED, fresh.status())
        assertNull(fresh.fraction())
        assertNull("no length, no bar", BrowseTree.Progress(5_000u, null, false).fraction())
        assertEquals(1.0, BrowseTree.Progress(90_000u, 60_000, false).fraction()!!, 1e-9)
        assertEquals(90_000L, started.leftMs())
        assertNull(done.leftMs())
        assertNull(fresh.leftMs())
        assertEquals("at least a minute", 60_000L, BrowseTree.Progress(59_500u, 60_000, false).leftMs())
        assertEquals(true, episodes[0].mediaMetadata.isPlayable)
        assertEquals("Serial", episodes[0].mediaMetadata.artist)
        // The second line says how far (D95): nothing for one not started, "played" when done,
        // time left when started.
        assertEquals("Serial", episodes[0].mediaMetadata.subtitle)
        assertEquals("text ${R.string.browse_played}${sep}Serial", episodes[1].mediaMetadata.subtitle)
        assertEquals(
            "text ${R.string.browse_left}:text ${R.string.browse_minutes}:2${sep}Serial",
            children("in_progress")!![0].mediaMetadata.subtitle,
        )
    }

    @Test
    fun search_results_and_pages() {
        val found = runBlocking { tree.search("serial") }
        assertEquals(listOf("podcast:1"), found.map { it.mediaId })
        assertEquals(true, found[0].mediaMetadata.isBrowsable)
        assertEquals(emptyList<String>(), runBlocking { tree.search("x") }.map { it.mediaId })
        val all = (1..5).toList()
        assertEquals(listOf(3, 4), pageOf(all, 1, 2))
        assertEquals(listOf(5), pageOf(all, 2, 2))
        assertEquals(emptyList<Int>(), pageOf(all, 3, 2))
        assertEquals(all, pageOf(all, 0, 0))
        assertEquals("no overflow", emptyList<Int>(), pageOf(all, Int.MAX_VALUE, Int.MAX_VALUE))
    }

    @Test
    fun long_podcast_names_are_cut_in_the_car() {
        assertEquals("Serial", capped("Serial"))
        val thirty = "a".repeat(NAME_MAX)
        assertEquals(thirty, capped(thirty))
        assertEquals(
            "Actually Sounds Like (A-Side/\u2026",
            capped("Actually Sounds Like (A-Side/B-Side Combined Audio Feed)"),
        )
        assertEquals(NAME_MAX, capped("x".repeat(80)).length)
        // A space before the cut doesn't stay before the ellipsis.
        assertEquals("a".repeat(28) + "\u2026", capped("a".repeat(28) + " bcdef"))
        // Whole characters: an emoji isn't split.
        val emoji = "\uD83C\uDF99".repeat(40)
        assertEquals(NAME_MAX, capped(emoji).codePointCount(0, capped(emoji).length))
        // Characters made of several code points stay whole at the cut: a family (joined
        // emoji), a flag (a pair), an accent written apart.
        val family = "\uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67"
        assertEquals("a".repeat(28) + family + "\u2026", capped("a".repeat(28) + family + "bcdef"))
        assertEquals("a".repeat(29) + "\u2026", capped("a".repeat(29) + family + "bcdef"))
        val flag = "\uD83C\uDDE8\uD83C\uDDE6"
        assertEquals("a".repeat(28) + flag + "\u2026", capped("a".repeat(28) + flag + "xyz"))
        val accent = "e\u0301"
        assertEquals("a".repeat(28) + accent + "\u2026", capped("a".repeat(28) + accent + "xyz"))
        // Thirty such characters fit as they are.
        assertEquals(family.repeat(NAME_MAX), capped(family.repeat(NAME_MAX)))
    }

    @Test
    fun a_browsed_episode_goes_to_the_player_without_its_progress_line() {
        val browsed = children("in_progress")!![0]
        val played = BrowseTree.forPlayer(browsed)
        assertEquals("Serial", played.mediaMetadata.subtitle)
        assertEquals("Ep 2", played.mediaMetadata.title)
        assertEquals("episode:11", played.mediaId)
        // Not an episode: as it was.
        val folder = children(ROOT_ID)!![0]
        assertEquals(folder, BrowseTree.forPlayer(folder))
    }

    @Test
    fun items_and_unknown_nodes() {
        assertNull(children("podcast:99"))
        assertNull(children("podcast:x"))
        assertNull(children("elsewhere"))
        assertEquals("Ep 1", item("episode:10")!!.mediaMetadata.title)
        assertNull(item("episode:999"))
        assertEquals("Serial", item("podcast:1")!!.mediaMetadata.title)
        assertNull(item("podcast:99"))
        assertEquals("text ${R.string.browse_new}", item("new")!!.mediaMetadata.title)
        assertNull(item("elsewhere"))
    }
}
