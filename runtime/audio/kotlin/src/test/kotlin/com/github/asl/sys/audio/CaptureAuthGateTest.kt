package com.github.asl.sys.audio

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CaptureAuthGateTest {
    @Test
    fun revocationBeforeAuthorizeNeverOverwritesCaptureAuthToTrue() {
        val applied = ArrayList<Boolean>()
        val gate = AudioSession.CaptureAuthGate { applied.add(it) }
        val token = AudioSession.CaptureLeaseToken()

        // FGS callback fires before tryAuthorize finishes binding the lease.
        gate.onRevoked(token)
        assertFalse(gate.tryAuthorize(token) { true })
        gate.onActorRevoked(token)

        assertTrue(applied.isNotEmpty())
        assertTrue(applied.all { !it })
        assertFalse(applied.last())
    }

    @Test
    fun revocationAfterAuthorizeClearsActiveLeaseAndRejectsReaffirm() {
        val applied = ArrayList<Boolean>()
        val gate = AudioSession.CaptureAuthGate { applied.add(it) }
        val first = AudioSession.CaptureLeaseToken()

        assertTrue(gate.tryAuthorize(first) { true })
        assertEquals(listOf(true), applied)

        gate.onRevoked(first)
        assertEquals(listOf(true, false), applied)
        // A queued Demand(true) processed before Revoked must not re-authorize the revoked lease.
        assertFalse(gate.reaffirmIfActive(first))
        assertEquals(listOf(true, false), applied)

        // A freshly acquired lease succeeds and is unaffected by stale revocations of the first.
        val second = AudioSession.CaptureLeaseToken()
        assertTrue(gate.tryAuthorize(second) { true })
        gate.onRevoked(first)
        gate.onActorRevoked(first)
        assertEquals(listOf(true, false, true), applied)
        assertTrue(gate.reaffirmIfActive(second))
    }
}
