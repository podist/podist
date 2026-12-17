// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import androidx.media3.session.CommandButton
import io.github.podist.app.core.SkipSettings
import org.junit.Assert.assertEquals
import org.junit.Test

class ButtonStateTest {
    private fun skip(smart: Boolean) = SkipSettings(10_000u, 30_000u, smart, 120_000u, 600_000u, 300u)

    @Test
    fun the_skip_buttons_show_a_step_only_when_a_single_tap_is_fixed() {
        // Fixed steps: their numbers (10).
        val fixed = ButtonState(skip(false), false, 1.0f)
        assertEquals(CommandButton.ICON_SKIP_BACK_10, fixed.backIcon())
        assertEquals(CommandButton.ICON_SKIP_FORWARD_30, fixed.forwardIcon())
        // A smart single tap has no fixed step: no number (D98).
        val smart = ButtonState(skip(false), true, 1.0f)
        assertEquals(CommandButton.ICON_SKIP_BACK, smart.backIcon())
        assertEquals(CommandButton.ICON_SKIP_FORWARD, smart.forwardIcon())
        // The item's podcast decides over the app's setting; before anything plays, the app's.
        assertEquals(CommandButton.ICON_SKIP_BACK_10, ButtonState(skip(true), false, null).backIcon())
        assertEquals(CommandButton.ICON_SKIP_BACK, ButtonState(skip(true), null, null).backIcon())
        // Settings not read yet: the default steps.
        assertEquals(CommandButton.ICON_SKIP_BACK_15, ButtonState(null, null, null).backIcon())
    }

    @Test
    fun the_speed_button_shows_its_number_when_there_is_one() {
        assertEquals(CommandButton.ICON_PLAYBACK_SPEED_1_2, speedIcon(1.2f))
        assertEquals(CommandButton.ICON_PLAYBACK_SPEED_0_8, speedIcon(0.8f))
        assertEquals(CommandButton.ICON_PLAYBACK_SPEED_2_0, speedIcon(2.0f))
        assertEquals("float noise", CommandButton.ICON_PLAYBACK_SPEED_1_5, speedIcon(1.5004f))
        // One with no numbered icon (set in the app), or none known: the plain icon.
        assertEquals(CommandButton.ICON_PLAYBACK_SPEED, speedIcon(1.3f))
        assertEquals(CommandButton.ICON_PLAYBACK_SPEED, speedIcon(null))
    }
}
