// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.audiofx.AudioEffect
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.DownloadSettings
import io.github.podist.app.core.NewListSettings
import io.github.podist.app.core.SkipSettings
import io.github.podist.app.playback.PlayerEvents
import io.github.podist.app.work.DownloadWorker
import io.github.podist.app.work.canNotifyNewEpisodes
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.text.NumberFormat

/** Fixed skip steps' choices, in seconds (10). */
private val STEPS = listOf(5uL, 10uL, 15uL, 20uL, 30uL, 45uL, 60uL)

/** How far a smart single tap may jump, in seconds (10: 60 s to start). */
private val SINGLE_REACH = listOf(15uL, 30uL, 45uL, 60uL, 90uL, 120uL)

/** How far a double tap may jump, in seconds (10: 2 min to start). */
private val DOUBLE_REACH = listOf(30uL, 60uL, 90uL, 120uL, 180uL, 300uL)

/** The shortest silence skips use, in ms (10: 600 ms to start; Rust keeps from 300 ms). */
private val MIN_SILENCE = listOf(300uL, 400uL, 500uL, 600uL, 800uL, 1000uL, 1500uL)

/** The `new` list's choices (D83): how many episodes, and how many days count as new. */
private val NEW_COUNTS = listOf(10u, 20u, 30u, 50u, 100u)
private const val MONTH_DAYS = 30u
private val NEW_DAYS = listOf(1u, 3u, 7u, 14u, MONTH_DAYS)

/** Storage caps (D84): 500 MB to 10 GB, or no limit (2 GB by default, 04). */
private const val MB = 1uL shl 20
private const val GB = 1uL shl 30
private val CAPS = listOf(500uL * MB, 1uL * GB, 2uL * GB, 5uL * GB, 10uL * GB, ULong.MAX_VALUE)

/** Episodes a podcast keeps downloaded (D84): 1 to 5 (2 by default, 04). */
val KEEPS = listOf(1u, 2u, 3u, 4u, 5u)

/** A setting's list picker while it's open. */
class Picking(
    val title: String,
    val options: List<String>,
    val selected: Int,
    val pick: (Int) -> Unit,
)

/**
 * Settings (06), in sections: look (accent), sound (equalizer), new (the `new` list, D83),
 * downloads (D84), notifications (D85),
 * skip (smart skip, 10),
 * podcasts (OPML), more (android auto, about). Each row shows its value; a tap opens a list
 * picker, turns it on or off, or opens its screen. A change applies at once.
 */
@Composable
fun SettingsScreen(
    core: App,
    model: LibraryModel,
    events: PlayerEvents,
    changed: (SkipSettings) -> Unit,
) {
    var skip by remember { mutableStateOf<SkipSettings?>(null) }
    // Writes one at a time, in the order picked.
    val skipWrites = remember { Mutex() }
    var picking by remember { mutableStateOf<Picking?>(null) }
    var error by remember { mutableStateOf<Notice.Failed?>(null) }
    val scope = rememberCoroutineScope()
    // A picker belongs to this screen (see the podcast screen's).
    LaunchedEffect(model.screen) { if (model.screen != Screen.Settings) picking = null }
    LaunchedEffect(Unit) {
        try {
            skip = core.skipSettings()
        } catch (e: AppException) {
            error = Notice.Failed(e.failure(), e.message.orEmpty())
        }
    }

    fun change(new: SkipSettings) {
        val before = skip
        skip = new
        scope.launch {
            skipWrites.withLock {
                try {
                    core.setSkipSettings(new)
                    changed(new)
                } catch (e: AppException) {
                    if (skip == new) skip = before
                    error = Notice.Failed(e.failure(), e.message.orEmpty())
                }
            }
        }
    }
    Box(Modifier.fillMaxSize()) {
        Column(
            Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .padding(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 20.dp),
        ) {
            BasicText(stringResource(R.string.settings_title), style = Type.title)
            Spacer(Modifier.height(Space.rowGap))
            LookSection(model) { picking = it }
            SoundSection(events)
            NewSection(core, model, { error = it }) { picking = it }
            DownloadsSection(core, { error = it }, { model.screen = Screen.DownloadStatus }) { picking = it }
            NotificationsSection(core) { error = it }
            Spacer(Modifier.height(Space.sectionGap))
            skip?.let { s -> SkipSection(s, ::change) { picking = it } }
            Spacer(Modifier.height(Space.sectionGap))
            OpmlSection(model)
            Spacer(Modifier.height(Space.sectionGap))
            MoreSection(model)
        }
        FailureToast(error) { error = null }
        FailureToast(model.opmlFailure) { model.opmlFailure = null }
        picking?.let { p ->
            ListPicker(p.title, p.options, p.selected, pick = {
                p.pick(it)
                picking = null
            }) { picking = null }
        }
    }
}

@Composable
private fun SkipSection(
    s: SkipSettings,
    change: (SkipSettings) -> Unit,
    open: (Picking) -> Unit,
) {
    /** A row whose value is one of [choices] (seconds or ms), shown by [text]. */
    @Composable
    fun Choice(
        title: String,
        value: ULong,
        choices: List<ULong>,
        text: @Composable (ULong) -> String,
        set: (ULong) -> SkipSettings,
    ) {
        val names = choices.map { text(it) }
        SettingRow(title, text(value)) {
            open(Picking(title, names, choices.indexOf(value)) { i -> change(set(choices[i])) })
        }
    }
    val seconds: @Composable (ULong) -> String = { secondsText((it / 1000uL).toUInt()) }
    val ms = { list: List<ULong> -> list.map { it * 1000uL } }
    Column {
        BasicText(stringResource(R.string.settings_skip), style = Type.item.copy(color = accent))
        Choice(stringResource(R.string.setting_back_step), s.backMs, ms(STEPS), seconds) { s.copy(backMs = it) }
        Choice(stringResource(R.string.setting_forward_step), s.forwardMs, ms(STEPS), seconds) {
            s.copy(forwardMs = it)
        }
        SettingRow(stringResource(R.string.setting_smart_single), onOff(s.smartSingleTap)) {
            change(s.copy(smartSingleTap = !s.smartSingleTap))
        }
        Choice(stringResource(R.string.setting_single_reach), s.singleMaxMs, ms(SINGLE_REACH), seconds) {
            s.copy(singleMaxMs = it)
        }
        Choice(stringResource(R.string.setting_double_reach), s.doubleMaxMs, ms(DOUBLE_REACH), seconds) {
            s.copy(doubleMaxMs = it)
        }
        Choice(stringResource(R.string.setting_min_silence), s.minSilenceMs, MIN_SILENCE, { tenthsText(it) }) {
            s.copy(minSilenceMs = it)
        }
        Spacer(Modifier.height(Space.rowGap))
        BasicText(stringResource(R.string.settings_skip_help), style = Type.body.copy(color = Palette.secondary))
    }
}

@Composable
internal fun SectionTitle(text: String) {
    BasicText(text, style = Type.item.copy(color = accent))
}

/** The accent color (06): one of the six, magenta by default. */
@Composable
private fun LookSection(
    model: LibraryModel,
    open: (Picking) -> Unit,
) {
    val title = stringResource(R.string.setting_accent)
    val names = Accent.entries.map { stringResource(it.label) }
    SectionTitle(stringResource(R.string.settings_look))
    SettingRow(title, names[model.accent.ordinal]) {
        open(Picking(title, names, model.accent.ordinal) { model.chooseAccent(Accent.entries[it]) })
    }
}

/**
 * The system's equalizer for podist's audio session (R3, 05). Hidden when no equalizer
 * app is there, and until audio has played (there's no session to attach it to).
 */
@Composable
private fun SoundSection(events: PlayerEvents) {
    val context = LocalContext.current
    val sessions = remember(events) { events.playerState.map { it?.audioSessionId }.distinctUntilChanged() }
    val session by sessions.collectAsState(null)
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) {}
    val hasPanel =
        remember {
            Intent(AudioEffect.ACTION_DISPLAY_AUDIO_EFFECT_CONTROL_PANEL).resolveActivity(context.packageManager) != null
        }
    val id = session
    if (!hasPanel || id == null) return
    val panel =
        Intent(AudioEffect.ACTION_DISPLAY_AUDIO_EFFECT_CONTROL_PANEL)
            .putExtra(AudioEffect.EXTRA_PACKAGE_NAME, context.packageName)
            .putExtra(AudioEffect.EXTRA_CONTENT_TYPE, AudioEffect.CONTENT_TYPE_VOICE)
            .putExtra(AudioEffect.EXTRA_AUDIO_SESSION, id)
    Spacer(Modifier.height(Space.sectionGap))
    SectionTitle(stringResource(R.string.settings_sound))
    SettingRow(stringResource(R.string.setting_equalizer), stringResource(R.string.setting_equalizer_value)) {
        try {
            launcher.launch(panel)
        } catch (_: ActivityNotFoundException) {
            // Gone since the row was shown.
        }
    }
}

/** The `new` list (D83): how many it shows, and how recent counts as new. */
@Composable
private fun NewSection(
    core: App,
    model: LibraryModel,
    failed: (Notice.Failed) -> Unit,
    open: (Picking) -> Unit,
) {
    var settings by remember { mutableStateOf<NewListSettings?>(null) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(Unit) {
        try {
            settings = core.newListSettings()
        } catch (e: AppException) {
            failed(Notice.Failed(e.failure(), e.message.orEmpty()))
        }
    }
    val writes = remember { Mutex() }
    val s = settings ?: return

    fun change(new: NewListSettings) {
        settings = new
        scope.launch {
            // One at a time, in the order picked: the last pick is what's stored.
            writes.withLock {
                try {
                    core.setNewListSettings(new)
                    // The page and the podcasts' "N new" follow.
                    model.reload()
                } catch (e: AppException) {
                    if (settings == new) settings = s
                    failed(Notice.Failed(e.failure(), e.message.orEmpty()))
                }
            }
        }
    }
    val countTitle = stringResource(R.string.setting_new_count)
    val countNames = NEW_COUNTS.map { pluralStringResource(R.plurals.value_episodes, it.toInt(), it.toInt()) }
    val daysTitle = stringResource(R.string.setting_new_days)
    val daysNames = NEW_DAYS.map { daysText(it) }
    Spacer(Modifier.height(Space.sectionGap))
    SectionTitle(stringResource(R.string.settings_new))
    SettingRow(countTitle, pluralStringResource(R.plurals.value_episodes, s.count.toInt(), s.count.toInt())) {
        open(Picking(countTitle, countNames, NEW_COUNTS.indexOf(s.count)) { change(s.copy(count = NEW_COUNTS[it])) })
    }
    SettingRow(daysTitle, daysText(s.days)) {
        open(Picking(daysTitle, daysNames, NEW_DAYS.indexOf(s.days)) { change(s.copy(days = NEW_DAYS[it])) })
    }
}

/** Automatic downloads (04, D84): the storage cap, mobile data, what new podcasts keep. */
@Composable
private fun DownloadsSection(
    core: App,
    failed: (Notice.Failed) -> Unit,
    status: () -> Unit,
    open: (Picking) -> Unit,
) {
    var settings by remember { mutableStateOf<DownloadSettings?>(null) }
    val scope = rememberCoroutineScope()
    val writes = remember { Mutex() }
    val context = LocalContext.current.applicationContext
    LaunchedEffect(Unit) {
        try {
            settings = core.downloadSettings()
        } catch (e: AppException) {
            failed(Notice.Failed(e.failure(), e.message.orEmpty()))
        }
    }
    val s = settings ?: return

    fun change(new: DownloadSettings) {
        settings = new
        scope.launch {
            writes.withLock {
                try {
                    core.setDownloadSettings(new)
                    // Less room: make it now, not at the next start.
                    if (new.capBytes < s.capBytes) core.runCleanup()
                    // What's wanted may have changed: the plan runs now, not in hours.
                    DownloadWorker.start(context)
                } catch (e: AppException) {
                    if (settings == new) settings = s
                    failed(Notice.Failed(e.failure(), e.message.orEmpty()))
                }
            }
        }
    }
    val capTitle = stringResource(R.string.setting_cap)
    val capNames = CAPS.map { capText(it) }
    val keepTitle = stringResource(R.string.setting_keep_default)
    val keepNames = KEEPS.map { keepText(it) }
    Spacer(Modifier.height(Space.sectionGap))
    SectionTitle(stringResource(R.string.settings_downloads))
    SettingRow(capTitle, capText(s.capBytes)) {
        open(Picking(capTitle, capNames, nearest(CAPS, s.capBytes)) { change(s.copy(capBytes = CAPS[it])) })
    }
    SettingRow(
        stringResource(R.string.setting_mobile_data),
        stringResource(if (s.mobileAllowed) R.string.value_mobile_next else R.string.value_off),
    ) { change(s.copy(mobileAllowed = !s.mobileAllowed)) }
    SettingRow(keepTitle, keepText(s.keepDefault)) {
        open(
            Picking(keepTitle, keepNames, nearest(KEEPS.map { it.toULong() }, s.keepDefault.toULong())) {
                change(s.copy(keepDefault = KEEPS[it]))
            },
        )
    }
    // What's downloaded and why, and what's waiting (D91).
    SettingRow(stringResource(R.string.setting_download_status), stringResource(R.string.setting_download_status_value), status)
}

/**
 * New-episode notifications (D85): one switch, off by default; each podcast then chooses
 * in its settings. Turning it on asks for Android's permission to notify (API 33+); refused,
 * it stays off.
 */
@Composable
private fun NotificationsSection(
    core: App,
    failed: (Notice.Failed) -> Unit,
) {
    var on by remember { mutableStateOf<Boolean?>(null) }
    val scope = rememberCoroutineScope()
    val writes = remember { Mutex() }
    LaunchedEffect(Unit) {
        try {
            on = core.newEpisodeNotifications()
        } catch (e: AppException) {
            failed(Notice.Failed(e.failure(), e.message.orEmpty()))
        }
    }

    fun set(new: Boolean) {
        val before = on
        on = new
        scope.launch {
            writes.withLock {
                try {
                    core.setNewEpisodeNotifications(new)
                } catch (e: AppException) {
                    if (on == new) on = before
                    failed(Notice.Failed(e.failure(), e.message.orEmpty()))
                }
            }
        }
    }
    val context = LocalContext.current
    val activity = context as? Activity
    val ask =
        rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            when {
                granted -> set(true)
                // Refused for good: Android won't ask again, its settings are the way.
                activity != null &&
                    !ActivityCompat.shouldShowRequestPermissionRationale(activity, Manifest.permission.POST_NOTIFICATIONS) ->
                    openNotificationSettings(context)
            }
        }
    // Checked again each time the screen shows (the user may come back from Android's).
    var allowed by remember { mutableStateOf(canNotifyNewEpisodes(context)) }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle) {
        lifecycle.currentStateFlow.collect { if (it == Lifecycle.State.RESUMED) allowed = canNotifyNewEpisodes(context) }
    }
    val current = on ?: return
    Spacer(Modifier.height(Space.sectionGap))
    SectionTitle(stringResource(R.string.settings_notifications))
    val value =
        when {
            !current -> R.string.value_off
            allowed -> R.string.value_notify_on
            else -> R.string.value_notify_blocked
        }
    SettingRow(stringResource(R.string.setting_notify_new), stringResource(value)) {
        when {
            current && !allowed -> openNotificationSettings(context)
            current -> set(false)
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
                PackageManager.PERMISSION_GRANTED -> ask.launch(Manifest.permission.POST_NOTIFICATIONS)
            else -> set(true)
        }
    }
}

/** Android's notification settings for podist. */
private fun openNotificationSettings(context: Context) {
    val intent =
        Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
    try {
        context.startActivity(intent)
    } catch (_: ActivityNotFoundException) {
        // No such screen on this phone.
    }
}

/** A storage cap: "500 MB", "2 GB", "1.5 GB", or no limit. */
@Composable
internal fun capText(bytes: ULong): String = if (bytes == ULong.MAX_VALUE) stringResource(R.string.value_no_limit) else sizeText(bytes)

/** A size in the cap's units (binary MB and GB), so used and limit compare (D91). */
@Composable
internal fun sizeText(bytes: ULong): String {
    val locale = LocalConfiguration.current.locales[0]
    val format = remember(locale) { NumberFormat.getInstance(locale).apply { maximumFractionDigits = 1 } }
    return when {
        bytes < GB -> stringResource(R.string.value_megabytes, format.format((bytes / MB).toDouble()))
        else -> stringResource(R.string.value_gigabytes, format.format(bytes.toDouble() / GB.toDouble()))
    }
}

/** The choice closest to [value] (a value stored before these choices, or set elsewhere). */
private fun nearest(
    choices: List<ULong>,
    value: ULong,
): Int = choices.indices.minBy { i -> if (choices[i] > value) choices[i] - value else value - choices[i] }

/** How many unplayed episodes a podcast keeps downloaded. */
@Composable
fun keepText(episodes: UInt): String = pluralStringResource(R.plurals.value_keep, episodes.toInt(), episodes.toInt())

/** A window in days: "the last day", "the last 3 days", "the last month" (30 days). */
@Composable
private fun daysText(days: UInt): String =
    if (days == MONTH_DAYS) {
        stringResource(R.string.value_last_month)
    } else {
        pluralStringResource(R.plurals.value_last_days, days.toInt(), days.toInt())
    }

/** Android Auto's help (only with Android Auto installed) and about (06). */
@Composable
private fun MoreSection(model: LibraryModel) {
    val context = LocalContext.current
    val auto =
        remember {
            try {
                context.packageManager.getPackageInfo(ANDROID_AUTO, 0)
                true
            } catch (_: PackageManager.NameNotFoundException) {
                false
            }
        }
    SectionTitle(stringResource(R.string.settings_more))
    if (auto) {
        SettingRow(stringResource(R.string.setting_android_auto), stringResource(R.string.setting_android_auto_value)) {
            model.screen = Screen.AndroidAuto
        }
    }
    SettingRow(stringResource(R.string.setting_about), stringResource(R.string.setting_about_value)) {
        model.screen = Screen.About
    }
}

/**
 * OPML (R8): import subscribes to every podcast in a file another app exported; export
 * saves the subscriptions for one. Files come and go through the system's file picker.
 */
@Composable
private fun OpmlSection(model: LibraryModel) {
    // The app's context, not the activity: the import outlives this screen.
    val context = LocalContext.current.applicationContext
    val open =
        rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri == null) return@rememberLauncherForActivityResult
            model.importOpml {
                withContext(Dispatchers.IO) {
                    context.contentResolver.openInputStream(uri)?.use { decodeText(it.readBytes()) }
                }
            }
        }
    val save =
        rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(OPML_TYPE)) { uri ->
            if (uri == null) return@rememberLauncherForActivityResult
            model.exportOpml { xml ->
                withContext(Dispatchers.IO) {
                    context.contentResolver.openOutputStream(uri)?.use { it.write(xml.encodeToByteArray()) } != null
                }
            }
        }
    BasicText(stringResource(R.string.settings_podcasts), style = Type.item.copy(color = accent))
    val state = model.opml
    val separator = stringResource(R.string.list_separator)
    val result =
        when (state) {
            Opml.Importing -> stringResource(R.string.opml_importing)
            Opml.NotOpml -> stringResource(R.string.opml_not_opml)
            is Opml.Imported -> {
                val r = state.report
                listOfNotNull(
                    pluralStringResource(R.plurals.opml_added, r.added.toInt(), r.added.toInt()),
                    r.already.takeIf { it > 0u }?.let { pluralStringResource(R.plurals.opml_already, it.toInt(), it.toInt()) },
                    r.failed.size
                        .takeIf { it > 0 }
                        ?.let { pluralStringResource(R.plurals.opml_failed, it, it) },
                ).joinToString(separator)
            }
            else -> stringResource(R.string.opml_import_hint)
        }
    SettingRow(stringResource(R.string.opml_import), result) {
        if (state != Opml.Importing) open.launch(arrayOf("text/x-opml", "text/xml", "application/xml", "application/octet-stream", "*/*"))
    }
    SettingRow(
        stringResource(R.string.opml_export),
        stringResource(if (state == Opml.Exported) R.string.opml_exported else R.string.opml_export_hint),
    ) { save.launch(OPML_NAME) }
}

/** A text file's bytes as text: UTF-16 by its byte order mark, else UTF-8. */
private fun decodeText(bytes: ByteArray): String {
    val ff = 0xFF.toByte()
    val fe = 0xFE.toByte()
    return when {
        bytes.size >= 2 && bytes[0] == ff && bytes[1] == fe -> String(bytes, 2, bytes.size - 2, Charsets.UTF_16LE)
        bytes.size >= 2 && bytes[0] == fe && bytes[1] == ff -> String(bytes, 2, bytes.size - 2, Charsets.UTF_16BE)
        else -> bytes.decodeToString()
    }
}

private const val OPML_TYPE = "text/x-opml"
private const val OPML_NAME = "podist.opml"

/** A setting: its name, its value under it; a tap changes it. */
@Composable
fun SettingRow(
    name: String,
    value: String,
    // Null: changed by controls beside it, the row itself isn't pressable.
    onClick: (() -> Unit)? = null,
) {
    Column(
        Modifier
            .fillMaxWidth()
            .heightIn(min = Space.actionRow)
            .then(if (onClick != null) Modifier.tiltPressable(onClick = onClick) else Modifier)
            .padding(vertical = 8.dp),
    ) {
        BasicText(name, style = Type.listTitle)
        BasicText(value, style = Type.body.copy(color = Palette.secondary))
    }
}

@Composable
fun onOff(on: Boolean): String = stringResource(if (on) R.string.value_on else R.string.value_off)

/** A length in seconds as off, "45 s", "2 min" or "1 min 30 s". */
@Composable
fun secondsText(seconds: UInt): String {
    val s = seconds.toInt()
    return when {
        s == 0 -> stringResource(R.string.value_off)
        s < 60 -> stringResource(R.string.value_seconds, s)
        s % 60 == 0 -> stringResource(R.string.value_minutes, s / 60)
        else -> stringResource(R.string.value_minutes_seconds, s / 60, s % 60)
    }
}

/** A length in ms as seconds to a tenth, in the user's number format ("0.6 s"). */
@Composable
private fun tenthsText(ms: ULong): String {
    val locale = LocalConfiguration.current.locales[0]
    val format =
        remember(locale) {
            NumberFormat.getInstance(locale).apply {
                minimumFractionDigits = 1
                maximumFractionDigits = 1
            }
        }
    return stringResource(R.string.value_seconds_tenths, format.format(ms.toDouble() / 1000))
}
