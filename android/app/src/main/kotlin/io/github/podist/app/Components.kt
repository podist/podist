// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.unit.dp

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

/**
 * A text field as a line (D66): no box, a 2 dp line under the text, grey while idle and
 * the accent color while typing.
 */
@Composable
fun LineField(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    keyboardActions: KeyboardActions = KeyboardActions.Default,
) {
    var focused by remember { mutableStateOf(false) }
    val line = if (focused) accent else Palette.secondary
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        singleLine = true,
        textStyle = Type.listTitle,
        cursorBrush = SolidColor(accent),
        keyboardOptions = keyboardOptions,
        keyboardActions = keyboardActions,
        modifier =
            modifier
                .fillMaxWidth()
                .onFocusChanged { focused = it.isFocused }
                .drawBehind {
                    val w = LINE.toPx()
                    drawRect(line, topLeft = Offset(0f, size.height - w), size = Size(size.width, w))
                }.padding(vertical = 10.dp),
    )
}

private val LINE = 2.dp

/**
 * Windows Phone's list picker (D67): a full-screen list of a setting's choices under its
 * name, the current one in the accent color. One tap picks and closes; back closes.
 */
@Composable
fun ListPicker(
    title: String,
    options: List<String>,
    selected: Int,
    pick: (Int) -> Unit,
    dismiss: () -> Unit,
) {
    BackHandler(onBack = dismiss)
    val color = accent
    LazyColumn(
        Modifier
            .fillMaxSize()
            .background(Palette.background)
            // Takes every touch: nothing reaches the screen underneath.
            .pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } },
        contentPadding = PaddingValues(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 20.dp),
    ) {
        item(key = "title") { BasicText(title, style = Type.title, modifier = Modifier.padding(bottom = Space.rowGap)) }
        itemsIndexed(options) { i, option ->
            Box(
                Modifier
                    .fillMaxWidth()
                    .heightIn(min = Space.actionRow)
                    .tiltPressable { pick(i) },
                contentAlignment = Alignment.CenterStart,
            ) { BasicText(option, style = Type.action.copy(color = if (i == selected) color else Palette.primary)) }
        }
    }
}
