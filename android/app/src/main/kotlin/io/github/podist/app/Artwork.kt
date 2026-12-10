// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.runtime.Composable
import androidx.compose.runtime.produceState
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import io.github.podist.app.core.AppException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Artwork from Rust's store (03): [path] fetches (and on first use downloads) the file, which
 * is decoded off the main thread at no less than [minPx] on its long edge. Null while
 * loading, or when there's none.
 */
@Composable
fun rememberArtwork(
    key: Any?,
    minPx: Int,
    path: suspend () -> String?,
): ImageBitmap? =
    produceState<ImageBitmap?>(null, key, minPx) {
        value =
            withContext(Dispatchers.IO) {
                val file =
                    try {
                        path()
                    } catch (e: AppException) {
                        null
                    }
                file?.let { decode(it, minPx) }
            }
    }.value

/**
 * Decodes [path], halving its size while it stays at least [minPx] on its long edge: a
 * 3000 px original shown 1080 px wide needn't fill memory at full size.
 */
private fun decode(
    path: String,
    minPx: Int,
): ImageBitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    val edge = maxOf(bounds.outWidth, bounds.outHeight)
    if (edge <= 0) return null
    // Before layout a size can be 0: never sample below 1 px, and stop well short of overflow.
    val floor = minPx.coerceAtLeast(1)
    var sample = 1
    while (sample < MAX_SAMPLE && edge / (sample * 2) >= floor) sample *= 2
    val options = BitmapFactory.Options().apply { inSampleSize = sample }
    return BitmapFactory.decodeFile(path, options)?.asImageBitmap()
}

private const val MAX_SAMPLE = 64

/** Square-cornered artwork (06); nothing while there's none. */
@Composable
fun Artwork(
    bitmap: ImageBitmap?,
    modifier: Modifier,
    scale: ContentScale = ContentScale.Crop,
) {
    if (bitmap != null) Image(bitmap, contentDescription = null, modifier = modifier, contentScale = scale)
}
