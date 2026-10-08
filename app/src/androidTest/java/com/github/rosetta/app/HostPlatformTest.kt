package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.os.Build
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import androidx.annotation.RequiresApi
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.processes.HostPlatform
import com.github.rosetta.processes.MemoryFiles
import com.github.rosetta.processes.RosettaDatabase
import com.github.rosetta.processes.SandboxManager
import com.github.rosetta.processes.parcel.ProcessState
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.File
import java.util.UUID
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Real isolated probes with controlled delivery at the Android connection boundary. */
class HostPlatformTest {
    @Test fun interruptedWaiterDoesNotCancelSharedProbe() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(gated = true)
        try {
            val first = fixture.resolve()
            fixture.context.awaitDelivery()
            val second = fixture.resolve()
            first.thread.interrupt()
            assertTrue(first.failure() is InterruptedException)
            assertFalse(second.result.isCompleted)
            assertEquals(1, fixture.context.binds.get())
            fixture.context.deliver()
            val selected = second.success()
            assertEquals(selected, fixture.platform.currentBackend())
            fixture.assertRetired()
            assertEquals(selected, fixture.resolve().success())
            assertEquals(1, fixture.context.binds.get())
        } finally {
            fixture.close()
        }
    }

    @Test fun rejectedBindingRetiresReservationAndAllowsRetry() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture()
        try {
            fixture.context.reject = true
            assertTrue(fixture.resolve().failure() is IllegalStateException)
            assertEquals(-1, fixture.platform.currentBackend())
            fixture.assertRetired()
            fixture.context.reject = false
            fixture.resolve().success()
            fixture.assertRetired()
            assertEquals(2, fixture.context.binds.get())
        } finally {
            fixture.close()
        }
    }

    @Test fun unknownProbeErrorDoesNotBecomeFallback() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture()
        try {
            assertTrue(fixture.resolve(marker = false).failure() is IllegalStateException)
            assertEquals(-1, fixture.platform.currentBackend())
            fixture.assertRetired()
            fixture.resolve().success()
            fixture.assertRetired()
            assertEquals(2, fixture.context.binds.get())
        } finally {
            fixture.close()
        }
    }

    @Test fun connectionTimeoutStopsLateProbeWithoutCaching() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(gated = true)
        try {
            val call = fixture.resolve()
            fixture.context.awaitDelivery()
            fixture.awaitStopping()
            assertEquals(-1, fixture.platform.currentBackend())
            fixture.context.deliver()
            assertTrue(call.failure() is kotlinx.coroutines.TimeoutCancellationException)
            fixture.assertRetired()
            fixture.resolve().success()
            fixture.assertRetired()
        } finally {
            fixture.close()
        }
    }

    @Test fun closingScopeStopsLateProbeAndClosesSample() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(gated = true)
        try {
            val sample = fixture.sample(marker = true)
            val call = fixture.resolve(sample)
            fixture.context.awaitDelivery()
            val closing = async { fixture.platform.close() }
            fixture.awaitStopping()
            fixture.context.deliver()
            withTimeout(TEST_TIMEOUT_MS) { closing.await() }
            assertTrue(call.failure() is kotlinx.coroutines.CancellationException)
            fixture.assertRetired()
            assertEquals(-1, fixture.platform.currentBackend())
            assertFalse(sample.fileDescriptor.valid())
        } finally {
            fixture.close()
        }
    }

    private class Call(action: () -> Int) {
        val result = CompletableDeferred<Int>()
        val thread = Thread {
            try {
                result.complete(action())
            } catch (failure: Exception) {
                result.completeExceptionally(failure)
            }
        }.apply { start() }

        suspend fun success(): Int = withTimeout(TEST_TIMEOUT_MS) { result.await() }.also {
            assertTrue(it == HostPlatform.MEMFD || it == HostPlatform.UNLINKED_FILE)
        }

        suspend fun failure(): Throwable {
            val failure = runCatching {
                withTimeout(TEST_TIMEOUT_MS) { result.await() }
            }.exceptionOrNull()
            return requireNotNull(failure) { "Probe unexpectedly succeeded" }
        }
    }

    private class Fixture(gated: Boolean = false) {
        private val app = InstrumentationRegistry.getInstrumentation().targetContext
        private val directory = File(app.cacheDir, "host-platform-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        val context = BindingContext(app, directory, gated)
        private val database = RosettaDatabase.open(context)
        private val manager = SandboxManager(context, database)
        val platform = HostPlatform(context, manager)

        suspend fun resolve(marker: Boolean = true): Call = resolve(sample(marker))

        fun resolve(sample: ParcelFileDescriptor): Call = Call {
            platform.resolveMemoryBackend(sample)
        }

        suspend fun sample(marker: Boolean): ParcelFileDescriptor {
            // A compatible FD reaches the marker check even on API26, where memfd
            // itself is rejected before that check. No successful result is used.
            val file = if (!marker) {
                MemoryFiles(context).createProbeFile()
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                sdkMemfd()
            } else {
                val libc = Native.load("c", LibC::class.java)
                val fd = libc.syscall(MEMFD_CREATE_ARM64, "host-platform-test", MFD_CLOEXEC)
                if (fd < 0) throw ErrnoException("memfd_create", Native.getLastError())
                ParcelFileDescriptor.adoptFd(fd.toInt())
            }
            try {
                Os.ftruncate(file.fileDescriptor, PAGE_BYTES)
                val bytes = byteArrayOf(if (marker) 0x4d else 0, 0)
                assertEquals(bytes.size, Os.pwrite(file.fileDescriptor, bytes, 0, bytes.size, 0))
                return file
            } catch (failure: Exception) {
                file.close()
                throw failure
            }
        }

        @RequiresApi(Build.VERSION_CODES.R)
        private fun sdkMemfd(): ParcelFileDescriptor {
            val source = Os.memfd_create("host-platform-test", OsConstants.MFD_CLOEXEC)
            try {
                return ParcelFileDescriptor.dup(source)
            } finally {
                Os.close(source)
            }
        }

        suspend fun awaitStopping() = withTimeout(TEST_TIMEOUT_MS) {
            while (database.sandboxes().all().singleOrNull()?.state != ProcessState.STOPPING) {
                delay(POLL_MS)
            }
        }

        suspend fun assertRetired() = withTimeout(TEST_TIMEOUT_MS) {
            while (database.sandboxes().all().isNotEmpty()) delay(POLL_MS)
            assertTrue(database.systems().all().isEmpty())
            assertTrue(database.containers().all().isEmpty())
            assertFalse(context.lastBinder?.isBinderAlive == true)
        }

        suspend fun close() {
            platform.close()
            manager.close()
            database.close()
            directory.deleteRecursively()
        }

        private interface LibC : Library {
            fun syscall(number: Long, name: String, flags: Int): Long
        }
    }

    private class BindingContext(base: Context, private val directory: File, gated: Boolean) :
        ContextWrapper(base) {
        val binds = AtomicInteger()
        private val delivered = CompletableDeferred<Unit>()

        @Volatile var reject = false

        @Volatile var lastBinder: IBinder? = null

        @Volatile private var gated = gated

        @Volatile private var held: (() -> Unit)? = null

        @Volatile private var original: ServiceConnection? = null

        @Volatile private var wrapped: ServiceConnection? = null

        override fun getApplicationContext(): Context = this
        override fun getDatabasePath(name: String): File = File(directory, name)
        override fun getCacheDir(): File = File(directory, "cache").apply { mkdirs() }

        override fun bindService(
            intent: Intent,
            connection: ServiceConnection,
            flags: Int,
        ): Boolean {
            binds.incrementAndGet()
            if (reject) return false
            val forwarding = object : ServiceConnection {
                override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                    lastBinder = binder
                    if (gated) {
                        held = { connection.onServiceConnected(name, binder) }
                        delivered.complete(Unit)
                    } else {
                        connection.onServiceConnected(name, binder)
                    }
                }
                override fun onServiceDisconnected(name: ComponentName) {
                    connection.onServiceDisconnected(name)
                }
                override fun onBindingDied(name: ComponentName) = connection.onBindingDied(name)

                @RequiresApi(Build.VERSION_CODES.P)
                override fun onNullBinding(name: ComponentName) = connection.onNullBinding(name)
            }
            original = connection
            wrapped = forwarding
            return super.bindService(intent, forwarding, flags)
        }

        override fun unbindService(connection: ServiceConnection) {
            check(connection === original)
            super.unbindService(requireNotNull(wrapped))
        }

        suspend fun awaitDelivery() = withTimeout(TEST_TIMEOUT_MS) { delivered.await() }

        suspend fun deliver() = withContext(Dispatchers.Main) {
            gated = false
            requireNotNull(held).invoke()
            held = null
        }
    }

    private companion object {
        const val PAGE_BYTES = 4096L
        const val MEMFD_CREATE_ARM64 = 279L
        const val MFD_CLOEXEC = 1
        const val TEST_TIMEOUT_MS = 25_000L
        const val POLL_MS = 10L
    }
}
