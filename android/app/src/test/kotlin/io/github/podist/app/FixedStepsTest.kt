// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import io.github.podist.app.core.SkipSettings
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class FixedStepsTest {
    private fun skip(smart: Boolean) = SkipSettings(10_000u, 30_000u, smart, 120_000u, 600_000u, 300u)

    @Test
    fun the_skip_buttons_show_steps_only_for_a_fixed_single_tap() {
        assertEquals(10 to 30, fixedSteps(skip(false), false))
        // The item's podcast decides; before anything plays, the app's setting (D98).
        assertNull(fixedSteps(skip(false), true))
        assertEquals(10 to 30, fixedSteps(skip(true), false))
        assertNull(fixedSteps(skip(true), null))
        assertEquals(10 to 30, fixedSteps(skip(false), null))
        // Settings not read yet: no number rather than a wrong one.
        assertNull(fixedSteps(null, false))
    }
}
