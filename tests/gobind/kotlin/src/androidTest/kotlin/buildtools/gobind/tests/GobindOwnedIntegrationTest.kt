package buildtools.gobind.tests

import androidx.test.ext.junit.runners.AndroidJUnit4
import buildtools.gobind.sample.sample.BytesHost
import buildtools.gobind.sample.sample.RichRecord
import buildtools.gobind.sample.sample.aliasOwnedAsync
import buildtools.gobind.sample.sample.aliasOwnedSync
import buildtools.gobind.sample.sample.asyncFailUTF8
import buildtools.gobind.sample.sample.checksumOwned
import buildtools.gobind.sample.sample.checksumOwnedTwo
import buildtools.gobind.sample.sample.checksumOwnedTwoAsync
import buildtools.gobind.sample.sample.driveAsyncBytesCallback
import buildtools.gobind.sample.sample.driveConcurrentCallbacks
import buildtools.gobind.sample.sample.driveHostRecordAndBox
import buildtools.gobind.sample.sample.driveSyncBytesCallback
import buildtools.gobind.sample.sample.driveSyncCallbackString
import buildtools.gobind.sample.sample.driveSyncVoidNotice
import buildtools.gobind.sample.sample.forceGoGC
import buildtools.gobind.sample.sample.holdOwnedAndChecksumAsync
import buildtools.gobind.sample.sample.liveOwnedPayloadCount
import buildtools.gobind.sample.sample.makeOwnedBytes
import buildtools.gobind.sample.sample.makeOwnedBytesAsync
import buildtools.gobind.sample.sample.makeOwnedBytesOnCancelRace
import buildtools.gobind.sample.sample.newBox
import buildtools.gobind.sample.sample.ownedHoldEntered
import buildtools.gobind.sample.sample.ownedRaceStartedCount
import buildtools.gobind.sample.sample.prepareOwnedHold
import buildtools.gobind.sample.sample.releaseOwnedHold
import buildtools.gobind.sample.sample.resetCounters
import buildtools.gobind.sample.sample.resetOwnedCounters
import buildtools.gobind.sample.samplebase.CombinedHost
import buildtools.gobind.sample.samplebase.MetaRecord
import com.github.asl.foundation.os.QueuedWork
import com.github.asl.gobind.GoException
import com.github.asl.gobind.OwnedNativeBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/**
 * End-to-end Android ART JNA integration tests for `//gobind:owned` (`OwnedNativeBuffer`)
 * bidirectional zero-copy, alias UAF protection, `QueuedWork.queue` thread/TCCL purity, and
 * coalesced event-loop burst stress.
 */
@RunWith(AndroidJUnit4::class)
class GobindOwnedIntegrationTest {
    @Before
    fun setUp() {
        resetCounters()
        resetOwnedCounters()
    }

    @Test
    fun syncAndAsyncOwnedReturnLargePayloadReadOnlyAndCloseReleasesGoPin() = runBlocking {
        // Empty owned return maps cleanly to an empty buffer without pinning.
        makeOwnedBytes(0, 1).use { emptySync ->
            assertEquals(0, emptySync.size)
            assertEquals(0, emptySync.toByteArray().size)
        }
        makeOwnedBytesAsync(0, 2).use { emptyAsync ->
            assertEquals(0, emptyAsync.size)
            assertEquals(0, emptyAsync.toByteArray().size)
        }

        val oneMiB = 1024 * 1024
        val beforeSync = liveOwnedPayloadCount()
        val syncOwned = makeOwnedBytes(oneMiB, 7)
        try {
            assertEquals(oneMiB, syncOwned.size)
            assertThrows(IllegalStateException::class.java) { syncOwned.asWritableBuffer() }
            verifyPattern(syncOwned, seed = 7)
            forceGoGC()
            assertTrue(
                "Go pin must keep slice alive while open",
                liveOwnedPayloadCount() > beforeSync,
            )
        } finally {
            syncOwned.close()
        }
        syncOwned.close() // Idempotent close.
        assertThrows(IllegalStateException::class.java) { syncOwned.asReadOnlyBuffer() }
        assertTrue("close() must release Go pin", awaitOwnedCountAtMost(beforeSync))

        val beforeAsync = liveOwnedPayloadCount()
        val asyncOwned = makeOwnedBytesAsync(oneMiB, 19)
        try {
            assertEquals(oneMiB, asyncOwned.size)
            assertThrows(IllegalStateException::class.java) { asyncOwned.asWritableBuffer() }
            verifyPattern(asyncOwned, seed = 19)
            forceGoGC()
            assertTrue("Go pin must keep async slice alive", liveOwnedPayloadCount() > beforeAsync)
        } finally {
            asyncOwned.close()
        }
        assertTrue("async owned close() must release Go pin", awaitOwnedCountAtMost(beforeAsync))

        // Object method returning owned buffer + consuming owned buffer async.
        newBox("owned-box", 5L).use { box ->
            box.ownedSnapshot(4096).use { snap ->
                assertEquals(4096, snap.size)
                verifyPattern(snap, seed = 5)
                assertEquals(4101L, box.addOwnedLengthAsync(snap))
            }
        }
    }

    @Test
    fun ownedReturnCancellationRaceReleasesLeakedGoPin() = runBlocking {
        val before = liveOwnedPayloadCount()
        val job = launch {
            makeOwnedBytesOnCancelRace(128 * 1024).close()
        }
        repeat(80) {
            if (ownedRaceStartedCount() >= 1L) return@repeat
            delay(10.milliseconds)
        }
        assertTrue("Go must enter MakeOwnedBytesOnCancelRace", ownedRaceStartedCount() >= 1L)
        job.cancel()
        job.join()

        assertTrue(
            "Cancellation race must close leaked OwnedNativeBuffer and release Go pin",
            awaitOwnedCountAtMost(before),
        )
    }

    // Required to verify SystemCleaner fallback releases leaked Go-pinned OwnedNativeBuffer on GC.
    @Test
    @Suppress("ExplicitGarbageCollectionCall")
    fun ownedReturnGcCleanerFallbackReleasesGoPin() = runBlocking {
        val before = liveOwnedPayloadCount()
        allocateUnclosedOwnedBuffer()
        var reclaimed = false
        repeat(50) {
            System.gc()
            forceGoGC()
            if (liveOwnedPayloadCount() <= before) {
                reclaimed = true
                return@repeat
            }
            delay(25.milliseconds)
        }
        assertTrue("expected GC Cleaner to release leaked OwnedNativeBuffer Go pin", reclaimed)
    }

    private fun allocateUnclosedOwnedBuffer() {
        val leaked = makeOwnedBytes(64 * 1024, 11)
        assertEquals(64 * 1024, leaked.size)
    }

    @Test
    fun syncAndAsyncOwnedParamsAndEarlyCloseKeepAlive() = runBlocking {
        val payload = ByteArray(256 * 1024) { i -> ((i * 31 + 7) and 0xFF).toByte() }
        val expectedChecksum = fnv1a64(payload)

        // Empty OwnedNativeBuffer passes cleanly without native allocation.
        assertEquals(fnv1a64(ByteArray(0)), checksumOwned(OwnedNativeBuffer.empty()))

        OwnedNativeBuffer.allocate(payload.size).use { buf ->
            buf.asWritableBuffer().put(payload)
            assertEquals(expectedChecksum, checksumOwned(buf))
        }

        // Multi-param sync and async, including closed second param releasing first borrow.
        val payloadB = ByteArray(8192) { i -> ((i xor 0xA5) and 0xFF).toByte() }
        val expectedTwo = expectedChecksum xor (fnv1a64(payloadB) shl 1)
        OwnedNativeBuffer.allocate(payload.size).use { a ->
            a.asWritableBuffer().put(payload)
            OwnedNativeBuffer.allocate(payloadB.size).use { b ->
                b.asWritableBuffer().put(payloadB)
                assertEquals(expectedTwo, checksumOwnedTwo(a, b))
                assertEquals(expectedTwo, checksumOwnedTwoAsync(a, b))
            }
            val closed = OwnedNativeBuffer.allocate(16)
            closed.close()
            assertThrows(IllegalStateException::class.java) { checksumOwnedTwo(a, closed) }
            val asyncClosedErr = runCatching { checksumOwnedTwoAsync(a, closed) }.exceptionOrNull()
            assertTrue(asyncClosedErr is IllegalStateException)
            // Buffer `a` must still be valid and closeable cleanly after rollback.
            assertEquals(expectedChecksum, checksumOwned(a))
        }

        // Async early-close keep-alive: caller closes buffer while Go is still holding it.
        prepareOwnedHold()
        val earlyCloseBuf = OwnedNativeBuffer.allocate(payload.size)
        earlyCloseBuf.asWritableBuffer().put(payload)
        val deferred = async(Dispatchers.Default) {
            holdOwnedAndChecksumAsync(earlyCloseBuf)
        }
        try {
            repeat(80) {
                if (ownedHoldEntered()) return@repeat
                delay(10.milliseconds)
            }
            assertTrue("Go must be parked inside HoldOwnedAndChecksumAsync", ownedHoldEntered())
            earlyCloseBuf.close()
            assertThrows(IllegalStateException::class.java) { earlyCloseBuf.asReadOnlyBuffer() }
        } finally {
            releaseOwnedHold()
        }
        assertEquals(expectedChecksum, deferred.await())
    }

    @Test
    fun aliasOwnedReturnClonesWhenReturningBorrowedSlice() = runBlocking {
        val size = 4096
        val offset = 128
        val original = ByteArray(size) { i -> ((i * 13 + 5) and 0xFF).toByte() }
        val expectedSlice = original.copyOfRange(offset, size)

        // Sync alias (both sub-slice offset > 0 and full-slice offset = 0).
        val syncSrc = OwnedNativeBuffer.allocate(size)
        syncSrc.asWritableBuffer().put(original)
        val syncFull = aliasOwnedSync(syncSrc, 0)
        val syncSub = aliasOwnedSync(syncSrc, offset)
        syncSrc.asWritableBuffer().put(ByteArray(size) { 0xFF.toByte() })
        syncSrc.close()
        try {
            assertArrayEquals(original, syncFull.toByteArray())
            assertArrayEquals(expectedSlice, syncSub.toByteArray())
        } finally {
            syncFull.close()
            syncSub.close()
        }

        // Async alias protection.
        val asyncSrc = OwnedNativeBuffer.allocate(size)
        asyncSrc.asWritableBuffer().put(original)
        val asyncSub = aliasOwnedAsync(asyncSrc, offset)
        asyncSrc.asWritableBuffer().put(ByteArray(size) { 0xEE.toByte() })
        asyncSrc.close()
        try {
            assertArrayEquals(expectedSlice, asyncSub.toByteArray())
        } finally {
            asyncSub.close()
        }
    }

    @Test
    fun bytesCallbackSyncAndAsyncRoundTrip() = runBlocking {
        val bytesHost = object : BytesHost {
            override fun syncEchoBytes(data: ByteArray): ByteArray =
                ByteArray(data.size) { i -> (data[i].toInt() xor 0x3C).toByte() }

            override suspend fun asyncEchoBytes(data: ByteArray): ByteArray =
                ByteArray(data.size) { i -> (data[i].toInt() xor 0xC3).toByte() }
        }
        assertArrayEquals(ByteArray(0), driveSyncBytesCallback(bytesHost, ByteArray(0)))
        assertArrayEquals(ByteArray(0), driveAsyncBytesCallback(bytesHost, ByteArray(0)))

        val payload = ByteArray(16 * 1024) { i -> (i and 0xFF).toByte() }
        val wantSync = ByteArray(payload.size) { i -> ((i and 0xFF) xor 0x3C).toByte() }
        val wantAsync = ByteArray(payload.size) { i -> ((i and 0xFF) xor 0xC3).toByte() }
        assertArrayEquals(wantSync, driveSyncBytesCallback(bytesHost, payload))
        assertArrayEquals(wantAsync, driveAsyncBytesCallback(bytesHost, payload))
    }

    @Test
    fun threadPurityNonNullTcclAndZeroExtraThreads() = runBlocking {
        val syncNoticeChecked = AtomicBoolean(false)
        val syncStringChecked = AtomicBoolean(false)
        val asyncRecordChecked = AtomicBoolean(false)
        val host = StubHost(
            onVoidNotice = {
                assertPureAndroidThread("syncVoidNotice")
                syncNoticeChecked.set(true)
            },
            onReturnString = { size ->
                assertPureAndroidThread("syncReturnString")
                syncStringChecked.set(true)
                "z".repeat(size)
            },
            onRecord = { rec ->
                assertPureAndroidThread("asyncRoundTripRecord")
                asyncRecordChecked.set(true)
                rec
            },
        )

        driveSyncVoidNotice(host, "purity")
        assertEquals("zzzz", driveSyncCallbackString(host, 4))
        newBox("purity-box", 1L).use { box ->
            val rec = RichRecord(MetaRecord("t", 1u), byteArrayOf(1, 2), 1u, 1uL)
            driveHostRecordAndBox(host, rec, box)
            withContext(Dispatchers.Unconfined) {
                assertEquals(2L, box.addAsync(1L))
                assertPureAndroidThread("unconfined-ok-resume")
            }
            withContext(Dispatchers.Unconfined) {
                val err = runCatching { asyncFailUTF8() }.exceptionOrNull()
                assertTrue(err is GoException)
                assertPureAndroidThread("unconfined-err-resume")
            }
        }
        assertTrue(syncNoticeChecked.get())
        assertTrue(syncStringChecked.get())
        assertTrue(asyncRecordChecked.get())

        val strayGobindThreads = Thread.getAllStackTraces().keys
            .filter { it.name.startsWith("gobind-cb") || it.name.startsWith("gobind-event-loop") }
        assertTrue(
            "Expected zero gobind-cb/gobind-event-loop threads, found $strayGobindThreads",
            strayGobindThreads.isEmpty(),
        )
    }

    @Test
    fun burstStressCoalescedWakeupZeroLossAndNoDeadlock() = runBlocking {
        // 64 Go goroutines x 100 iterations = 6,400 sync + 6,400 async callbacks (12,800 events).
        val tagCount = AtomicInteger(0)
        val combined = object : CombinedHost {
            override suspend fun readLabel(key: String): String = "label:$key"

            override fun writeTag(tag: String) {
                if (tag.isNotEmpty()) {
                    tagCount.incrementAndGet()
                }
            }
        }
        val completedCallbacks = driveConcurrentCallbacks(combined, workers = 64, iters = 100)
        assertEquals(6_400L, completedCallbacks)
        assertEquals(6_400, tagCount.get())

        // 5,000 concurrent Kotlin->Go async calls bursting EV_GO_DONE completions.
        newBox("burst-box", 0L).use { box ->
            val burstCount = 5_000
            val results = withContext(Dispatchers.Default) {
                List(burstCount) { async { box.addAsync(1L) } }.awaitAll()
            }
            assertEquals(burstCount, results.size)
            assertEquals(burstCount.toLong(), box.value())
        }
    }

    private fun verifyPattern(owned: OwnedNativeBuffer, seed: Int) {
        val view = owned.asReadOnlyBuffer()
        assertTrue(view.isReadOnly)
        assertEquals(owned.size, view.remaining())
        for (i in 0 until owned.size) {
            val want = ((i + seed) and 0xFF).toByte()
            val got = view.get(i)
            if (got != want) {
                assertEquals("byte mismatch at $i", want, got)
            }
        }
    }

    private suspend fun awaitOwnedCountAtMost(limit: Long): Boolean {
        repeat(60) {
            forceGoGC()
            if (liveOwnedPayloadCount() <= limit) return true
            delay(20.milliseconds)
        }
        return false
    }

    private fun assertPureAndroidThread(label: String) {
        val thread = Thread.currentThread()
        assertNotEquals(
            "$label must not execute on QueuedWork thread",
            QueuedWork.looper.thread,
            thread,
        )
        assertFalse("$label ran on legacy gobind-cb thread", thread.name.startsWith("gobind-cb"))
        assertNotNull(
            "$label had null contextClassLoader on ${thread.name}",
            thread.contextClassLoader,
        )
    }

    private fun fnv1a64(data: ByteArray): ULong {
        var sum = 14695981039346656037uL
        for (b in data) {
            sum = sum xor (b.toUByte().toULong())
            sum *= 1099511628211uL
        }
        return sum
    }
}
