package com.github.asl.process

import android.content.pm.ServiceInfo
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import java.io.FileDescriptor
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class SupervisorFgsControllerTest {
    private class FakeBinder : IBinder {
        private val recipients = mutableListOf<IBinder.DeathRecipient>()

        fun die() {
            val snapshot = recipients.toList()
            recipients.clear()
            snapshot.forEach { it.binderDied() }
        }

        override fun getInterfaceDescriptor(): String = "fake"

        override fun pingBinder(): Boolean = true

        override fun isBinderAlive(): Boolean = true

        override fun queryLocalInterface(descriptor: String): IInterface? = null

        override fun dump(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun dumpAsync(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun transact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean = false

        override fun linkToDeath(recipient: IBinder.DeathRecipient, flags: Int) {
            recipients += recipient
        }

        override fun unlinkToDeath(recipient: IBinder.DeathRecipient, flags: Int): Boolean =
            recipients.remove(recipient)
    }

    @Test
    fun ensureForegroundPreservesActiveAndGraceCapabilities() = runTest {
        val applied = mutableListOf<Int>()
        val allowed = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE or
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        val controller = SupervisorFgsController(
            scope = this,
            allowedMask = allowed,
            applyForeground = { mask ->
                applied += mask
                true
            },
            graceDuration = 5.seconds,
        )
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val micToken = FakeBinder()
        controller.ensureForeground()
        assertEquals(listOf(0), applied)

        assertTrue(controller.acquire(micToken, mic))
        assertEquals(listOf(0, mic), applied)

        // Subsequent onStartCommand must preserve active lease.
        controller.ensureForeground()
        assertEquals(listOf(0, mic, mic), applied)

        // Release enters 5-second grace window without immediate downgrade.
        controller.release(micToken)
        controller.ensureForeground()
        assertEquals(listOf(0, mic, mic, mic), applied)

        // Re-acquiring inside grace window reuses elevated type without re-promotion.
        advanceTimeBy(3.seconds)
        runCurrent()
        val micToken2 = FakeBinder()
        assertTrue(controller.acquire(micToken2, mic))
        assertEquals(4, applied.size)

        // After releasing and letting grace expire, FGS downgrades cleanly to base (0).
        controller.release(micToken2)
        advanceTimeBy(5.seconds)
        runCurrent()
        assertEquals(0, applied.last())
        controller.close()
    }

    @Test
    fun failedPromotionRollsBackLeaseAndDoesNotPolluteMask() = runTest {
        val applied = mutableListOf<Int>()
        val cam = ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
        var rejectCamera = true
        val controller = SupervisorFgsController(
            scope = this,
            allowedMask = cam,
            applyForeground = { mask ->
                if (rejectCamera && (mask and cam) != 0) {
                    false
                } else {
                    applied += mask
                    true
                }
            },
        )
        controller.ensureForeground()
        val camToken = FakeBinder()
        assertFalse(controller.acquire(camToken, cam))
        controller.ensureForeground()
        assertEquals(listOf(0, 0), applied)

        rejectCamera = false
        assertTrue(controller.acquire(camToken, cam))
        assertEquals(cam, applied.last())

        // Process death releases the lease and triggers grace downgrade.
        camToken.die()
        advanceTimeBy(5.seconds)
        runCurrent()
        assertEquals(0, applied.last())
        controller.close()
    }

    @Test(expected = IllegalArgumentException::class)
    fun rejectsUndeclaredCapabilityBits() = runTest {
        val controller = SupervisorFgsController(
            scope = this,
            allowedMask = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE,
            applyForeground = { true },
        )
        controller.acquire(FakeBinder(), ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA)
    }
}
