package com.github.asl.process

import android.os.IBinder
import android.os.Parcel
import java.io.FileDescriptor
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Test

class EndpointRegistryTest {
    private class FakeBinder(private val descriptor: String) : IBinder {
        private var alive = true
        private val recipients = mutableListOf<IBinder.DeathRecipient>()

        fun kill() {
            alive = false
            recipients.toList().forEach { it.binderDied() }
        }

        override fun getInterfaceDescriptor(): String = descriptor

        override fun pingBinder(): Boolean = alive

        override fun isBinderAlive(): Boolean = alive

        override fun queryLocalInterface(descriptor: String) = null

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
    fun preservesOrderAcrossRecreationEvictsDeadAndRejectsMismatch() = runBlocking {
        val registry = EndpointRegistry()
        val first = FakeBinder("com.example.Display")
        val second = FakeBinder("com.example.Display")
        val wrong = FakeBinder("com.example.Other")

        assertNull(registry.await("display", 0L))
        registry.register("display", first)
        assertSame(first, registry.await("display", 0L))

        assertThrows(IllegalArgumentException::class.java) {
            registry.register("display", wrong)
        }

        // Activity recreation: new instance registers before old instance unregisters.
        registry.register("display", second)
        assertSame(second, registry.await("display", 0L))
        registry.unregister("display", first)
        assertSame(second, registry.await("display", 0L))

        // Re-registering an existing binder moves it to the tail; death auto-evicts.
        registry.register("display", first)
        assertSame(first, registry.await("display", 0L))
        first.kill()
        assertSame(second, registry.await("display", 0L))

        registry.close()
        assertNull(registry.await("display", 0L))
        assertThrows(IllegalStateException::class.java) {
            registry.register("display", second)
        }
        Unit
    }

    @Test
    fun awaitWaitsUntilRegistrationAndReturnsNullOnTimeout() = runBlocking {
        val registry = EndpointRegistry()
        val late = FakeBinder("com.example.Display")

        assertNull(registry.await("display", 20L))

        val waiter = async { registry.await("display", 2_000L) }
        delay(30.milliseconds)
        registry.register("display", late)
        assertSame(late, waiter.await())

        assertThrows(IllegalArgumentException::class.java) {
            runBlocking { registry.await("display", -1L) }
        }
        Unit
    }
}
