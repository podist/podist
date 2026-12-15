// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import io.github.podist.app.core.AppException
import io.github.podist.app.core.BrowseItem
import io.github.podist.app.core.BrowseNode
import io.github.podist.app.core.EpisodeTitles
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
                            BrowseItem.Folder(BrowseNode.InProgress, "", null),
                            BrowseItem.Folder(BrowseNode.New, "", null),
                            BrowseItem.Folder(BrowseNode.Podcasts, "", null),
                        )
                    BrowseNode.InProgress -> listOf(BrowseItem.Episode(11, "Ep 2", "Serial", null))
                    BrowseNode.New -> emptyList()
                    BrowseNode.Podcasts -> listOf(BrowseItem.Folder(BrowseNode.Podcast(1), "Serial", null))
                    is BrowseNode.Podcast -> if (node.id == 1L) listOf(BrowseItem.Episode(10, "Ep 1", "Serial", null)) else null
                }

            override suspend fun titles(episode: Long) =
                if (episode == 10L) EpisodeTitles("Ep 1", "Serial") else throw AppException.Internal("gone")
        }

    private val tree = BrowseTree(source) { "text $it" }

    private fun children(parent: String) = runBlocking { tree.children(parent) }

    private fun item(id: String) = runBlocking { tree.item(id) }

    @Test
    fun the_tree_goes_from_root_to_episodes() {
        val root = children(ROOT_ID)!!
        assertEquals(listOf("in_progress", "new", "podcasts"), root.map { it.mediaId })
        assertEquals("text ${R.string.browse_in_progress}", root[0].mediaMetadata.title)
        assertEquals(true, root[0].mediaMetadata.isBrowsable)
        assertEquals(listOf("episode:11"), children("in_progress")!!.map { it.mediaId })
        assertEquals(emptyList<String>(), children("new")!!.map { it.mediaId })
        val podcasts = children("podcasts")!!
        assertEquals("podcast:1", podcasts[0].mediaId)
        assertEquals("Serial", podcasts[0].mediaMetadata.title)
        val episodes = children("podcast:1")!!
        assertEquals(listOf("episode:10"), episodes.map { it.mediaId })
        assertEquals(true, episodes[0].mediaMetadata.isPlayable)
        assertEquals("Serial", episodes[0].mediaMetadata.artist)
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
