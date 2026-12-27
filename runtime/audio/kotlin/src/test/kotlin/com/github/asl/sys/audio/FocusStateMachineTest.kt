package com.github.asl.sys.audio

import com.github.asl.sys.audio.bindings.FocusMode
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FocusStateMachineTest {
    @Test
    fun lossSuppressesOldStreamAndNewGenerationRecovers() {
        val sm = FocusStateMachine()

        assertEquals(FocusStateMachine.DemandAction.RequestFocus(1u), sm.onDemand(true, 1u))
        assertEquals(
            FocusMode.PLAY,
            sm.onRequestResult(1u, FocusStateMachine.RequestOutcome.GRANTED),
        )
        assertTrue(sm.hasRequest)

        assertEquals(
            FocusStateMachine.ChangeAction(FocusMode.SUSPEND, abandonFocus = true),
            sm.onFocusChange(FocusStateMachine.FocusChange.LOSS),
        )
        assertFalse(sm.hasRequest)
        assertEquals(FocusMode.SUSPEND, sm.applied)

        // Existing stream with the same generation must not re-steal focus.
        assertEquals(FocusStateMachine.DemandAction.None, sm.onDemand(true, 1u))

        // Starting a new stream bumps generation and re-requests focus.
        assertEquals(FocusStateMachine.DemandAction.RequestFocus(2u), sm.onDemand(true, 2u))
        assertEquals(
            FocusMode.PLAY,
            sm.onRequestResult(2u, FocusStateMachine.RequestOutcome.GRANTED),
        )
        assertTrue(sm.hasRequest)
        assertEquals(FocusMode.PLAY, sm.applied)
    }

    @Test
    fun failedFocusRequestDoesNotSpinAndClearsOnStopOrNewGeneration() {
        val sm = FocusStateMachine()

        assertEquals(FocusStateMachine.DemandAction.RequestFocus(1u), sm.onDemand(true, 1u))
        assertEquals(
            FocusMode.SUSPEND,
            sm.onRequestResult(1u, FocusStateMachine.RequestOutcome.FAILED),
        )
        assertFalse(sm.hasRequest)

        // Repeated demand for the same failed generation stays suppressed.
        assertEquals(FocusStateMachine.DemandAction.None, sm.onDemand(true, 1u))

        // New generation retries focus request.
        assertEquals(FocusStateMachine.DemandAction.RequestFocus(2u), sm.onDemand(true, 2u))
        assertEquals(
            FocusMode.SUSPEND,
            sm.onRequestResult(2u, FocusStateMachine.RequestOutcome.FAILED),
        )

        // Stopping clears suppression so a future stream can request focus again.
        assertEquals(
            FocusStateMachine.DemandAction.Stop(abandonFocus = false),
            sm.onDemand(false, 2u),
        )
        assertEquals(FocusStateMachine.DemandAction.RequestFocus(2u), sm.onDemand(true, 2u))
    }

    @Test
    fun delayedAndTransientLossWaitForGainAndReleaseOnFullStop() {
        val sm = FocusStateMachine()

        // Delayed grant stays suspended while keeping the focus request alive.
        assertEquals(FocusStateMachine.DemandAction.RequestFocus(1u), sm.onDemand(true, 1u))
        assertEquals(
            FocusMode.SUSPEND,
            sm.onRequestResult(1u, FocusStateMachine.RequestOutcome.DELAYED),
        )
        assertTrue(sm.hasRequest)

        // New stream during delayed wait does not interrupt the pending request.
        assertEquals(FocusStateMachine.DemandAction.None, sm.onDemand(true, 2u))
        assertEquals(
            FocusStateMachine.ChangeAction(FocusMode.PLAY, abandonFocus = false),
            sm.onFocusChange(FocusStateMachine.FocusChange.GAIN),
        )

        // Duck and transient loss preserve the focus lease; new stream does not interrupt wait.
        assertEquals(
            FocusStateMachine.ChangeAction(FocusMode.DUCK, abandonFocus = false),
            sm.onFocusChange(FocusStateMachine.FocusChange.LOSS_TRANSIENT_CAN_DUCK),
        )
        assertEquals(
            FocusStateMachine.ChangeAction(FocusMode.SUSPEND, abandonFocus = false),
            sm.onFocusChange(FocusStateMachine.FocusChange.LOSS_TRANSIENT),
        )
        assertEquals(FocusStateMachine.DemandAction.None, sm.onDemand(true, 3u))
        assertTrue(sm.hasRequest)

        // Stopping all streams releases the held focus request.
        assertEquals(
            FocusStateMachine.DemandAction.Stop(abandonFocus = true),
            sm.onDemand(false, 3u),
        )
        assertFalse(sm.hasRequest)
        assertEquals(FocusMode.SUSPEND, sm.applied)
    }

    @Test
    fun lossAfterTransientUpdatesSuppressedGenerationToLatestStream() {
        val sm = FocusStateMachine()

        assertEquals(FocusStateMachine.DemandAction.RequestFocus(1u), sm.onDemand(true, 1u))
        assertEquals(
            FocusMode.PLAY,
            sm.onRequestResult(1u, FocusStateMachine.RequestOutcome.GRANTED),
        )
        assertEquals(
            FocusStateMachine.ChangeAction(FocusMode.SUSPEND, abandonFocus = false),
            sm.onFocusChange(FocusStateMachine.FocusChange.LOSS_TRANSIENT),
        )
        assertEquals(FocusStateMachine.DemandAction.None, sm.onDemand(true, 2u))
        assertEquals(
            FocusStateMachine.ChangeAction(FocusMode.SUSPEND, abandonFocus = true),
            sm.onFocusChange(FocusStateMachine.FocusChange.LOSS),
        )

        // Generation 2 was active when permanent LOSS arrived, so it remains suppressed.
        assertEquals(FocusStateMachine.DemandAction.None, sm.onDemand(true, 2u))
        assertEquals(FocusStateMachine.DemandAction.RequestFocus(3u), sm.onDemand(true, 3u))
    }
}
