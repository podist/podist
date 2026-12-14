// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.os.SystemClock
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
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
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import java.text.NumberFormat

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
    // It rises in and fades up (D72), like a screen going deeper.
    val still = animationsOff()
    val shown = remember { Animatable(if (still) 1f else 0f) }
    LaunchedEffect(Unit) { shown.animateTo(1f, tween(PICKER_MS)) }
    // The touch blocker stays put while the list rises, so nothing leaks through above it.
    Box(Modifier.fillMaxSize().pointerInput(Unit) { awaitPointerEventScope { while (true) awaitPointerEvent() } })
    LazyColumn(
        Modifier
            .fillMaxSize()
            .graphicsLayer {
                alpha = shown.value
                translationY = (1 - shown.value) * PICKER_RISE.toPx()
            }.background(Palette.background)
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

private const val PICKER_MS = 180
private val PICKER_RISE = 48.dp

/** The speeds the speed pickers offer (D68, the user's pick: the common ones, 0.8–2.5x). */
val SPEED_CHOICES = listOf(0.8f, 0.9f, 1.0f, 1.1f, 1.2f, 1.3f, 1.4f, 1.5f, 1.6f, 1.7f, 1.8f, 2.0f, 2.2f, 2.5f)

/** [speed] as "1.4x", or "1.25x" for the notification's quarter steps, in the locale's digits. */
@Composable
fun speedText(speed: Float): String {
    val locale = LocalConfiguration.current.locales[0]
    val format =
        remember(locale) {
            NumberFormat.getInstance(locale).apply {
                minimumFractionDigits = 1
                maximumFractionDigits = 2
            }
        }
    return stringResource(R.string.value_speed, format.format(speed.toDouble()))
}

/** Where [speed] is in [SPEED_CHOICES]; -1 for one between them (nothing highlighted). */
fun speedIndex(speed: Float): Int = SPEED_CHOICES.indexOfFirst { kotlin.math.abs(it - speed) < SPEED_MATCH }

private const val SPEED_MATCH = 0.01f

/**
 * A failure as a toast (D72, the user: errors as toasts, no refresh summary): shown once
 * when [failure] arrives, then [shown] clears it.
 */
@Composable
fun FailureToast(
    failure: Notice.Failed?,
    shown: () -> Unit,
) {
    // The same failure again soon after (reloads failing the same way) isn't toasted again;
    // later (a retry), it is.
    var last by remember { mutableStateOf<Notice.Failed?>(null) }
    var lastAt by remember { mutableLongStateOf(0L) }
    val f = failure ?: return
    val text = failureText(f.failure, f.detail)
    val context = LocalContext.current
    LaunchedEffect(f) {
        val now = SystemClock.elapsedRealtime()
        if (f != last || now - lastAt > REPEAT_TOAST_MS) {
            Toast.makeText(context, text, Toast.LENGTH_LONG).show()
            last = f
            lastAt = now
        }
        shown()
    }
}

private const val REPEAT_TOAST_MS = 10_000L
