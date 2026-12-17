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
        data class Demand(val activity: PlaybackActivity) : Event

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
                    val activity = server.nextActivity() ?: break
                    events.send(Event.Demand(activity))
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
        val stateMachine = FocusStateMachine()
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
                    is Event.Demand -> handleDemand(
                        stateMachine = stateMachine,
                        activity = event.activity,
                        currentRequest = request,
                        setRequest = { request = it },
                        applyFocus = ::applyFocus,
                    )

                    is Event.FocusChange -> handleFocusChange(
                        stateMachine = stateMachine,
                        event = event,
                        currentRequest = request,
                        setRequest = { request = it },
                        applyFocus = ::applyFocus,
                    )
                }
            }
        } finally {
            withContext(NonCancellable) {
                request?.let { manager.abandonAudioFocusRequest(it) }
            }
        }
    }

    private suspend fun handleDemand(
        stateMachine: FocusStateMachine,
        activity: PlaybackActivity,
        currentRequest: AudioFocusRequest?,
        setRequest: (AudioFocusRequest?) -> Unit,
        applyFocus: suspend (FocusMode) -> Unit,
    ) {
        when (val action = stateMachine.onDemand(activity.active, activity.generation)) {
            FocusStateMachine.DemandAction.None -> Unit

            is FocusStateMachine.DemandAction.Stop -> {
                applyFocus(FocusMode.SUSPEND)
                if (action.abandonFocus && currentRequest != null) {
                    setRequest(null)
                    manager.abandonAudioFocusRequest(currentRequest)
                }
            }

            is FocusStateMachine.DemandAction.RequestFocus -> {
                val next = FocusListener().request
                val outcome = when (manager.requestAudioFocus(next)) {
                    AudioManager.AUDIOFOCUS_REQUEST_GRANTED -> {
                        FocusStateMachine.RequestOutcome.GRANTED
                    }

                    AudioManager.AUDIOFOCUS_REQUEST_DELAYED -> {
                        FocusStateMachine.RequestOutcome.DELAYED
                    }

                    else -> FocusStateMachine.RequestOutcome.FAILED
                }
                val mode = stateMachine.onRequestResult(action.generation, outcome)
                if (outcome == FocusStateMachine.RequestOutcome.FAILED) {
                    setRequest(null)
                    Log.w(AudioRole.TAG, "Android denied audio focus")
                } else {
                    setRequest(next)
                }
                applyFocus(mode)
            }
        }
    }

    private suspend fun handleFocusChange(
        stateMachine: FocusStateMachine,
        event: Event.FocusChange,
        currentRequest: AudioFocusRequest?,
        setRequest: (AudioFocusRequest?) -> Unit,
        applyFocus: suspend (FocusMode) -> Unit,
    ) {
        if (currentRequest !== event.owner) return
        val change = when (event.change) {
            AudioManager.AUDIOFOCUS_GAIN -> FocusStateMachine.FocusChange.GAIN

            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                FocusStateMachine.FocusChange.LOSS_TRANSIENT_CAN_DUCK
            }

            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> FocusStateMachine.FocusChange.LOSS_TRANSIENT

            AudioManager.AUDIOFOCUS_LOSS -> FocusStateMachine.FocusChange.LOSS

            else -> return
        }
        val action = stateMachine.onFocusChange(change)
        applyFocus(action.mode)
        if (action.abandonFocus) {
            setRequest(null)
            manager.abandonAudioFocusRequest(event.owner)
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
