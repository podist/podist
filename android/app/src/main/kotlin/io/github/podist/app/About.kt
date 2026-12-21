// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.provider.Settings
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.core.net.toUri
import io.github.podist.app.core.version
import io.github.podist.app.playback.PlayerEvents
import java.io.IOException
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Properties

private const val SOURCE_URL = "https://github.com/podist/podist"
private const val ISSUES_URL = "https://github.com/podist/podist/issues"
private const val PODCAST_INDEX_URL = "https://podcastindex.org"

/** Android Auto's package: its help shows only when it's installed (06). */
const val ANDROID_AUTO = "com.google.android.projection.gearhead"

/**
 * About (06): version, license, where the source is and issues go, credits; then
 * diagnostics: the build (D104) and the playback counts the 8 h run reads (08, D103).
 */
@Composable
fun AboutScreen(
    model: LibraryModel,
    events: PlayerEvents,
) {
    val context = LocalContext.current
    val state by events.playerState.collectAsState()
    Column(Modifier.padding(end = Space.margin)) {
        BasicText(stringResource(R.string.about_title), style = Type.title)
        Spacer(Modifier.height(Space.rowGap))
        SettingRow(stringResource(R.string.about_version), version())
        SettingRow(stringResource(R.string.about_license), stringResource(R.string.about_license_value))
        SettingRow(stringResource(R.string.about_source), SOURCE_URL) { open(context, SOURCE_URL) }
        SettingRow(stringResource(R.string.about_issue), ISSUES_URL) { open(context, ISSUES_URL) }
        SettingRow(stringResource(R.string.about_search), stringResource(R.string.about_search_value)) {
            open(context, PODCAST_INDEX_URL)
        }
        SettingRow(stringResource(R.string.about_licenses), stringResource(R.string.about_licenses_value)) {
            model.screen = Screen.Licenses
        }
        Spacer(Modifier.height(Space.sectionGap))
        SectionTitle(stringResource(R.string.about_diagnostics))
        val build = remember { buildInfo(context) }
        SettingRow(
            stringResource(R.string.about_build),
            build?.let {
                val commit = if (it.dirty) stringResource(R.string.about_build_dirty, it.commit) else it.commit
                stringResource(R.string.about_build_value, commit, BUILD_TIME.format(Instant.ofEpochSecond(it.time)))
            } ?: stringResource(R.string.about_build_unknown),
        )
        // Since the player started (08): engine underruns, AAudio xruns; none before it has.
        val unknown = stringResource(R.string.about_unknown)
        SettingRow(
            stringResource(R.string.about_playback),
            stringResource(
                R.string.about_underruns,
                state?.underruns?.toString() ?: unknown,
                state?.xruns?.toString() ?: unknown,
            ),
        )
    }
}

private class BuildInfo(
    val commit: String,
    val dirty: Boolean,
    val time: Long,
)

/** Built at, in the phone's time zone. */
private val BUILD_TIME =
    DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withZone(ZoneId.systemDefault())

/**
 * The build's commit, whether it had uncommitted changes, and when it was made (D104): the
 * asset Gradle writes. Null when it was built without git.
 */
private fun buildInfo(context: Context): BuildInfo? {
    val p = Properties()
    try {
        context.assets.open("build_info.properties").use { p.load(it) }
    } catch (_: IOException) {
        return null
    }
    val commit = p.getProperty("commit").orEmpty()
    val time = p.getProperty("time")?.toLongOrNull()
    if (commit.isEmpty() || time == null) return null
    return BuildInfo(commit, p.getProperty("dirty") == "true", time)
}

/** A web page in the user's browser; nothing if there's no browser. */
private fun open(
    context: Context,
    url: String,
) {
    try {
        context.startActivity(Intent(Intent.ACTION_VIEW, url.toUri()))
    } catch (_: ActivityNotFoundException) {
        // No browser: the address is on screen to copy by hand.
    }
}

/**
 * Settings › android auto (06): how to let Android Auto show an app that isn't from the
 * Play Store, and a button to its settings.
 */
@Composable
fun AndroidAutoScreen() {
    val context = LocalContext.current
    Column(Modifier.padding(end = Space.margin)) {
        BasicText(stringResource(R.string.auto_title), style = Type.title)
        Spacer(Modifier.height(Space.rowGap))
        BasicText(stringResource(R.string.auto_help), style = Type.body)
        Spacer(Modifier.height(Space.rowGap))
        Action(stringResource(R.string.auto_open)) { openAndroidAuto(context) }
    }
}

/** Android Auto's own screen if it has one to launch, else its app info (step 1's way). */
private fun openAndroidAuto(context: Context) {
    val launch = context.packageManager.getLaunchIntentForPackage(ANDROID_AUTO)
    val intent =
        launch ?: Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:$ANDROID_AUTO".toUri())
    try {
        context.startActivity(intent)
    } catch (_: ActivityNotFoundException) {
        // Uninstalled since the row was shown.
    }
}
