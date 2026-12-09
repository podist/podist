// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.PodcastSummary
import io.github.podist.app.core.version
import io.github.podist.app.playback.PlayerEvents

/** M0 check URL: the search API host the app will use (03). */
private const val HTTPS_CHECK_URL = "https://api.podcastindex.org/"

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val app = application as PodistApplication
        setContent { Root(app.core, app.events) }
    }
}

private sealed interface Screen {
    data object Library : Screen

    data class Podcast(
        val podcast: PodcastSummary,
    ) : Screen

    data object Debug : Screen
}

/** The app's screens until the pivot UI (06, M7): library, a podcast, the debug player. */
@Composable
private fun Root(
    core: App,
    events: PlayerEvents,
) {
    var screen by remember { mutableStateOf<Screen>(Screen.Library) }
    BackHandler(enabled = screen != Screen.Library) { screen = Screen.Library }
    val style = TextStyle(color = Color.White, fontSize = 19.sp)
    Column(
        Modifier
            .fillMaxSize()
            .background(Color.Black)
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(start = 20.dp, top = 20.dp, bottom = 20.dp),
    ) {
        when (val s = screen) {
            Screen.Library ->
                LibraryScreen(core, style, onOpen = { screen = Screen.Podcast(it) }, onDebug = { screen = Screen.Debug })
            is Screen.Podcast -> PodcastScreen(core, s.podcast, style)
            Screen.Debug -> DebugScreen(core, events, style)
        }
    }
}

private sealed interface HttpsCheck {
    data object Pending : HttpsCheck

    data class Ok(
        val status: UShort,
    ) : HttpsCheck

    data class Failed(
        val message: String,
    ) : HttpsCheck
}

/** The Rust version, whether TLS works on this device, and the M2 debug player. */
@Composable
private fun DebugScreen(
    core: App,
    events: PlayerEvents,
    style: TextStyle,
) {
    var check by remember { mutableStateOf<HttpsCheck>(HttpsCheck.Pending) }
    LaunchedEffect(Unit) {
        check =
            try {
                HttpsCheck.Ok(core.httpStatus(HTTPS_CHECK_URL))
            } catch (e: AppException) {
                HttpsCheck.Failed(e.message.orEmpty())
            }
    }
    Column {
        BasicText(stringResource(R.string.version_label, version()), style = style)
        val line =
            when (val c = check) {
                HttpsCheck.Pending -> stringResource(R.string.https_check_pending)
                is HttpsCheck.Ok -> stringResource(R.string.https_check_ok, c.status.toString())
                is HttpsCheck.Failed -> stringResource(R.string.https_check_failed, c.message)
            }
        BasicText(line, style = style)
        DebugPlayer(events, style)
    }
}
