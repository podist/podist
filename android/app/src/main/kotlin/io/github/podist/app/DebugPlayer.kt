// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.content.ComponentName
import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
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
import androidx.compose.runtime.DisposableEffect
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
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import io.github.podist.app.core.PlaybackState
import io.github.podist.app.playback.PlaybackService
import io.github.podist.app.playback.PlayerEvents
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import java.util.Locale
import java.util.concurrent.ExecutionException

/** Speeds the debug screen cycles through. */
private val SPEEDS = listOf(1.0f, 1.5f, 2.0f, 0.75f)

/**
 * M2 debug player: plays local audio files through the playback service (Media3 controller
 * → `RustPlayer` → Rust), to check the engine, AAudio and background playback on a device.
 * Files live in the app's external files dir (`adb push` works there) or are copied in with
 * the system picker. State comes straight from Rust. Replaced by the real UI in M4.
 */
@Composable
fun DebugPlayer(
    events: PlayerEvents,
    style: TextStyle,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val files = remember { mutableStateListOf<File>() }
    var lastError by remember { mutableStateOf<String?>(null) }
    // Stable item ids per file (list positions change as files are added).
    val ids = remember { mutableMapOf<String, ULong>() }
    var current by remember { mutableStateOf<File?>(null) }
    val pickedName = stringResource(R.string.debug_picked_name)
    val controller = rememberController(context)

    fun play(file: File) {
        val c = controller ?: return
        lastError = null
        current = file
        // Far above episode ids, which share Rust's item ids.
        val id = ids.getOrPut(file.absolutePath) { (1uL shl 40) + (ids.size + 1).toULong() }
        c.setMediaItem(
            MediaItem
                .Builder()
                .setMediaId(id.toString())
                .setRequestMetadata(
                    MediaItem.RequestMetadata
                        .Builder()
                        .setMediaUri(Uri.fromFile(file))
                        .build(),
                ).setMediaMetadata(MediaMetadata.Builder().setTitle(file.name).build())
                .build(),
        )
        c.prepare()
        c.play()
    }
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
                    val failure = withContext(Dispatchers.IO) { copyIn(context, uri, pickedName) }
                    if (failure != null) lastError = failure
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
        // The 8 h test's number (08): none expected.
        BasicText(
            stringResource(
                R.string.debug_underruns,
                s?.underruns?.toString() ?: unknown,
                s?.xruns?.toString() ?: unknown,
            ),
            style = style,
        )
        lastError?.let { BasicText(stringResource(R.string.debug_error, it), style = style) }

        Spacer(Modifier.height(16.dp))
        // Controls only once a file was chosen: before that there is nothing to play.
        val c = controller
        if (current != null && c != null) {
            Row {
                val playing = s?.state == PlaybackState.PLAYING || s?.state == PlaybackState.BUFFERING
                Control(stringResource(R.string.debug_back), button) { c.seekBack() }
                Control(
                    stringResource(if (playing) R.string.debug_pause else R.string.debug_play),
                    button,
                ) {
                    // After the end, Media3 seeks to the start first.
                    if (playing) c.pause() else c.play()
                }
                Control(stringResource(R.string.debug_forward), button) { c.seekForward() }
                Control(stringResource(R.string.debug_speed), button) {
                    val i = SPEEDS.indexOfFirst { it == s?.speed }
                    c.setPlaybackSpeed(SPEEDS[(i + 1) % SPEEDS.size])
                }
            }
        }

        Spacer(Modifier.height(16.dp))
        Row {
            Control(stringResource(R.string.debug_add_file), button) { picker.launch(arrayOf("audio/*")) }
            Control(stringResource(R.string.debug_refresh), button) { scope.launch { refresh() } }
        }
        if (files.isEmpty()) BasicText(stringResource(R.string.debug_no_files), style = style)
        files.forEach { file -> Control(file.name, button) { play(file) } }
    }
}

/** A controller connected to [PlaybackService]; null until connected (or if it fails). */
@Composable
fun rememberController(context: Context): MediaController? {
    var controller by remember { mutableStateOf<MediaController?>(null) }
    DisposableEffect(context) {
        val token = SessionToken(context, ComponentName(context, PlaybackService::class.java))
        val future = MediaController.Builder(context, token).buildAsync()
        var disposed = false
        future.addListener(
            {
                // Released before it connected: the future is cancelled; get() would throw.
                if (!disposed && !future.isCancelled) {
                    controller =
                        try {
                            future.get()
                        } catch (_: ExecutionException) {
                            null
                        }
                }
            },
            context.mainExecutor,
        )
        onDispose {
            disposed = true
            controller = null
            MediaController.releaseFuture(future)
        }
    }
    return controller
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
        ?.filter { it.isFile && !it.name.startsWith(".") }
        ?.sortedBy { it.name }
        .orEmpty()

/**
 * Copies a picked document into the external files dir under its display name (made unique,
 * so a file being played is never overwritten). Returns an error message, or null.
 */
private fun copyIn(
    context: Context,
    uri: Uri,
    fallbackName: String,
): String? {
    val dir = context.getExternalFilesDir(null) ?: return null
    val name =
        displayName(context, uri)
            ?.replace(Regex("[/:\\\\]"), "_")
            ?.ifBlank { null } ?: fallbackName
    val target = uniqueFile(dir, name)
    val temp = File(dir, ".${target.name}.part")
    return try {
        val input = context.contentResolver.openInputStream(uri) ?: throw IOException(uri.toString())
        input.use { inp -> temp.outputStream().use { inp.copyTo(it) } }
        if (!temp.renameTo(target)) throw IOException(target.name)
        null
    } catch (e: IOException) {
        temp.delete()
        e.message ?: e.toString()
    } catch (e: SecurityException) {
        temp.delete()
        e.message ?: e.toString()
    }
}

private fun displayName(
    context: Context,
    uri: Uri,
): String? =
    context.contentResolver
        .query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
        ?.use { c -> if (c.moveToFirst()) c.getString(0) else null }

/** `name`, or `name (2)`, `name (3)`… before the extension, whichever doesn't exist yet. */
private fun uniqueFile(
    dir: File,
    name: String,
): File {
    val base = name.substringBeforeLast('.')
    val ext = name.substringAfterLast('.', "").let { if (it.isEmpty()) "" else ".$it" }
    return generateSequence(1) { it + 1 }
        .map { n -> File(dir, if (n == 1) name else "$base ($n)$ext") }
        .first { !it.exists() }
}

private fun formatMs(ms: ULong?): String? {
    if (ms == null) return null
    val total = (ms / 1000uL).toLong()
    return String.format(Locale.ROOT, "%d:%02d", total / 60, total % 60)
}
