// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.annotation.StringRes
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineHeightStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** 06's colors. The accent is separate: the user picks it ([Accent]). */
object Palette {
    /** True black (OLED). */
    val background = Color(0xFF000000)
    val primary = Color(0xFFFFFFFF)
    val secondary = Color(0xFF8A8A8A)

    /** The progress line's track (now playing's ghost title is white at low alpha over its backdrop, D69). */
    val ghost = Color(0xFF2C2C2C)
}

/**
 * The accent colors to choose from (06), magenta by default (D62). Only for progress, the
 * active speed, selection, focus and skip feedback; one on screen at a time.
 */
enum class Accent(
    val color: Color,
    @StringRes val label: Int,
) {
    MAGENTA(Color(0xFFE8559A), R.string.accent_magenta),
    ORANGE(Color(0xFFF09609), R.string.accent_orange),
    BLUE(Color(0xFF1BA1E2), R.string.accent_blue),
    GREEN(Color(0xFF339933), R.string.accent_green),
    LIME(Color(0xFF8CBF26), R.string.accent_lime),
    RED(Color(0xFFE51400), R.string.accent_red),
}

/** Selawik (06, D62): Light for the large sizes only, Regular for everything else. */
val Selawik =
    FontFamily(
        Font(R.font.selawik_light, FontWeight.Light),
        Font(R.font.selawik_regular, FontWeight.Normal),
    )

/** 06's type scale. Sizes are `sp`: they follow the system font size. */
object Type {
    private val base = TextStyle(fontFamily = Selawik, color = Palette.primary)

    /** Pivot header: lowercase, bleeds off the right edge. */
    val display = base.copy(fontSize = 56.sp, fontWeight = FontWeight.Light)

    /** Actions: search, refresh, settings (D64, Windows Phone's "extra large"). */
    val action =
        base.copy(
            fontSize = 32.sp,
            fontWeight = FontWeight.Light,
            // The glyphs centered in their line, not riding low on Selawik's tall line box:
            // an action lines up with what's beside it (D66).
            lineHeight = 36.sp,
            lineHeightStyle = LineHeightStyle(LineHeightStyle.Alignment.Center, LineHeightStyle.Trim.Both),
        )

    /** Podcast names in lists (D64). */
    val listTitle = base.copy(fontSize = 24.sp, fontWeight = FontWeight.Normal)

    /** Screen titles, the now-playing episode title. */
    val title = base.copy(fontSize = 28.sp, fontWeight = FontWeight.Light)

    /** Row titles. */
    val item = base.copy(fontSize = 19.sp, fontWeight = FontWeight.Normal)

    /** Descriptions. */
    val body = base.copy(fontSize = 15.sp, fontWeight = FontWeight.Normal)

    /** Secondary lines, timestamps. */
    val meta = base.copy(fontSize = 12.sp, fontWeight = FontWeight.Normal, color = Palette.secondary)
}

/** 06's spacing. */
object Space {
    /** The left margin, everywhere. */
    val margin = 20.dp

    /** Between rows. */
    val rowGap = 14.dp

    /** Artwork in rows: square, no rounded corners. */
    val rowArt = 44.dp

    /** The smallest touch target. */
    val touch = 48.dp

    /** An action's row (D64). */
    val actionRow = 64.dp

    /** Your podcasts' artwork on the library, and the space between them (D66, D69). */
    val podcastArt = 56.dp
    val podcastGap = 16.dp

    /** Between a list and the actions after it (D66). */
    val sectionGap = 40.dp
}

private val LocalAccent = staticCompositionLocalOf { Accent.MAGENTA }

/** The accent color in use. */
val accent: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalAccent.current.color

/** Provides [accent] to everything inside. */
@Composable
fun PodistTheme(
    accent: Accent = Accent.MAGENTA,
    content: @Composable () -> Unit,
) {
    CompositionLocalProvider(LocalAccent provides accent, content = content)
}
