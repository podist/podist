// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.media3.session.CommandButton
import io.github.podist.app.core.SkipSettings
import kotlin.math.abs

/** The default steps (10), for the buttons before the settings are read. */
private const val DEFAULT_BACK_MS = 15_000uL
private const val DEFAULT_FORWARD_MS = 30_000uL

/**
 * What the session's buttons show (D97, D98): the skip steps set, whether a single tap goes to
 * a silence for the item heard (its podcast's setting; the app's before anything plays), and
 * the speed. A smart single tap has no fixed step, so its buttons show no number.
 */
internal data class ButtonState(
    val skip: SkipSettings?,
    val smartSingleTap: Boolean?,
    val speed: Float?,
) {
    private val smart get() = smartSingleTap ?: skip?.smartSingleTap ?: false

    fun backIcon(): Int = if (smart) CommandButton.ICON_SKIP_BACK else backIcon(skip?.backMs ?: DEFAULT_BACK_MS)

    fun forwardIcon(): Int = if (smart) CommandButton.ICON_SKIP_FORWARD else forwardIcon(skip?.forwardMs ?: DEFAULT_FORWARD_MS)
}

/** The speed button's icon: its number when Media3 has one (D97), else the plain speed icon. */
internal fun speedIcon(speed: Float?): Int =
    SPEED_ICONS.entries.firstOrNull { speed != null && abs(it.key - speed) < 0.001f }?.value
        ?: CommandButton.ICON_PLAYBACK_SPEED

private val SPEED_ICONS =
    mapOf(
        0.5f to CommandButton.ICON_PLAYBACK_SPEED_0_5,
        0.8f to CommandButton.ICON_PLAYBACK_SPEED_0_8,
        1.0f to CommandButton.ICON_PLAYBACK_SPEED_1_0,
        1.2f to CommandButton.ICON_PLAYBACK_SPEED_1_2,
        1.5f to CommandButton.ICON_PLAYBACK_SPEED_1_5,
        1.8f to CommandButton.ICON_PLAYBACK_SPEED_1_8,
        2.0f to CommandButton.ICON_PLAYBACK_SPEED_2_0,
    )

/** The notification's back icon for a step: with its seconds where Media3 has one. */
private fun backIcon(ms: ULong): Int =
    when (ms) {
        5_000uL -> CommandButton.ICON_SKIP_BACK_5
        10_000uL -> CommandButton.ICON_SKIP_BACK_10
        15_000uL -> CommandButton.ICON_SKIP_BACK_15
        30_000uL -> CommandButton.ICON_SKIP_BACK_30
        else -> CommandButton.ICON_SKIP_BACK
    }

private fun forwardIcon(ms: ULong): Int =
    when (ms) {
        5_000uL -> CommandButton.ICON_SKIP_FORWARD_5
        10_000uL -> CommandButton.ICON_SKIP_FORWARD_10
        15_000uL -> CommandButton.ICON_SKIP_FORWARD_15
        30_000uL -> CommandButton.ICON_SKIP_FORWARD_30
        else -> CommandButton.ICON_SKIP_FORWARD
    }
