// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier

/**
 * An action, the one size everywhere (D64, the user 2026-12-14: "the sizing of that button
 * should be fixed globally"): 32 sp light, white, at least 64 dp tall, tilting when pressed.
 * [fill]: the row's whole width (a list of actions), or only the label's (beside a title).
 */
@Composable
fun Action(
    label: String,
    modifier: Modifier = Modifier,
    fill: Boolean = true,
    onClick: () -> Unit,
) {
    Box(
        modifier
            .then(if (fill) Modifier.fillMaxWidth() else Modifier.padding(start = Space.rowGap))
            .heightIn(min = Space.actionRow)
            .tiltPressable(onClick = onClick),
        contentAlignment = Alignment.CenterStart,
    ) { BasicText(label, style = Type.action) }
}
