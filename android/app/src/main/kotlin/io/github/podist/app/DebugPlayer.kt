// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.content.Context
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.podist.app.core.App
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.core.SkipDirection
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.Locale

/** Speeds the debug screen cycles through. */
private val SPEEDS = listOf(1.0f, 1.5f, 2.0f, 0.75f)

/**
 * M2 debug player: plays local audio files straight through Rust, to check the engine and
 * AAudio on a device. Files live in the app's external files dir (`adb push` works there) or
 * are copied in with the system picker. Replaced by the real UI in M4.
 */
@Composable
fun DebugPlayer(
    core: App,
    events: PlayerEvents,
    style: TextStyle,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val files = remember { mutableStateListOf<File>() }
    var lastError by remember { mutableStateOf<String?>(null) }
    val state by events.playerState.collectAsState()

    suspend fun refresh() {
        val found = withContext(Dispatchers.IO) { listAudio(context) }
        files.clear()
        files.addAll(found)
    }
    LaunchedEffect(Unit) { refresh() }
    LaunchedEffect(Unit) { events.playbackErrors.collect { lastError = it.message } }

    val picker =
        rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) {
                scope.launch {
                    withContext(Dispatchers.IO) { copyIn(context, uri) }
                    refresh()
                }
            }
        }

    val button = style.copy(color = Color(0xFF33B5E5))
    Column(Modifier.padding(top = 24.dp)) {
        val s = state
        val stateText =
            when (s?.state) {
                null, PlaybackState.IDLE -> stringResource(R.string.debug_state_idle)
                PlaybackState.PLAYING -> stringResource(R.string.debug_state_playing)
                PlaybackState.PAUSED -> stringResource(R.string.debug_state_paused)
                PlaybackState.BUFFERING -> stringResource(R.string.debug_state_buffering)
                PlaybackState.ENDED -> stringResource(R.string.debug_state_ended)
            }
        BasicText(stateText, style = style)
        val unknown = stringResource(R.string.debug_unknown)
        BasicText(
            stringResource(
                R.string.debug_position,
                formatMs(s?.positionMs) ?: unknown,
                formatMs(s?.durationMs) ?: unknown,
                s?.speed ?: 1.0f,
            ),
            style = style,
        )
        BasicText(
            stringResource(R.string.debug_session, s?.audioSessionId?.toString() ?: unknown),
            style = style,
        )
        lastError?.let { BasicText(stringResource(R.string.debug_error, it), style = style) }

        Spacer(Modifier.height(16.dp))
        Row {
            val playing = s?.state == PlaybackState.PLAYING || s?.state == PlaybackState.BUFFERING
            Control(stringResource(R.string.debug_back), button) { core.skipInput(SkipDirection.BACK) }
            Control(
                stringResource(if (playing) R.string.debug_pause else R.string.debug_play),
                button,
            ) { if (playing) core.pause() else core.play() }
            Control(stringResource(R.string.debug_forward), button) {
                core.skipInput(SkipDirection.FORWARD)
            }
            Control(stringResource(R.string.debug_speed), button) {
                val i = SPEEDS.indexOfFirst { it == s?.speed }
                core.setSpeed(SPEEDS[(i + 1) % SPEEDS.size])
            }
        }

        Spacer(Modifier.height(16.dp))
        Control(stringResource(R.string.debug_add_file), button) { picker.launch(arrayOf("audio/*")) }
        if (files.isEmpty()) BasicText(stringResource(R.string.debug_no_files), style = style)
        files.forEachIndexed { i, file ->
            Control(file.name, button) {
                lastError = null
                core.playFile(file.absolutePath, (i + 1).toULong(), 0uL)
            }
        }
    }
}

@Composable
private fun Control(
    label: String,
    style: TextStyle,
    onClick: () -> Unit,
) {
    BasicText(
        label,
        style = style.copy(fontSize = 22.sp),
        modifier = Modifier.clickable(onClick = onClick).padding(end = 24.dp, top = 8.dp, bottom = 8.dp),
    )
}

private fun listAudio(context: Context): List<File> =
    context
        .getExternalFilesDir(null)
        ?.listFiles()
        ?.filter { it.isFile }
        ?.sortedBy { it.name }
        .orEmpty()

/** Copies a picked document into the external files dir, under its display name. */
private fun copyIn(
    context: Context,
    uri: Uri,
) {
    val dir = context.getExternalFilesDir(null) ?: return
    val name = uri.lastPathSegment?.substringAfterLast('/')?.ifBlank { null } ?: "picked"
    context.contentResolver.openInputStream(uri)?.use { input ->
        File(dir, name).outputStream().use { input.copyTo(it) }
    }
}

private fun formatMs(ms: ULong?): String? {
    if (ms == null) return null
    val total = (ms / 1000uL).toLong()
    return String.format(Locale.ROOT, "%d:%02d", total / 60, total % 60)
}
