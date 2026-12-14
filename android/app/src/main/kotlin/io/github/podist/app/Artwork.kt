// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.core.graphics.scale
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

/** How long the reflection is, against the artwork's size along it. */
internal const val REFLECTION = 0.3f

/** How strong a reflection starts (it fades to nothing). */
private const val SIDE_ALPHA = 0.25f
private const val FLOOR_ALPHA = 0.3f

/** The gap between artwork standing on its floor and its reflection. */
private val FLOOR_GAP = 2.dp

/** Where [ReflectedArtwork]'s reflection goes. */
enum class Reflection {
    /** Beside its right edge (list rows, D66). */
    SIDE,

    /** Below, as if standing on a glossy floor (now playing, D69). */
    FLOOR,
}

/**
 * Artwork with depth: its edge mirrored and fading out, beside it or below it (D66, D69).
 * The artwork keeps its shape, fitted into [size] square.
 */
@Composable
fun ReflectedArtwork(
    bitmap: ImageBitmap?,
    size: Dp,
    reflection: Reflection = Reflection.SIDE,
) {
    // While loading or with none: its space, so the layout doesn't jump when it arrives.
    val image =
        bitmap ?: return Spacer(
            if (reflection ==
                Reflection.SIDE
            ) {
                Modifier.size(size * (1 + REFLECTION), size)
            } else {
                Modifier.size(size, size * (1 + REFLECTION))
            },
        )
    // Fitted, not cropped: a wide or tall original shows whole (R9).
    val wide = image.width >= image.height
    val w = if (wide) size else size * image.width / image.height
    val h = if (wide) size * image.height / image.width else size
    val art = @Composable { Image(image, null, Modifier.size(w, h), contentScale = ContentScale.FillBounds) }
    if (reflection == Reflection.SIDE) {
        Row {
            art()
            Canvas(Modifier.size(w * REFLECTION, h).graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }) {
                val artW = (this.size.width / REFLECTION).toInt()
                // Mirrored around the strip's left edge: the artwork's right edge comes first.
                withTransform({ scale(-1f, 1f, pivot = Offset.Zero) }) {
                    drawImage(image, dstOffset = IntOffset(-artW, 0), dstSize = IntSize(artW, this.size.height.toInt()))
                }
                drawRect(
                    Brush.horizontalGradient(listOf(Color.Black.copy(alpha = SIDE_ALPHA), Color.Transparent)),
                    blendMode = BlendMode.DstIn,
                )
            }
        }
    } else {
        Column {
            art()
            Spacer(Modifier.height(FLOOR_GAP))
            Canvas(Modifier.size(w, h * REFLECTION).graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }) {
                val artH = (this.size.height / REFLECTION).toInt()
                // Mirrored around the strip's top edge: the artwork's bottom edge comes first.
                withTransform({ scale(1f, -1f, pivot = Offset.Zero) }) {
                    drawImage(image, dstOffset = IntOffset(0, -artH), dstSize = IntSize(this.size.width.toInt(), artH))
                }
                drawRect(
                    Brush.verticalGradient(listOf(Color.Black.copy(alpha = FLOOR_ALPHA), Color.Transparent)),
                    blendMode = BlendMode.DstIn,
                )
            }
        }
    }
}

/**
 * [bitmap] blurred for a backdrop (D69): shrunk to a few pixels in two steps (each averaging
 * what it drops), then drawn large with bilinear filtering. Works on every API level, unlike
 * `Modifier.blur` (31+).
 */
@Composable
fun rememberBlurred(
    bitmap: ImageBitmap?,
    edge: Int = BLUR_EDGE,
): ImageBitmap? =
    remember(bitmap, edge) {
        bitmap?.asAndroidBitmap()?.let { b ->
            fun scaled(
                from: Bitmap,
                edge: Int,
            ): Bitmap {
                val w = if (from.width >= from.height) edge else (edge * from.width / from.height).coerceAtLeast(1)
                val h = if (from.width >= from.height) (edge * from.height / from.width).coerceAtLeast(1) else edge
                return from.scale(w, h)
            }
            scaled(scaled(b, BLUR_STEP), edge).asImageBitmap()
        }
    }

private const val BLUR_STEP = 64
private const val BLUR_EDGE = 10

/**
 * The blurred artwork behind a list row, glowing out to the right and fading (D69: the
 * player's backdrop, turned sideways).
 */
@Composable
fun SideGlow(
    bitmap: ImageBitmap?,
    modifier: Modifier,
) {
    // Fewer pixels than the backdrop: stretched across a wide row, more would streak.
    val blurred = rememberBlurred(bitmap, GLOW_EDGE) ?: return
    Image(
        blurred,
        null,
        modifier
            .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
            .drawWithContent {
                drawContent()
                drawRect(
                    Brush.horizontalGradient(
                        listOf(Color.Black.copy(alpha = GLOW_ALPHA), Color.Transparent),
                        endX = size.width * GLOW_REACH,
                    ),
                    blendMode = BlendMode.DstIn,
                )
            },
        contentScale = ContentScale.Crop,
        filterQuality = FilterQuality.Low,
    )
}

private const val GLOW_ALPHA = 0.35f
private const val GLOW_REACH = 0.75f
private const val GLOW_EDGE = 4

/**
 * Now playing's backdrop (D69): the artwork blurred across the whole screen, darkened, and
 * darker still toward the controls so text stays readable.
 */
@Composable
fun BlurredBackdrop(
    bitmap: ImageBitmap?,
    modifier: Modifier,
) {
    val blurred = rememberBlurred(bitmap) ?: return
    Box(modifier) {
        Image(blurred, null, Modifier.matchParentSize(), contentScale = ContentScale.Crop, filterQuality = FilterQuality.Low)
        Canvas(Modifier.matchParentSize()) {
            drawRect(Color.Black.copy(alpha = BACKDROP_DIM))
            drawRect(Brush.verticalGradient(listOf(Color.Transparent, Color.Black), startY = size.height * 0.45f))
        }
    }
}

private const val BACKDROP_DIM = 0.55f
