// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager

/** The launcher alias for no accent picked yet: the white mark (D88). */
private const val NEUTRAL = ".Launcher"

private fun aliasOf(accent: Accent?): String =
    if (accent == null) NEUTRAL else NEUTRAL + accent.name.lowercase().replaceFirstChar { it.uppercase() }

/**
 * Shows the launcher icon for [accent] (D88): the mark in that accent, or white while none
 * has been picked. One launcher alias is enabled at a time; nothing changes if it already
 * is (a switch can move the icon on some launchers).
 */
fun setLauncherIcon(
    context: Context,
    accent: Accent?,
) {
    val pm = context.packageManager
    val wanted = aliasOf(accent)
    // Manifest names are relative to the code's package, not the (possibly suffixed) app id.
    val prefix = MainActivity::class.java.`package`?.name ?: return
    for (alias in (listOf(null) + Accent.entries).map(::aliasOf)) {
        val component = ComponentName(context.packageName, prefix + alias)
        val enable = alias == wanted
        val setting = pm.getComponentEnabledSetting(component)
        // Default is the manifest's: only the white one starts enabled.
        val enabledNow =
            setting == PackageManager.COMPONENT_ENABLED_STATE_ENABLED ||
                (setting == PackageManager.COMPONENT_ENABLED_STATE_DEFAULT && alias == NEUTRAL)
        if (enabledNow == enable) continue
        val state = if (enable) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DISABLED
        pm.setComponentEnabledSetting(component, state, PackageManager.DONT_KILL_APP)
    }
}
