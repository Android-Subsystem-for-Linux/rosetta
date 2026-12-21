package com.github.asl.sys.audio

import android.Manifest
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.util.Log
import com.github.asl.foundation.QueuedWork
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ForegroundLease
import com.github.asl.process.ManagedSessionTrade
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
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
 * Coordinates one embedded PulseAudio [AudioServer] with Android audio focus (playback) and
 * microphone foreground-service leasing (capture) via two independent actor coroutines. Playback
 * focus lives strictly inside [runFocusActor] + [FocusStateMachine], while capture authorization
 * and [ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE] leasing live inside [runCaptureActor] so
 * recording never requests `USAGE_MEDIA` focus and never pauses on playback focus loss.
 */
internal class AudioSession private constructor(
    private val manager: AudioManager,
    private val server: AudioServer,
    private val environment: EmployeeEnvironment,
    private val hasRecordPermission: () -> Boolean,
) : ManagedSessionTrade.Session {
    private sealed interface Event {
        data class Demand(val activity: PlaybackActivity) : Event

        data class FocusChange(val owner: AudioFocusRequest, val change: Int) : Event
    }

    private sealed interface CaptureEvent {
        data class Demand(val active: Boolean) : CaptureEvent

        data class Revoked(val token: CaptureLeaseToken) : CaptureEvent
    }

    internal class CaptureLeaseToken {
        val revoked = AtomicBoolean(false)
    }

    /**
     * Serializes microphone FGS lease authorization against asynchronous [onRevoked] callbacks so
     * an in-flight lease acquisition can never overwrite a concurrent revocation back to `true`.
     */
    internal class CaptureAuthGate(private val applyAuthorized: (Boolean) -> Unit) {
        private val lock = Any()
        private var activeToken: CaptureLeaseToken? = null

        fun onRevoked(token: CaptureLeaseToken) {
            synchronized(lock) {
                token.revoked.set(true)
                if (activeToken === token || activeToken == null) {
                    activeToken = null
                    applyAuthorized(false)
                }
            }
        }

        fun tryAuthorize(token: CaptureLeaseToken, stillDemanded: () -> Boolean): Boolean =
            synchronized(lock) {
                if (token.revoked.get() || !stillDemanded()) {
                    if (token.revoked.get() && activeToken == null) {
                        applyAuthorized(false)
                    }
                    false
                } else {
                    activeToken = token
                    applyAuthorized(true)
                    true
                }
            }

        fun reaffirmIfActive(token: CaptureLeaseToken): Boolean = synchronized(lock) {
            if (activeToken === token && !token.revoked.get()) {
                applyAuthorized(true)
                true
            } else {
                false
            }
        }

        fun onActorRevoked(token: CaptureLeaseToken) {
            synchronized(lock) {
                token.revoked.set(true)
                if (activeToken === token) {
                    activeToken = null
                    applyAuthorized(false)
                }
            }
        }

        fun clearActive(token: CaptureLeaseToken) {
            synchronized(lock) {
                if (activeToken === token) {
                    activeToken = null
                }
            }
        }

        fun setDirect(authorized: Boolean) {
            synchronized(lock) {
                if (!authorized) {
                    activeToken = null
                }
                applyAuthorized(authorized)
            }
        }
    }

    private class ActiveCaptureLease(val token: CaptureLeaseToken, val lease: ForegroundLease)

    private val scope = CoroutineScope(
        environment.scope.coroutineContext + SupervisorJob(environment.scope.coroutineContext.job),
    )
    private val events = Channel<Event>(Channel.UNLIMITED)
    private val captureDemandActive = AtomicBoolean(false)
    private val captureEvents = Channel<CaptureEvent>(Channel.UNLIMITED)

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
                Log.w(AudioTrade.TAG, "Audio activity loop failed", error)
            } finally {
                events.close()
            }
        }
        scope.launch {
            try {
                while (true) {
                    val demand = server.nextCaptureDemand() ?: break
                    captureDemandActive.set(demand.active)
                    captureEvents.send(CaptureEvent.Demand(demand.active))
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Exception) {
                Log.w(AudioTrade.TAG, "Audio capture demand loop failed", error)
            } finally {
                captureEvents.close()
            }
        }
        scope.launch { runFocusActor() }
        scope.launch { runCaptureActor() }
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
                    Log.w(AudioTrade.TAG, "Applying audio focus $mode failed", error)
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

    private suspend fun runCaptureActor() {
        var activeLease: ActiveCaptureLease? = null
        val authGate = CaptureAuthGate { authorized ->
            try {
                server.setCaptureAuthorized(authorized)
            } catch (error: Exception) {
                Log.w(AudioTrade.TAG, "Applying capture authorization=$authorized failed", error)
            }
        }

        try {
            for (event in captureEvents) {
                when (event) {
                    is CaptureEvent.Revoked -> {
                        if (activeLease?.token === event.token) {
                            activeLease = null
                        }
                        authGate.onActorRevoked(event.token)
                    }

                    is CaptureEvent.Demand -> handleCaptureDemand(
                        active = event.active,
                        currentLease = activeLease,
                        setLease = { activeLease = it },
                        authGate = authGate,
                    )
                }
            }
        } finally {
            withContext(NonCancellable) {
                activeLease?.let {
                    authGate.clearActive(it.token)
                    it.lease.release()
                }
            }
        }
    }

    private suspend fun handleCaptureDemand(
        active: Boolean,
        currentLease: ActiveCaptureLease?,
        setLease: (ActiveCaptureLease?) -> Unit,
        authGate: CaptureAuthGate,
    ) {
        if (!active) {
            if (!captureDemandActive.get() && currentLease != null) {
                setLease(null)
                authGate.clearActive(currentLease.token)
                currentLease.lease.release()
            }
            return
        }
        if (!captureDemandActive.get()) return
        if (!hasRecordPermission()) {
            if (currentLease != null) {
                setLease(null)
                authGate.clearActive(currentLease.token)
                currentLease.lease.release()
            }
            authGate.setDirect(false)
            return
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            authGate.setDirect(true)
            return
        }
        if (currentLease != null) {
            if (authGate.reaffirmIfActive(currentLease.token)) {
                return
            }
            setLease(null)
            currentLease.lease.release()
        }
        val token = CaptureLeaseToken()
        val lease = environment.acquireForegroundService(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE,
            onRevoked = {
                authGate.onRevoked(token)
                captureEvents.trySend(CaptureEvent.Revoked(token))
            },
        )
        if (lease == null) {
            Log.w(AudioTrade.TAG, "Microphone foreground service lease denied")
            authGate.setDirect(false)
            return
        }
        if (!authGate.tryAuthorize(token) { captureDemandActive.get() }) {
            lease.release()
            return
        }
        setLease(ActiveCaptureLease(token, lease))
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
                    Log.w(AudioTrade.TAG, "Android denied audio focus")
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

    override val isIdle: Boolean
        get() = server.isIdle()

    override suspend fun close() = withContext(NonCancellable) {
        server.shutdown()
        captureEvents.close()
        scope.coroutineContext.job.cancelAndJoin()
        server.close()
    }

    companion object {
        suspend fun open(
            manager: AudioManager,
            path: File,
            environment: EmployeeEnvironment,
        ): AudioSession {
            val appContext = environment.context.applicationContext
            val hasRecordPermission = {
                appContext.checkSelfPermission(Manifest.permission.RECORD_AUDIO) ==
                    PackageManager.PERMISSION_GRANTED
            }
            val callbacks = object : AudioCallbacks {
                override fun hasRecordAudioPermission(): Boolean = hasRecordPermission()
            }
            val server = AudioServer.open(path.absolutePath, callbacks)
            return try {
                currentCoroutineContext().ensureActive()
                AudioSession(
                    manager = manager,
                    server = server,
                    environment = environment,
                    hasRecordPermission = hasRecordPermission,
                )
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
