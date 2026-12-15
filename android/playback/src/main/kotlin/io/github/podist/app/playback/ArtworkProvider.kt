// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import java.io.File
import java.io.FileNotFoundException

/** The authority's suffix after the package (the manifest's `${applicationId}.artwork`). */
private const val AUTHORITY_SUFFIX = ".artwork"
private const val PODCAST_SEGMENT = "podcast"
private const val EPISODE_SEGMENT = "episode"

/**
 * Where a browser (Android Auto) reads a stored artwork file (05, D86): by kind and id,
 * with the file's name as a version, so a new image gets a new URI (browsers cache by it).
 */
fun artworkUri(
    packageName: String,
    kind: ArtworkKind,
    id: Long,
    path: String,
): Uri =
    Uri
        .Builder()
        .scheme("content")
        .authority(packageName + AUTHORITY_SUFFIX)
        .appendPath(kind.segment)
        .appendPath(id.toString())
        .appendQueryParameter("v", File(path).name)
        .build()

enum class ArtworkKind(
    val segment: String,
) {
    PODCAST(PODCAST_SEGMENT),
    EPISODE(EPISODE_SEGMENT),
}

/**
 * Serves stored podcast and episode artwork to browsers that can't read podist's files
 * (Android Auto, 05, D86): read-only, never fetching (browsing on mobile data must not
 * download images), and only to apps granted a URI (the browser asking, by the service).
 */
class ArtworkProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun getType(uri: Uri): String? =
        stored(uri)?.let { path ->
            when (File(path).extension.lowercase()) {
                "png" -> "image/png"
                "webp" -> "image/webp"
                else -> "image/jpeg"
            }
        }

    override fun openFile(
        uri: Uri,
        mode: String,
    ): ParcelFileDescriptor {
        if (mode != "r") throw SecurityException("read only")
        val context = context ?: throw FileNotFoundException()
        val path = stored(uri) ?: throw FileNotFoundException()
        // Only what Rust keeps as artwork, under the app's own files.
        val file = File(path).canonicalFile
        if (!file.path.startsWith(context.filesDir.canonicalPath + File.separator)) throw FileNotFoundException()
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    }

    /** The stored file [uri] names, or null (not stored, not ours, or Rust not up yet). */
    private fun stored(uri: Uri): String? {
        val podist = context?.applicationContext as? PodistCore ?: return null
        // A cold start runs providers before the app has made Rust: nothing yet.
        if (!podist.ready) return null
        val (kind, idText) = uri.pathSegments.takeIf { it.size == 2 } ?: return null
        val id = idText.toLongOrNull() ?: return null
        return try {
            // A binder thread: a quick library read, never a fetch.
            runBlocking {
                when (kind) {
                    PODCAST_SEGMENT -> podist.core.storedPodcastArtwork(id)
                    EPISODE_SEGMENT -> podist.core.storedEpisodeArtwork(id)
                    else -> null
                }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Anything else is "not found": a browser shows its placeholder.
            null
        }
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
