package buildtools.gobind.tests

import buildtools.gobind.sample.sample.Box
import buildtools.gobind.sample.sample.ExecSession
import buildtools.gobind.sample.sample.ExecSessionListener
import buildtools.gobind.sample.sample.Host
import buildtools.gobind.sample.sample.RichRecord
import buildtools.gobind.sample.sample.SliceHost
import buildtools.gobind.sample.sample.SliceTreeRecord
import buildtools.gobind.sample.sample.StreamDescriptors
import buildtools.gobind.sample.sample.asyncFailUTF8
import buildtools.gobind.sample.sample.asyncInternalTimeout
import buildtools.gobind.sample.sample.asyncPanic
import buildtools.gobind.sample.sample.awaitCancelFromKotlin
import buildtools.gobind.sample.sample.driveAsyncSliceCallback
import buildtools.gobind.sample.sample.driveCancelRacePreservesSuccess
import buildtools.gobind.sample.sample.driveCancelWaitsForFinally
import buildtools.gobind.sample.sample.driveConcurrentCallbacks
import buildtools.gobind.sample.sample.driveHostExec
import buildtools.gobind.sample.sample.driveHostRecordAndBox
import buildtools.gobind.sample.sample.drivePreCanceledHold
import buildtools.gobind.sample.sample.driveSyncCallbackString
import buildtools.gobind.sample.sample.driveSyncEchoBoxFailureReleasesHandle
import buildtools.gobind.sample.sample.driveSyncReentrant
import buildtools.gobind.sample.sample.driveSyncSliceCallback
import buildtools.gobind.sample.sample.driveSyncVoidNotice
import buildtools.gobind.sample.sample.driveThrowBeforeSuspend
import buildtools.gobind.sample.sample.driveTwoIfacesAndBox
import buildtools.gobind.sample.sample.echoBytes
import buildtools.gobind.sample.sample.echoBytesAsync
import buildtools.gobind.sample.sample.finallyCompletedBeforeGoReturned
import buildtools.gobind.sample.sample.forceGoGC
import buildtools.gobind.sample.sample.liveBoxCount
import buildtools.gobind.sample.sample.makeStreamDescriptors
import buildtools.gobind.sample.sample.newBox
import buildtools.gobind.sample.sample.newNilBox
import buildtools.gobind.sample.sample.preCancelEntryCount
import buildtools.gobind.sample.sample.primitivesEcho
import buildtools.gobind.sample.sample.resetCounters
import buildtools.gobind.sample.sample.roundTripRecord
import buildtools.gobind.sample.sample.roundTripRecordAsync
import buildtools.gobind.sample.sample.roundTripSliceTree
import buildtools.gobind.sample.sample.roundTripSliceTreeAsync
import buildtools.gobind.sample.sample.syncFailUTF8
import buildtools.gobind.sample.sample.syncPanic
import buildtools.gobind.sample.sample.syncStringOfSize
import buildtools.gobind.sample.sample.transformDirect
import buildtools.gobind.sample.samplebase.CombinedHost
import buildtools.gobind.sample.samplebase.MetaRecord
import com.github.asl.gobind.GoBufferReader
import com.github.asl.gobind.GoCallFrame
import com.github.asl.gobind.GoException
import com.github.asl.gobind.GoRuntime
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/** End-to-end JVM <-> Go c-shared JNA integration test covering all 13 gobind v2 scenarios. */
class GobindJnaIntegrationTest {
    @Before
    fun setUp() {
        resetCounters()
    }

    @Test
    fun primitivesAndLosslessUtf8Strings() {
        val text = "hello\u0000🚀日本語"
        val out = primitivesEcho(
            b = true,
            i32 = -42,
            i64 = -9_000_000_000L,
            u32 = 3_000_000_000u,
            u64 = 18_000_000_000_000_000_000uL,
            f32 = 3.25f,
            f64 = 2.125,
            s = text,
        )
        assertEquals(
            "true|-42|-9000000000|3000000000|18000000000000000000|3.25|2.125|$text",
            out,
        )
        val empty = primitivesEcho(false, 0, 0L, 0u, 0uL, 0f, 0.0, "")
        assertEquals("false|0|0|0|0|0.00|0.000|", empty)
    }

    @Test
    fun byteArraysNonNullEmptyAndLargeAsyncRoundTrip() = runBlocking {
        // Go nil []byte strictly maps to non-null ByteArray(0).
        val emptySync = echoBytes(ByteArray(0))
        assertEquals(0, emptySync.size)
        val emptyAsync = echoBytesAsync(ByteArray(0))
        assertEquals(0, emptyAsync.size)

        val large = ByteArray(256 * 1024) { i -> (i and 0xFF).toByte() }
        val expected = ByteArray(large.size) { i -> ((i and 0xFF) xor 0x5A).toByte() }
        assertArrayEquals(expected, echoBytes(large))
        assertArrayEquals(expected, echoBytesAsync(large))
    }

    @Test
    fun directByteBufferZeroCopyAndValidation() {
        // Non-zero position/limit slice mutated in-place by Go unsafe.Slice.
        val buf = ByteBuffer.allocateDirect(16)
        for (i in 0 until 16) {
            buf.put(i, i.toByte())
        }
        buf.position(4)
        buf.limit(10)
        val n = transformDirect(buf, 0xFFu, "ok")
        assertEquals(6, n)
        buf.clear()
        for (i in 0 until 16) {
            val expected = if (i in 4 until 10) (i xor 0xFF).toByte() else i.toByte()
            assertEquals("byte at $i", expected, buf.get(i))
        }

        // Zero-capacity DirectByteBuffer (allocateDirect(0)) succeeds cleanly.
        val zeroCap = ByteBuffer.allocateDirect(0)
        assertEquals(0, transformDirect(zeroCap, 0xAAu, "ok"))

        // Error path with UTF-8 message.
        val err = assertThrows(GoException::class.java) {
            transformDirect(buf, 0x01u, "fail")
        }
        assertEquals("direct failed 🚀", err.message)

        // Reject heap ByteBuffer and read-only DirectByteBuffer.
        assertThrows(IllegalArgumentException::class.java) {
            transformDirect(ByteBuffer.allocate(8), 1u, "ok")
        }
        assertThrows(IllegalArgumentException::class.java) {
            transformDirect(ByteBuffer.allocateDirect(8).asReadOnlyBuffer(), 1u, "ok")
        }
    }

    @Test
    fun podRecordsBidirectionalSyncAndAsync() = runBlocking {
        val sd = makeStreamDescriptors(11, 12, 64, 4096)
        assertEquals(StreamDescriptors(11, 12, 64, 4096), sd)
        assertEquals(11, sd.memoryFD)
        assertEquals(12, sd.controlFD)

        val input = RichRecord(
            meta = MetaRecord(label = "meta-🚀\u0000x", version = 7u),
            payload = byteArrayOf(1, 2, 3, 4),
            flags = 0x8000_0001u,
            seq = 12_000_000_000_000uL,
        )
        val want = RichRecord(
            meta = MetaRecord(label = "meta-🚀\u0000x", version = 8u),
            payload = byteArrayOf(1, 2, 3, 4),
            flags = 0x8000_0002u,
            seq = 12_000_000_000_010uL,
        )
        assertEquals(want, roundTripRecord(input))
        assertEquals(want, roundTripRecordAsync(input))
        assertEquals(want.hashCode(), roundTripRecord(input).hashCode())
    }

    // Required to verify Cleaner releases Go handles on GC.
    @Test
    @Suppress("ExplicitGarbageCollectionCall")
    fun handleLifecycleCloseNilAndGcCleanup() = runBlocking {
        newBox("alpha", 10L).use { box ->
            assertEquals("gobind-v2-jna", box.cpuFeatures())
            assertEquals("linux/arm64", box.syscallCompatibility("linux", "arm64"))
            assertEquals(10L, box.value())
            assertEquals(15L, box.addAsync(5L))
            box.close()
            box.close() // Idempotent close.
            assertThrows(GoException::class.java) { box.value() }
        }

        // Nil handle return maps cleanly to GoException.
        val nilErr = assertThrows(GoException::class.java) { newNilBox() }
        assertTrue(nilErr.message.orEmpty().contains("nil handle"))

        // Unclosed handle released by JVM Cleaner -> Go handleTable delete -> Go GC AddCleanup.
        val before = liveBoxCount()
        allocateUnclosedBox()
        var reclaimed = false
        repeat(40) {
            System.gc()
            forceGoGC()
            if (liveBoxCount() <= before) {
                reclaimed = true
                return@repeat
            }
            delay(25.milliseconds)
        }
        assertTrue("expected GC Cleaner to release unclosed Box handle", reclaimed)
    }

    private fun allocateUnclosedBox() {
        val box = newBox("leaked-for-gc", 99L)
        assertEquals(99L, box.value())
    }

    @Test
    fun panicsErrorsAndInternalTimeoutClassification() = runBlocking {
        val syncErr = assertThrows(GoException::class.java) { syncPanic() }
        assertTrue(syncErr.message.orEmpty().contains("sync boom 💥"))

        val asyncErr = runCatching { asyncPanic() }.exceptionOrNull()
        assertTrue("expected GoException, got $asyncErr", asyncErr is GoException)
        assertTrue(asyncErr?.message.orEmpty().contains("async boom 💥"))

        val utf8Err = runCatching { asyncFailUTF8() }.exceptionOrNull()
        assertTrue(utf8Err is GoException)
        assertEquals("broken pipe 🚀\u0000tail", utf8Err?.message)

        val syncUtf8Err = assertThrows(GoException::class.java) { syncFailUTF8() }
        assertEquals("sync pipe 🚀\u0000tail", syncUtf8Err.message)

        // Internal Go context.DeadlineExceeded must remain GoException, NOT CancellationException.
        val timeoutErr = runCatching { asyncInternalTimeout() }.exceptionOrNull()
        assertTrue("expected GoException, got $timeoutErr", timeoutErr is GoException)
    }

    @Test
    fun kotlinCancellationPropagatesAndEntersUnconditionally() = runBlocking {
        // Active cancellation.
        val job = launch {
            awaitCancelFromKotlin()
        }
        repeat(40) {
            if (preCancelEntryCount() >= 1L) return@repeat
            delay(10.milliseconds)
        }
        assertTrue(preCancelEntryCount() >= 1L)
        job.cancel()
        job.join()

        // Pre-canceled coroutine still enters Go unconditionally (FD ownership invariant).
        val beforeEntries = preCancelEntryCount()
        val preCanceled = CompletableDeferred<Throwable?>()
        val parent = launch {
            cancel("pre-canceled")
            val caught = runCatching { awaitCancelFromKotlin() }.exceptionOrNull()
            preCanceled.complete(caught)
        }
        parent.join()
        assertTrue(preCanceled.await() is CancellationException)
        repeat(40) {
            if (preCancelEntryCount() > beforeEntries) return@repeat
            delay(10.milliseconds)
        }
        assertTrue("pre-canceled call must still enter Go", preCancelEntryCount() > beforeEntries)
    }

    @Test
    fun bidirectionalInterfacesAndHandleCallbacks() = runBlocking {
        val signaled = AtomicLong(0L)
        val listenerDesc = AtomicBoolean(false)
        val host = StubHost(
            onExec = { cmd, listener ->
                assertEquals("echo hi", cmd)
                if (listener.describe() == "go-listener-🚀") {
                    listenerDesc.set(true)
                }
                object : ExecSession {
                    override fun signal(sig: Long) {
                        signaled.set(sig)
                    }

                    override suspend fun waitExit(): Long {
                        delay(10.milliseconds)
                        listener.onExit(7L)
                        return 42L
                    }
                }
            },
            onRecord = { rec ->
                rec.copy(flags = rec.flags + 5u, payload = rec.payload.reversedArray())
            },
            onBox = { box -> box },
        )

        val combined = driveHostExec(host, "echo hi")
        assertEquals(4207L, combined)
        assertEquals(15L, signaled.get())
        assertTrue(listenerDesc.get())

        val box = newBox("cb-box", 33L)
        val rec = RichRecord(
            meta = MetaRecord("cb", 1u),
            payload = byteArrayOf(10, 20, 30),
            flags = 10u,
            seq = 100uL,
        )
        val out = driveHostRecordAndBox(host, rec, box)
        assertEquals(15u, out.flags)
        assertArrayEquals(byteArrayOf(30, 20, 10), out.payload)
        assertEquals(133uL, out.seq)
        box.close()
    }

    @Test
    fun goCancelWaitsForFinallyAndPreservesCancelRaceSuccess() = runBlocking {
        val preludeRan = AtomicBoolean(false)
        val callbackThreadName = AtomicReference<String>()
        val host = StubHost(
            onHold = { token ->
                preludeRan.set(token == "fd-token")
                callbackThreadName.set(Thread.currentThread().name)
                try {
                    withContext(Dispatchers.IO) {
                        assertFalse(
                            "Async callback withContext(Dispatchers.IO) must not run on gobind-cb",
                            Thread.currentThread().name.startsWith("gobind-cb"),
                        )
                        delay(10.seconds)
                    }
                    1L
                } finally {
                    withContext(NonCancellable) {
                        delay(40.milliseconds)
                        buildtools.gobind.sample.sample.markFinallyDone()
                    }
                }
            },
            onRaceSuccess = {
                // Ignores cancellation delay briefly and still returns a live value during cancel race.
                withContext(NonCancellable) {
                    delay(50.milliseconds)
                    777L
                }
            },
            onThrowBeforeSuspend = {
                throw IllegalStateException("sync prelude boom")
            },
        )

        val cancelErr = runCatching { driveCancelWaitsForFinally(host, 20L) }.exceptionOrNull()
        assertTrue("expected GoException/deadline error, got $cancelErr", cancelErr != null)
        assertTrue("ATOMIC prelude must execute", preludeRan.get())
        assertFalse(
            "Async callback must execute off gobind-cb thread, ran on ${callbackThreadName.get()}",
            callbackThreadName.get().orEmpty().startsWith("gobind-cb"),
        )
        assertTrue(
            "Go must wait for Kotlin finally to complete before returning",
            finallyCompletedBeforeGoReturned(),
        )

        val raced = driveCancelRacePreservesSuccess(host)
        assertEquals(777L, raced)

        val preludeErr = runCatching { driveThrowBeforeSuspend(host) }.exceptionOrNull()
        assertTrue(preludeErr is GoException)
        assertTrue(preludeErr?.message.orEmpty().contains("sync prelude boom"))
    }

    @Test
    fun asyncCallbackRunsOffGoThreadAndHonorsPreCancellation() = runBlocking {
        val preludeRan = AtomicBoolean(false)
        val callbackThreadName = AtomicReference<String>()
        val host = StubHost(
            onHold = { token ->
                preludeRan.set(token == "fd-token")
                callbackThreadName.set(Thread.currentThread().name)
                try {
                    delay(10.seconds)
                    1L
                } finally {
                    withContext(NonCancellable) {
                        delay(20.milliseconds)
                        buildtools.gobind.sample.sample.markFinallyDone()
                    }
                }
            },
        )
        val preCanceledErr = runCatching { drivePreCanceledHold(host) }.exceptionOrNull()
        assertTrue("expected cancellation error, got $preCanceledErr", preCanceledErr != null)
        assertTrue("pre-canceled ATOMIC prelude must execute", preludeRan.get())
        assertFalse(
            "pre-canceled callback must run off gobind-cb, ran on ${callbackThreadName.get()}",
            callbackThreadName.get().orEmpty().startsWith("gobind-cb"),
        )
        assertTrue(
            "Go must wait for pre-canceled Kotlin finally before returning",
            finallyCompletedBeforeGoReturned(),
        )
    }

    @Test
    fun syncCallbackFailureReleasesGoHandleTableEntry() = runBlocking {
        val failingHost = StubHost(
            onBox = { throw IllegalStateException("reject box") },
        )
        val before = liveBoxCount()
        val err = assertThrows(GoException::class.java) {
            driveSyncEchoBoxFailureReleasesHandle(failingHost)
        }
        assertTrue(err.message.orEmpty().contains("reject box"))
        // ReleaseHandle runs immediately on failure, so Go GC collects the Box without JVM GC.
        var reclaimed = false
        repeat(40) {
            forceGoGC()
            if (liveBoxCount() <= before) {
                reclaimed = true
                return@repeat
            }
            delay(25.milliseconds)
        }
        assertTrue("expected failed Go->Kotlin sync callback to release Go handle", reclaimed)
    }

    @Test
    fun embeddedCrossPackageInterfacesAndHighConcurrency() = runBlocking {
        val writes = AtomicInteger(0)
        val combined = object : CombinedHost {
            override suspend fun readLabel(key: String): String {
                delay(1.milliseconds)
                return "label:$key"
            }

            override fun writeTag(tag: String) {
                if (tag.isNotEmpty()) {
                    writes.incrementAndGet()
                }
            }
        }

        val completed = driveConcurrentCallbacks(combined, workers = 16, iters = 50)
        assertEquals(800L, completed)
        assertEquals(800, writes.get())
    }

    @Test
    fun loadingSecondDifferentLibraryInSameProcessIsRejected() {
        assertEquals("gobind_sample", GoRuntime.loadedLibraryName())
        assertThrows(IllegalStateException::class.java) {
            GoRuntime.load("another_go_library")
        }
    }

    @Test
    fun frameInlineBoundaryAndOverflowRoundTripBothDirections() = runBlocking {
        val inlineMax = GoCallFrame.INLINE_CAP
        val host = StubHost(
            onReturnString = { size -> "x".repeat(size) },
        )
        for (size in listOf(0, 1, inlineMax, inlineMax + 1, 16 * 1024)) {
            val expected = "a".repeat(size)
            assertEquals(expected, syncStringOfSize(size))

            val bytes = ByteArray(size) { (it and 0xFF).toByte() }
            val expectedBytes = ByteArray(size) { ((it and 0xFF) xor 0x5A).toByte() }
            assertArrayEquals(expectedBytes, echoBytes(bytes))
            assertArrayEquals(expectedBytes, echoBytesAsync(bytes))

            assertEquals("x".repeat(size), driveSyncCallbackString(host, size))
        }
    }

    @Test
    fun sameThreadReentrantSyncCallsPreserveFrames() {
        val host = object : StubHost() {
            override fun syncReentrantStep(depth: Int): Long = driveSyncReentrant(this, depth)
        }
        // depth=5 -> 1 + 1 + 2 + 3 + 4 + 5 = 16 across 6 nested Kotlin<->Go sync frames.
        assertEquals(16L, driveSyncReentrant(host, 5))
    }

    @Test
    fun syncNoErrorCallbackExceptionPropagatesAndClosedHandleDoesNotLeakIfaces() {
        val throwingHost = StubHost()
        val syncErr = assertThrows(GoException::class.java) {
            driveSyncVoidNotice(throwingHost, "throw-check")
        }
        assertTrue(syncErr.message.orEmpty().contains("Host.SyncVoidNotice"))
        assertTrue(syncErr.message.orEmpty().contains("sync void boom"))

        val closedBox = newBox("will-close", 1L)
        closedBox.close()
        val listener = object : ExecSessionListener {
            override fun onExit(exitCode: Long) = Unit

            override fun describe(): String = "listener"
        }
        val beforeHandles = GoRuntime.activeKotlinHandleCount()
        assertThrows(GoException::class.java) {
            driveTwoIfacesAndBox(throwingHost, listener, closedBox)
        }
        assertEquals(
            "Closed handle failure must not leak Kotlin interface handles",
            beforeHandles,
            GoRuntime.activeKotlinHandleCount(),
        )
    }

    @Test
    fun unconfinedCoroutineResumesOffGoCallbackThreadForOkAndError() = runBlocking {
        val box = newBox("unconfined", 10L)
        try {
            withContext(Dispatchers.Unconfined) {
                val sum = box.addAsync(5L)
                assertEquals(15L, sum)
                assertFalse(
                    "Unconfined OK resume must not run on gobind-cb thread",
                    Thread.currentThread().name.startsWith("gobind-cb"),
                )
            }
            withContext(Dispatchers.Unconfined) {
                val err = runCatching { asyncFailUTF8() }.exceptionOrNull()
                assertTrue(err is GoException)
                assertFalse(
                    "Unconfined error resume must not run on gobind-cb thread",
                    Thread.currentThread().name.startsWith("gobind-cb"),
                )
            }
        } finally {
            box.close()
        }
    }

    @Test
    fun sliceRecordsAndNestedSlicesRoundTrip(): Unit = runBlocking {
        assertEquals(emptyList<SliceTreeRecord>(), roundTripSliceTree(emptyList()))
        assertEquals(emptyList<SliceTreeRecord>(), roundTripSliceTreeAsync(emptyList()))

        val input = listOf(
            SliceTreeRecord(
                label = "hub-1",
                numbers = listOf(1u, 2u, 4294967295u),
                blobs = listOf(byteArrayOf(1, 2, 3), ByteArray(0)),
                items = listOf(
                    RichRecord(
                        meta = MetaRecord(label = "usb", version = 7u),
                        payload = byteArrayOf(0x12, 0x01),
                        flags = 0xdeadbeefu,
                        seq = 99uL,
                    ),
                ),
            ),
            SliceTreeRecord(
                label = "empty-children",
                numbers = emptyList(),
                blobs = emptyList(),
                items = emptyList(),
            ),
        )
        assertEquals(input, roundTripSliceTree(input))
        assertEquals(input, roundTripSliceTreeAsync(input))

        val sliceHost = object : SliceHost {
            override fun syncEchoSlices(items: List<SliceTreeRecord>): List<SliceTreeRecord> =
                items.reversed()

            override suspend fun asyncEchoSlices(
                items: List<SliceTreeRecord>,
            ): List<SliceTreeRecord> = items.reversed()
        }
        assertEquals(input.reversed(), driveSyncSliceCallback(sliceHost, input))
        assertEquals(input.reversed(), driveAsyncSliceCallback(sliceHost, input))

        // Truncated slice header with huge length must throw GoException, not OutOfMemoryError.
        val truncated = ByteBuffer.allocate(4).order(ByteOrder.nativeOrder()).putInt(Int.MAX_VALUE)
        truncated.flip()
        val reader = GoBufferReader(truncated)
        assertThrows(GoException::class.java) {
            reader.readSlice { reader.readInt32() }
        }
    }

    private open class StubHost(
        private val onExec: suspend (String, ExecSessionListener) -> ExecSession = { _, _ ->
            error("unexpected exec")
        },
        private val onRecord: suspend (RichRecord) -> RichRecord = { it },
        private val onBox: (Box) -> Box = { it },
        private val onReturnString: (Int) -> String = { "" },
        private val onHold: suspend (String) -> Long = { 0L },
        private val onRaceSuccess: suspend () -> Long = { 0L },
        private val onThrowBeforeSuspend: suspend () -> Long = { 0L },
    ) : Host {
        override suspend fun exec(cmd: String, listener: ExecSessionListener): ExecSession =
            onExec(cmd, listener)

        override suspend fun roundTripRecord(rec: RichRecord): RichRecord = onRecord(rec)

        override suspend fun echoBox(box: Box): Box = onBox(box)

        override fun syncEchoBox(box: Box): Box = onBox(box)

        override fun syncVoidNotice(msg: String) {
            if (msg == "throw-check") {
                throw IllegalStateException("sync void boom")
            }
        }

        override fun syncReturnString(size: Int): String = onReturnString(size)

        override fun syncReentrantStep(depth: Int): Long = 0L

        override suspend fun holdUntilCancel(token: String): Long = onHold(token)

        override suspend fun raceSuccessOnCancel(): Long = onRaceSuccess()

        override suspend fun throwBeforeSuspend(): Long = onThrowBeforeSuspend()
    }
}
