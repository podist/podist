// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import io.github.podist.app.core.AppException
import io.github.podist.app.core.ArtworkSize
import kotlinx.coroutines.runBlocking
import java.io.File
import java.io.FileNotFoundException

/** The authority's suffix after the package (the manifest's `${applicationId}.artwork`). */
private const val AUTHORITY_SUFFIX = ".artwork"
private const val PODCAST = "podcast"
private const val EPISODE = "episode"

/** Where browsers (Android Auto) read a podcast's artwork (05: the 512 px size). */
fun podcastArtworkUri(
    packageName: String,
    podcast: Long,
): Uri = artworkUri(packageName, PODCAST, podcast)

/** An episode's artwork, or its podcast's when it has none of its own. */
fun episodeArtworkUri(
    packageName: String,
    episode: Long,
): Uri = artworkUri(packageName, EPISODE, episode)

private fun artworkUri(
    packageName: String,
    kind: String,
    id: Long,
): Uri =
    Uri
        .Builder()
        .scheme("content")
        .authority(packageName + AUTHORITY_SUFFIX)
        .appendPath(kind)
        .appendPath(id.toString())
        .build()

/**
 * Serves podcast and episode artwork to browsers that can't read podist's files (Android
 * Auto, 05), read-only, by id: Rust fetches it the first time. Only artwork files are
 * served; any other request finds nothing.
 */
class ArtworkProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun getType(uri: Uri): String = "image/*"

    override fun openFile(
        uri: Uri,
        mode: String,
    ): ParcelFileDescriptor {
        if (mode != "r") throw SecurityException("read only")
        val context = context ?: throw FileNotFoundException()
        val podist = context.applicationContext as? PodistCore ?: throw FileNotFoundException()
        if (!podist.ready) throw FileNotFoundException()
        val (kind, idText) = uri.pathSegments.takeIf { it.size == 2 } ?: throw FileNotFoundException()
        val id = idText.toLongOrNull() ?: throw FileNotFoundException()
        val path =
            try {
                // A binder thread, not the main one: waiting for a first fetch is fine.
                runBlocking {
                    when (kind) {
                        PODCAST -> podist.core.podcastArtwork(id, ArtworkSize.MEDIUM)
                        EPISODE -> podist.core.episodeArtwork(id, ArtworkSize.MEDIUM)
                        else -> null
                    }
                }
            } catch (e: AppException) {
                null
            } ?: throw FileNotFoundException()
        // Only what Rust keeps as artwork, under the app's own files.
        val file = File(path).canonicalFile
        if (!file.path.startsWith(context.filesDir.canonicalPath + File.separator)) throw FileNotFoundException()
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor? = null

    override fun insert(
        uri: Uri,
        values: ContentValues?,
    ): Uri? = null

    override fun delete(
        uri: Uri,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = 0

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = 0
}
