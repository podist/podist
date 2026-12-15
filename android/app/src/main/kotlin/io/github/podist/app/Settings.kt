// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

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
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.OpmlImport
import io.github.podist.app.core.SkipSettings
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.IOException
import java.text.NumberFormat

/** Fixed skip steps' choices, in seconds (10). */
private val STEPS = listOf(5uL, 10uL, 15uL, 20uL, 30uL, 45uL, 60uL)

/** How far a smart single tap may jump, in seconds (10: 60 s to start). */
private val SINGLE_REACH = listOf(15uL, 30uL, 45uL, 60uL, 90uL, 120uL)

/** How far a double tap may jump, in seconds (10: 2 min to start). */
private val DOUBLE_REACH = listOf(30uL, 60uL, 90uL, 120uL, 180uL, 300uL)

/** The shortest silence skips use, in ms (10: 600 ms to start; Rust keeps from 300 ms). */
private val MIN_SILENCE = listOf(300uL, 400uL, 500uL, 600uL, 800uL, 1000uL, 1500uL)

/** A setting's list picker while it's open. */
class Picking(
    val title: String,
    val options: List<String>,
    val selected: Int,
    val pick: (Int) -> Unit,
)

/**
 * Settings (06): for now smart skip's (10). Each row shows its value; a tap opens a list
 * picker or turns it on or off. A change applies at once, to the episode playing too.
 */
@Composable
fun SettingsScreen(
    core: App,
    model: LibraryModel,
    changed: (SkipSettings) -> Unit,
) {
    var skip by remember { mutableStateOf<SkipSettings?>(null) }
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
            try {
                core.setSkipSettings(new)
                changed(new)
            } catch (e: AppException) {
                skip = before
                error = Notice.Failed(e.failure(), e.message.orEmpty())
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
            skip?.let { s -> SkipSection(s, ::change) { picking = it } }
            Spacer(Modifier.height(Space.sectionGap))
            OpmlSection(core, model) { error = it }
        }
        FailureToast(error) { error = null }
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
        Spacer(Modifier.height(Space.rowGap))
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

/**
 * OPML (R8): import subscribes to every podcast in a file another app exported; export
 * saves the subscriptions for one. Files come and go through the system's file picker.
 */
@Composable
private fun OpmlSection(
    core: App,
    model: LibraryModel,
    failed: (Notice.Failed) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var importing by remember { mutableStateOf(false) }
    var imported by remember { mutableStateOf<OpmlImport?>(null) }
    var notOpml by remember { mutableStateOf(false) }
    var exported by remember { mutableStateOf(false) }
    val open =
        rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri == null) return@rememberLauncherForActivityResult
            importing = true
            notOpml = false
            imported = null
            scope.launch {
                try {
                    val xml =
                        withContext(Dispatchers.IO) {
                            context.contentResolver.openInputStream(uri)?.use { it.readBytes().decodeToString() }
                        }.orEmpty()
                    imported = core.importOpml(xml)
                    model.reload()
                } catch (e: AppException.NotAFeed) {
                    notOpml = true
                } catch (e: AppException) {
                    failed(Notice.Failed(e.failure(), e.message.orEmpty()))
                } catch (e: IOException) {
                    failed(Notice.Failed(Failure.INTERNAL, e.message.orEmpty()))
                }
                importing = false
            }
        }
    val save =
        rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(OPML_TYPE)) { uri ->
            if (uri == null) return@rememberLauncherForActivityResult
            scope.launch {
                try {
                    val xml = core.exportOpml()
                    withContext(Dispatchers.IO) {
                        context.contentResolver.openOutputStream(uri)?.use { it.write(xml.encodeToByteArray()) }
                    }
                    exported = true
                } catch (e: AppException) {
                    failed(Notice.Failed(e.failure(), e.message.orEmpty()))
                } catch (e: IOException) {
                    failed(Notice.Failed(Failure.INTERNAL, e.message.orEmpty()))
                }
            }
        }
    BasicText(stringResource(R.string.settings_podcasts), style = Type.item.copy(color = accent))
    val result =
        when {
            importing -> stringResource(R.string.opml_importing)
            notOpml -> stringResource(R.string.opml_not_opml)
            else ->
                imported?.let { r ->
                    val parts =
                        listOfNotNull(
                            pluralStringResource(R.plurals.opml_added, r.added.toInt(), r.added.toInt()),
                            r.already.takeIf { it > 0u }?.let { pluralStringResource(R.plurals.opml_already, it.toInt(), it.toInt()) },
                            r.failed.size
                                .takeIf { it > 0 }
                                ?.let { pluralStringResource(R.plurals.opml_failed, it, it) },
                        )
                    parts.joinToString(" · ")
                } ?: stringResource(R.string.opml_import_hint)
        }
    SettingRow(stringResource(R.string.opml_import), result) {
        if (!importing) open.launch(arrayOf("text/x-opml", "text/xml", "application/xml", "application/octet-stream", "*/*"))
    }
    SettingRow(
        stringResource(R.string.opml_export),
        stringResource(if (exported) R.string.opml_exported else R.string.opml_export_hint),
    ) { save.launch(OPML_NAME) }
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
