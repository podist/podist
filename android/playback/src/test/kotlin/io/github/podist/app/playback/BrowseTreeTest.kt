// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import io.github.podist.app.core.DownloadState
import io.github.podist.app.core.EpisodeSummary
import io.github.podist.app.core.EpisodeTitles
import io.github.podist.app.core.ListedEpisode
import io.github.podist.app.core.Listing
import io.github.podist.app.core.PodcastSummary
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class BrowseTreeTest {
    private val source =
        object : BrowseSource {
            override suspend fun podcasts() =
                listOf(PodcastSummary(1, "Serial", "https://s/feed"), PodcastSummary(2, "", "https://untitled/feed"))

            override suspend fun episodes(podcast: Long) =
                if (podcast == 1L) {
                    listOf(EpisodeSummary(10, "Ep 1", null, null, DownloadState.NONE, 0uL, false))
                } else {
                    emptyList()
                }

            override suspend fun listed(
                listing: Listing,
                limit: UInt,
            ) = when (listing) {
                Listing.IN_PROGRESS -> listOf(ListedEpisode(11, "Ep 2", "Serial"))
                Listing.NEW -> listOf(ListedEpisode(12, "Ep 3", "Serial"))
            }

            override suspend fun titles(episode: Long) = EpisodeTitles("Ep $episode", "Serial")
        }

    private val tree = BrowseTree(source) { "text $it" }

    private fun children(parent: String) = runBlocking { tree.children(parent) }

    private fun ids(parent: String) = children(parent)?.map { it.mediaId }

    @Test
    fun the_tree_goes_from_root_to_episodes() {
        assertEquals(listOf("in_progress", "new", "podcasts"), ids(ROOT_ID))
        val root = children(ROOT_ID)!!
        assertEquals("text ${R.string.browse_in_progress}", root[0].mediaMetadata.title)
        assertEquals(true, root[0].mediaMetadata.isBrowsable)
        assertEquals(listOf("episode:11"), ids("in_progress"))
        assertEquals(listOf("episode:12"), ids("new"))
        assertEquals(listOf("podcast:1", "podcast:2"), ids("podcasts"))
        assertEquals("https://untitled/feed", children("podcasts")!![1].mediaMetadata.title)
        val episodes = children("podcast:1")!!
        assertEquals(listOf("episode:10"), episodes.map { it.mediaId })
        assertEquals(true, episodes[0].mediaMetadata.isPlayable)
        assertEquals("Serial", episodes[0].mediaMetadata.artist)
    }

    @Test
    fun unknown_nodes_are_none() {
        assertNull(ids("podcast:99"))
        assertNull(ids("podcast:x"))
        assertNull(ids("elsewhere"))
        assertNull(runBlocking { tree.item("podcast:1") })
        assertEquals("Ep 10", runBlocking { tree.item("episode:10") }!!.mediaMetadata.title)
    }
}
