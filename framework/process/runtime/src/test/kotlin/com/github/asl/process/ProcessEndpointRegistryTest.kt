package com.github.asl.process

import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import java.io.FileDescriptor
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class ProcessEndpointRegistryTest {
    private class FakeBinder(private val descriptor: String, val tag: String) : IBinder {
        private val recipients = mutableListOf<IBinder.DeathRecipient>()

        @Volatile
        private var alive = true

        fun die() {
            alive = false
            val snapshot = synchronized(recipients) { recipients.toList() }
            snapshot.forEach(IBinder.DeathRecipient::binderDied)
        }

        override fun getInterfaceDescriptor(): String = descriptor

        override fun pingBinder(): Boolean = alive

        override fun isBinderAlive(): Boolean = alive

        override fun queryLocalInterface(descriptor: String): IInterface? = null

        override fun dump(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun dumpAsync(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun transact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean = false

        override fun linkToDeath(recipient: IBinder.DeathRecipient, flags: Int) {
            if (!alive) throw DeadObjectException("already dead")
            synchronized(recipients) { recipients.add(recipient) }
        }

        override fun unlinkToDeath(recipient: IBinder.DeathRecipient, flags: Int): Boolean =
            synchronized(recipients) { recipients.remove(recipient) }
    }

    private val point = ProcessEndpoint(
        id = "demo",
        descriptor = "com.example.Demo",
        asClient = { binder -> (binder as FakeBinder).tag },
        asBinder = { _, _ -> error("unused") },
    )

    @Test
    fun registrationOrderingMismatchRejectionDeathEvictionAndClose() {
        val registry = ProcessEndpointRegistry()
        val first = FakeBinder("com.example.Demo", "first")
        val second = FakeBinder("com.example.Demo", "second")

        registry.register(point.id, first)
        assertEquals("first", registry.find(point))
        assertSame(first, registry.findBinder(point.id))

        val mismatch = runCatching {
            registry.register(point.id, FakeBinder("com.example.Other", "bad"))
        }.exceptionOrNull()
        assertTrue(
            "expected IllegalArgumentException, got $mismatch",
            mismatch is IllegalArgumentException,
        )

        // Activity recreation order: new instance registers before old instance unregisters.
        registry.register(point.id, second)
        registry.unregister(point.id, first)
        assertEquals("second", registry.find(point))

        // Binder death evicts the dead entry automatically.
        second.die()
        assertNull(registry.find(point))
        assertNull(registry.findBinder(point.id))

        registry.register(point.id, first)
        registry.close()
        assertNull(registry.find(point))
        val afterClose = runCatching { registry.register(point.id, first) }.exceptionOrNull()
        assertTrue(
            "expected IllegalStateException, got $afterClose",
            afterClose is IllegalStateException,
        )
    }

    @Test
    fun invokeAwaitsRegistrationAndRetriesOnDeadObject() = runTest {
        val registry = ProcessEndpointRegistry()
        val waiting = async {
            registry.invoke(point, waitTimeout = 2.seconds, callTimeout = 2.seconds) { it }
        }
        delay(20)
        val first = FakeBinder("com.example.Demo", "first")
        registry.register(point.id, first)
        assertEquals("first", waiting.await())

        val second = FakeBinder("com.example.Demo", "second")
        registry.register(point.id, second)
        val result = registry.invoke(point) { tag ->
            if (tag == "second") throw DeadObjectException("died mid-call")
            tag
        }
        assertEquals("first", result)
    }
}
