package com.github.rosetta.sys.audio

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.util.Log
import com.github.rosetta.worker.QueuedWork
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Coordinates one embedded PulseAudio [AudioServer] with Android audio focus via structured
 * coroutines. All native lifecycle and focus propagation calls are UniFFI `suspend fun`s backed by
 * Tokio; focus state lives exclusively inside a single actor coroutine consuming both
 * [AudioServer.nextActivity] and [AudioManager] focus callbacks.
 */
internal class AudioSession private constructor(
    private val manager: AudioManager,
    private val server: AudioServer,
    parentScope: CoroutineScope,
) {
    private sealed interface Event {
        data class Demand(val active: Boolean) : Event

        data class FocusChange(val owner: AudioFocusRequest, val change: Int) : Event
    }

    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val events = Channel<Event>(Channel.UNLIMITED)

    init {
        scope.launch {
            try {
                while (true) {
                    val active = server.nextActivity() ?: break
                    events.send(Event.Demand(active))
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Exception) {
                Log.w(AudioRole.TAG, "Audio activity loop failed", error)
            } finally {
                events.close()
            }
        }
        scope.launch { runFocusActor() }
    }

    private suspend fun runFocusActor() {
        var request: AudioFocusRequest? = null
        var applied = FocusMode.SUSPEND

        suspend fun applyFocus(mode: FocusMode) {
            if (mode != applied) {
                try {
                    server.setFocus(mode)
                    applied = mode
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (error: Exception) {
                    Log.w(AudioRole.TAG, "Applying audio focus $mode failed", error)
                }
            }
        }

        try {
            for (event in events) {
                when (event) {
                    is Event.Demand -> {
                        if (!event.active) {
                            applyFocus(FocusMode.SUSPEND)
                            request?.let { current ->
                                request = null
                                manager.abandonAudioFocusRequest(current)
                            }
                        } else if (request == null) {
                            val next = FocusListener().request
                            request = next
                            when (manager.requestAudioFocus(next)) {
                                AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> {
                                    applyFocus(FocusMode.PLAY)
                                }

                                AudioManager.AUDIOFOCUS_REQUEST_DELAYED -> {
                                    applyFocus(FocusMode.SUSPEND)
                                }

                                else -> {
                                    request = null
                                    applyFocus(FocusMode.SUSPEND)
                                    Log.w(AudioRole.TAG, "Android denied audio focus")
                                }
                            }
                        }
                    }

                    is Event.FocusChange -> {
                        if (request !== event.owner) continue
                        when (event.change) {
                            AudioManager.AUDIOFOCUS_GAIN -> applyFocus(FocusMode.PLAY)

                            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                                applyFocus(FocusMode.DUCK)
                            }

                            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> applyFocus(FocusMode.SUSPEND)

                            AudioManager.AUDIOFOCUS_LOSS -> {
                                request = null
                                applyFocus(FocusMode.SUSPEND)
                                manager.abandonAudioFocusRequest(event.owner)
                            }
                        }
                    }
                }
            }
        } finally {
            withContext(NonCancellable) {
                request?.let { manager.abandonAudioFocusRequest(it) }
            }
        }
    }

    private inner class FocusListener : AudioManager.OnAudioFocusChangeListener {
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setAcceptsDelayedFocusGain(true)
            .setOnAudioFocusChangeListener(this, QueuedWork.handler)
            .build()

        override fun onAudioFocusChange(focusChange: Int) {
            events.trySend(Event.FocusChange(request, focusChange))
        }
    }

    suspend fun close() = withContext(NonCancellable) {
        server.shutdown()
        scope.coroutineContext.job.cancelAndJoin()
        server.close()
    }

    companion object {
        suspend fun open(
            manager: AudioManager,
            path: File,
            parentScope: CoroutineScope,
        ): AudioSession {
            val server = AudioServer.open(path.absolutePath)
            return try {
                currentCoroutineContext().ensureActive()
                AudioSession(manager, server, parentScope)
            } catch (error: Throwable) {
                withContext(NonCancellable) {
                    server.shutdown()
                    server.close()
                }
                throw error
            }
        }
    }
}
