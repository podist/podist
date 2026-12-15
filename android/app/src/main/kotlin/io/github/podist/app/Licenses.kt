// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.content.Context
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.mikepenz.aboutlibraries.Libs
import com.mikepenz.aboutlibraries.util.withContext
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** One thing the app ships, with its licenses' names and texts. [id] is unique in its list. */
private data class Licensed(
    val id: String,
    val name: String,
    val version: String,
    val license: String,
    val texts: List<String>,
)

/** The Rust crates (the bindings' build lists them, `rust_licenses.json`) and the Android libraries (AboutLibraries). */
private data class Shipped(
    val rust: List<Licensed>,
    val android: List<Licensed>,
)

/**
 * The license texts the Android libraries use: AboutLibraries' offline mode (F-Droid builds
 * without network) names a library's licenses but carries no text, and Apache-2.0 asks for
 * its text with the software (D90). A license not here shows its name only.
 */
private val LICENSE_TEXTS =
    mapOf(
        "Apache-2.0" to R.raw.license_apache_2_0,
        "LGPL-2.1-or-later" to R.raw.license_lgpl_2_1,
        "LGPL-2.1-only" to R.raw.license_lgpl_2_1,
    )

private fun load(
    context: Context,
    separator: String,
): Shipped {
    val texts = mutableMapOf<Int, String>()

    fun text(raw: Int) = texts.getOrPut(raw) { context.resources.openRawResource(raw).use { it.readBytes().decodeToString() } }
    val rust =
        context.assets.open("rust_licenses.json").use { input ->
            val json = JSONObject(input.readBytes().decodeToString())
            val texts = json.getJSONObject("texts")
            val crates = json.getJSONArray("crates")
            (0 until crates.length()).map { i ->
                val c = crates.getJSONObject(i)
                val keys = c.getJSONArray("texts")
                Licensed(
                    id = c.getString("name") + " " + c.getString("version"),
                    name = c.getString("name"),
                    version = c.getString("version"),
                    license = c.getString("license"),
                    texts = (0 until keys.length()).map { texts.getString(keys.getString(it)) },
                )
            }
        }
    val android =
        Libs
            .Builder()
            .withContext(context)
            .build()
            .libraries
            .map { lib ->
                Licensed(
                    id = lib.uniqueId,
                    name = lib.name,
                    version = lib.artifactVersion.orEmpty(),
                    license = lib.licenses.joinToString(separator) { it.name },
                    texts =
                        lib.licenses.mapNotNull { l ->
                            l.licenseContent ?: LICENSE_TEXTS[l.spdxId]?.let(::text)
                        },
                )
            }.sortedBy { it.name.lowercase() }
    return Shipped(rust, android)
}

/**
 * About › third-party licenses (06): every Rust crate and Android library the app ships,
 * with its version and licenses; a tap shows the license text.
 */
@Composable
fun LicensesScreen() {
    val context = LocalContext.current
    val separator = stringResource(R.string.list_separator)
    var failed by remember { mutableStateOf(false) }
    val shipped by produceState<Shipped?>(null, context) {
        value =
            try {
                withContext(Dispatchers.IO) { load(context.applicationContext, separator) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // A missing or unreadable list (a broken build): say so, don't close the app.
                failed = true
                null
            }
    }
    var open by remember { mutableStateOf<String?>(null) }
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 20.dp),
    ) {
        item(key = "title") {
            BasicText(stringResource(R.string.licenses_title), style = Type.title)
            Spacer(Modifier.height(Space.rowGap))
            BasicText(stringResource(R.string.licenses_intro), style = Type.body.copy(color = Palette.secondary))
        }
        if (failed) {
            item(key = "failed") {
                Spacer(Modifier.height(Space.sectionGap))
                BasicText(stringResource(R.string.licenses_failed), style = Type.item)
            }
        }
        val s = shipped ?: return@LazyColumn
        for ((section, list) in listOf(R.string.licenses_rust to s.rust, R.string.licenses_android to s.android)) {
            item(key = "section$section") {
                Spacer(Modifier.height(Space.sectionGap))
                BasicText(stringResource(section, list.size), style = Type.item.copy(color = accent))
            }
            items(list, key = { "$section:${it.id}" }) { l ->
                val id = "$section:${l.id}"
                Column(
                    Modifier
                        .fillMaxWidth()
                        .tiltPressable(onClick = { open = if (open == id) null else id })
                        .padding(vertical = 8.dp),
                ) {
                    BasicText(l.name, style = Type.item)
                    BasicText(
                        listOf(l.version, l.license).filter { it.isNotEmpty() }.joinToString(separator),
                        style = Type.meta,
                    )
                    if (open == id) {
                        val text = l.texts.joinToString("\n\n").ifEmpty { stringResource(R.string.licenses_no_text) }
                        BasicText(
                            text,
                            style = Type.meta.copy(color = Palette.primary, fontSize = 11.sp),
                            modifier = Modifier.padding(top = 8.dp),
                        )
                    }
                }
            }
        }
    }
}
