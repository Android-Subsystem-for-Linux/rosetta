package com.github.asl.rosetta

import android.os.ParcelFileDescriptor
import java.io.IOException
import java.nio.ByteBuffer
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The DevToolsEdge pumps rely on interruptible FileChannel I/O for actual pipe descriptors. */
class FileChannelCancellationTest {
    @Test
    fun blockedReaderCancelsWithItsParent() = runBlocking(Dispatchers.IO) {
        val pipe = ParcelFileDescriptor.createPipe()
        pipe[1].use { peer ->
            ParcelFileDescriptor.AutoCloseInputStream(pipe[0]).use { input ->
                val channel = input.channel
                assertBlockedCancellation(peer) { channel.read(ByteBuffer.allocate(1)) }
            }
        }
    }

    @Test
    fun fullPipeWriterCancelsWithItsParent() = runBlocking(Dispatchers.IO) {
        val pipe = ParcelFileDescriptor.createPipe()
        pipe[0].use { peer ->
            ParcelFileDescriptor.AutoCloseOutputStream(pipe[1]).use { output ->
                val channel = output.channel
                val bytes = ByteBuffer.allocate(2 * 1024 * 1024)
                assertBlockedCancellation(peer) {
                    while (bytes.hasRemaining()) channel.write(bytes)
                }
            }
        }
    }

    private suspend fun assertBlockedCancellation(
        peer: ParcelFileDescriptor,
        operation: () -> Unit,
    ) = coroutineScope {
        val entered = CompletableDeferred<Unit>()
        val parent = launch {
            launch(Dispatchers.IO) {
                try {
                    runInterruptible {
                        entered.complete(Unit)
                        operation()
                    }
                } catch (error: IOException) {
                    currentCoroutineContext().ensureActive()
                    throw error
                }
            }
        }
        try {
            withTimeout(5.seconds) { entered.await() }
            delay(100.milliseconds)
            assertFalse("Pipe operation must still be blocked", parent.isCompleted)
            parent.cancel()
            val completed = withTimeoutOrNull(2.seconds) {
                parent.join()
                true
            } ?: false
            assertTrue("Cancellation must finish before closing the other pipe end", completed)
            assertTrue(parent.isCancelled)
        } finally {
            // Also unblock the test if a platform violates the interruption contract.
            peer.close()
            withContext(NonCancellable) { parent.cancelAndJoin() }
        }
    }
}
