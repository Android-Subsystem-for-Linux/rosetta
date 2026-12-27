package com.github.asl.sys.audio

import com.github.asl.sys.audio.bindings.FocusMode
import com.github.asl.sys.audio.bindings.PlaybackActivity

/**
 * Pure audio focus state machine serializing [PlaybackActivity] demand edges against Android
 * `AudioManager` focus request results and callbacks.
 */
internal class FocusStateMachine {
    enum class RequestOutcome {
        GRANTED,
        DELAYED,
        FAILED,
    }

    enum class FocusChange {
        GAIN,
        LOSS_TRANSIENT,
        LOSS_TRANSIENT_CAN_DUCK,
        LOSS,
    }

    sealed interface DemandAction {
        data object None : DemandAction

        data class Stop(val abandonFocus: Boolean) : DemandAction

        data class RequestFocus(val generation: ULong) : DemandAction
    }

    data class ChangeAction(val mode: FocusMode, val abandonFocus: Boolean)

    var hasRequest: Boolean = false
        private set

    var applied: FocusMode = FocusMode.SUSPEND
        private set

    private var lastGeneration: ULong = 0u
    private var suppressedGeneration: ULong? = null

    fun onDemand(active: Boolean, generation: ULong): DemandAction {
        if (!active) {
            suppressedGeneration = null
            val abandon = hasRequest
            hasRequest = false
            applied = FocusMode.SUSPEND
            return DemandAction.Stop(abandonFocus = abandon)
        }
        lastGeneration = generation
        if (!hasRequest && suppressedGeneration != generation) {
            return DemandAction.RequestFocus(generation)
        }
        return DemandAction.None
    }

    fun onRequestResult(generation: ULong, outcome: RequestOutcome): FocusMode = when (outcome) {
        RequestOutcome.GRANTED -> {
            hasRequest = true
            suppressedGeneration = null
            applied = FocusMode.PLAY
            applied
        }

        RequestOutcome.DELAYED -> {
            hasRequest = true
            suppressedGeneration = null
            applied = FocusMode.SUSPEND
            applied
        }

        RequestOutcome.FAILED -> {
            hasRequest = false
            suppressedGeneration = generation
            applied = FocusMode.SUSPEND
            applied
        }
    }

    fun onFocusChange(change: FocusChange): ChangeAction = when (change) {
        FocusChange.GAIN -> {
            suppressedGeneration = null
            applied = FocusMode.PLAY
            ChangeAction(mode = applied, abandonFocus = false)
        }

        FocusChange.LOSS_TRANSIENT_CAN_DUCK -> {
            applied = FocusMode.DUCK
            ChangeAction(mode = applied, abandonFocus = false)
        }

        FocusChange.LOSS_TRANSIENT -> {
            applied = FocusMode.SUSPEND
            ChangeAction(mode = applied, abandonFocus = false)
        }

        FocusChange.LOSS -> {
            hasRequest = false
            suppressedGeneration = lastGeneration
            applied = FocusMode.SUSPEND
            ChangeAction(mode = applied, abandonFocus = true)
        }
    }
}
