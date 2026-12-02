package com.github.rosetta.audiosys

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.util.Log
import com.github.rosetta.arch.QueuedWork
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Coordinates one embedded PulseAudio [AudioServer] with Android audio focus off the main thread.
 *
 * Focus state and [AudioManager] callbacks are serialized on [QueuedWork] (same HandlerThread
 * behind [QueuedWork.dispatcher] and [QueuedWork.handler]), while blocking native setup, focus
 * propagation, and server teardown run on [Dispatchers.IO].
 */
internal class AudioSession private constructor(
    private val manager: AudioManager,
    private val server: AudioServer,
    parentScope: CoroutineScope,
) {
    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val closeMutex = Mutex()
    private val focusMode = MutableStateFlow(FocusMode.SUSPEND)

    // Accessed exclusively on QueuedWork.dispatcher / QueuedWork.handler.
    private var request: AudioFocusRequest? = null
    private var closed = false
    private var serverClosed = false

    private fun start() {
        scope.launch(Dispatchers.IO) {
            var applied = FocusMode.SUSPEND
            focusMode.collect { mode ->
                if (mode != applied) {
                    server.setFocus(mode)
                    applied = mode
                }
            }
        }
        scope.launch(QueuedWork.dispatcher) {
            while (true) {
                val active = server.nextActivity() ?: break
                updateDemand(active)
            }
        }
    }

    private fun updateDemand(active: Boolean) {
        if (closed) return
        if (!active) {
            focusMode.value = FocusMode.SUSPEND
            request?.let { current ->
                request = null
                manager.abandonAudioFocusRequest(current)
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
            AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> focusMode.value = FocusMode.PLAY

            AudioManager.AUDIOFOCUS_REQUEST_DELAYED -> focusMode.value = FocusMode.SUSPEND

            else -> {
                request = null
                focusMode.value = FocusMode.SUSPEND
                Log.w(AudioExtension.TAG, "Android denied audio focus")
            }
        }
    }

    private fun focusChanged(owner: AudioFocusRequest, change: Int) {
        if (closed || request !== owner) return
        when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> focusMode.value = FocusMode.PLAY

            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> focusMode.value = FocusMode.DUCK

            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> focusMode.value = FocusMode.SUSPEND

            AudioManager.AUDIOFOCUS_LOSS -> {
                request = null
                focusMode.value = FocusMode.SUSPEND
                manager.abandonAudioFocusRequest(owner)
            }
        }
    }

    suspend fun close() = withContext(NonCancellable) {
        closeMutex.withLock {
            if (serverClosed) return@withLock
            serverClosed = true
            val focusToAbandon = withContext(QueuedWork.dispatcher) {
                closed = true
                request.also { request = null }
            }
            scope.coroutineContext.job.cancelAndJoin()
            try {
                withContext(Dispatchers.IO) { server.close() }
            } finally {
                if (focusToAbandon != null) {
                    withContext(QueuedWork.dispatcher) {
                        manager.abandonAudioFocusRequest(focusToAbandon)
                    }
                }
            }
        }
    }

    companion object {
        suspend fun open(
            manager: AudioManager,
            path: File,
            parentScope: CoroutineScope,
        ): AudioSession {
            var created: AudioServer? = null
            return try {
                val server = withContext(Dispatchers.IO) {
                    AudioServer(path.absolutePath).also { created = it }
                }
                currentCoroutineContext().ensureActive()
                AudioSession(manager, server, parentScope).also {
                    created = null
                    it.start()
                }
            } catch (error: Throwable) {
                created?.let { server ->
                    withContext(NonCancellable + Dispatchers.IO) { server.close() }
                }
                throw error
            }
        }
    }
}
