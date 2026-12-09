// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.playback

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager

/** A change of audio focus, as the player acts on it (05). */
enum class FocusChange {
    /** Regained after a transient loss: resume if we were suppressed. */
    GAIN,

    /** A call, navigation prompt or similar: pause until regained. */
    LOSS_TRANSIENT,

    /** Another app took over: pause for good. */
    LOSS,
}

/**
 * Android audio focus (05): media usage, speech content, and we pause rather than duck
 * (spoken word is hard to follow ducked). [RustPlayer] acquires it before Rust may sound.
 * Changes arrive on the main looper.
 */
class AudioFocus(
    context: Context,
    onChange: (FocusChange) -> Unit,
) {
    private val audio = context.getSystemService(AudioManager::class.java)

    /** We may sound: granted and not lost since, not even for a moment. */
    private var held = false

    /** In the focus stack (granted, maybe lost for a moment): must be abandoned. */
    private var requested = false
    private val request =
        AudioFocusRequest
            .Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes
                    .Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build(),
            ).setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener { change ->
                // A change queued before release() arrives after it: not ours any more.
                if (!requested) return@setOnAudioFocusChangeListener
                when (change) {
                    AudioManager.AUDIOFOCUS_GAIN -> {
                        held = true
                        onChange(FocusChange.GAIN)
                    }
                    AudioManager.AUDIOFOCUS_LOSS_TRANSIENT,
                    AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK,
                    -> {
                        held = false
                        onChange(FocusChange.LOSS_TRANSIENT)
                    }
                    AudioManager.AUDIOFOCUS_LOSS -> {
                        // Still requested: the player's release() abandons it (05).
                        held = false
                        onChange(FocusChange.LOSS)
                    }
                }
            }.build()

    /**
     * Requests focus unless held; false if denied (e.g. during a call). After a transient
     * loss it asks again rather than assume: the user may press play mid-call.
     */
    fun acquire(): Boolean {
        if (!held) {
            held = audio.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
            requested = requested || held
        }
        return held
    }

    fun release() {
        if (requested) audio.abandonAudioFocusRequest(request)
        held = false
        requested = false
    }
}
