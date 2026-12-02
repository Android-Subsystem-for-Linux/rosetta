package com.github.rosetta.audiosys

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.util.Log
import com.github.rosetta.arch.QueuedWork
import java.io.File
import java.lang.ref.WeakReference

internal class AudioSession private constructor(private val manager: AudioManager) :
    AutoCloseable {
    private val state = Any()
    private var server: AudioServer? = null
    private var request: AudioFocusRequest? = null

    private fun start(path: File) {
        synchronized(state) {
            val owner = WeakReference(this)
            val activity = object : PlaybackActivity {
                override fun onActivity(active: Boolean) {
                    owner.get()?.let { session ->
                        QueuedWork.handler.post { session.demand(active) }
                    }
                }
            }
            server = AudioServer(path.absolutePath, activity)
        }
    }

    private fun demand(active: Boolean) {
        synchronized(state) {
            val native = server ?: return
            if (!active) {
                native.setFocus(FocusMode.SUSPEND)
                request?.let {
                    request = null
                    manager.abandonAudioFocusRequest(it)
                }
                return
            }
            if (request != null) return
            lateinit var next: AudioFocusRequest
            next = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build(),
                )
                .setAcceptsDelayedFocusGain(true)
                .setOnAudioFocusChangeListener(
                    { change -> focusChanged(next, change) },
                    QueuedWork.handler,
                )
                .build()
            request = next
            when (manager.requestAudioFocus(next)) {
                AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> native.setFocus(FocusMode.PLAY)

                AudioManager.AUDIOFOCUS_REQUEST_DELAYED -> native.setFocus(FocusMode.SUSPEND)

                else -> {
                    request = null
                    native.setFocus(FocusMode.SUSPEND)
                    Log.w(AudioExtension.TAG, "Android denied audio focus")
                }
            }
        }
    }

    private fun focusChanged(owner: AudioFocusRequest, change: Int) {
        synchronized(state) {
            val native = server ?: return
            if (request !== owner) return
            when (change) {
                AudioManager.AUDIOFOCUS_GAIN -> native.setFocus(FocusMode.PLAY)

                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> native.setFocus(FocusMode.DUCK)

                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> native.setFocus(FocusMode.SUSPEND)

                AudioManager.AUDIOFOCUS_LOSS -> {
                    request = null
                    native.setFocus(FocusMode.SUSPEND)
                    manager.abandonAudioFocusRequest(owner)
                }
            }
        }
    }

    @Synchronized
    override fun close() {
        val (native, focus) = synchronized(state) {
            val native = server ?: return
            server = null
            val focus = request
            request = null
            native to focus
        }
        try {
            native.close()
        } finally {
            if (focus != null) manager.abandonAudioFocusRequest(focus)
        }
    }

    companion object {
        fun open(manager: AudioManager, path: File): AudioSession =
            AudioSession(manager).apply { start(path) }
    }
}
