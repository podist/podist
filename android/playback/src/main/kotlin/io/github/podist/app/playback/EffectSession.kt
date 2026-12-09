// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import android.content.Context
import android.content.Intent
import android.media.audiofx.AudioEffect

/**
 * Tells system equalizers which audio session we play on (R3, 05): open when Rust reports a
 * session, close when it changes or playback goes away.
 */
class EffectSession(
    private val context: Context,
) {
    private var open: Int? = null

    fun update(session: Int?) {
        if (session == open) return
        open?.let { send(AudioEffect.ACTION_CLOSE_AUDIO_EFFECT_CONTROL_SESSION, it) }
        session?.let { send(AudioEffect.ACTION_OPEN_AUDIO_EFFECT_CONTROL_SESSION, it) }
        open = session
    }

    fun close() = update(null)

    private fun send(
        action: String,
        session: Int,
    ) {
        context.sendBroadcast(
            Intent(action)
                .putExtra(AudioEffect.EXTRA_AUDIO_SESSION, session)
                .putExtra(AudioEffect.EXTRA_PACKAGE_NAME, context.packageName)
                .putExtra(AudioEffect.EXTRA_CONTENT_TYPE, AudioEffect.CONTENT_TYPE_VOICE),
        )
    }
}
