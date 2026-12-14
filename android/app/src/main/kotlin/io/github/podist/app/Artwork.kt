// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.graphics.BitmapFactory
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.produceState
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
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

/** How wide the reflection beside [ReflectedArtwork] is, against the artwork's size. */
internal const val REFLECTION = 0.3f

/** How strong the reflection starts (it fades to nothing). */
private const val REFLECTION_ALPHA = 0.25f

/**
 * Artwork with a little depth (D66, the user 2026-12-14): beside its right edge, that edge
 * mirrored, fading out. Nothing while there's no artwork.
 */
@Composable
fun ReflectedArtwork(
    bitmap: ImageBitmap?,
    size: Dp,
) {
    Row {
        Box(Modifier.size(size)) { Artwork(bitmap, Modifier.size(size)) }
        val image = bitmap ?: return@Row
        Canvas(
            Modifier
                .size(size * REFLECTION, size)
                .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen },
        ) {
            val edge = this.size.height.toInt()
            // Mirrored around the strip's left edge: the artwork's right edge comes first.
            withTransform({ scale(-1f, 1f, pivot = Offset.Zero) }) {
                drawImage(image, dstOffset = IntOffset(-edge, 0), dstSize = IntSize(edge, edge))
            }
            drawRect(
                Brush.horizontalGradient(listOf(Color.Black.copy(alpha = REFLECTION_ALPHA), Color.Transparent)),
                blendMode = BlendMode.DstIn,
            )
        }
    }
}
