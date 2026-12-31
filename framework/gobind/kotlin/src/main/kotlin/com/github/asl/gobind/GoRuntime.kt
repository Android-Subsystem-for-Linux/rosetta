package com.github.asl.gobind

import com.github.asl.foundation.os.SystemCleaner
import com.sun.jna.Native
import com.sun.jna.NativeLibrary
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong
import kotlin.coroutines.ContinuationInterceptor
import kotlin.coroutines.CoroutineContext
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.DelicateCoroutinesApi
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine

/**
 * Process-wide JNA runtime shared by all `gobind`-generated Kotlin bindings.
 *
 * Enforces the Go `c-shared` single-library-per-process constraint, drives Go -> Kotlin events
 * through [GoEventLoop] with zero reverse JNA callbacks, manages bidirectional
 * `context.Context` <-> `suspend` cancellation tables, and delegates GC fallback cleanup of Go
 * handles to [SystemCleaner.cleaner].
 */
object GoRuntime {
    const val STATUS_OK: Int = 0
    const val STATUS_ERROR: Int = 1
    const val STATUS_CANCELED: Int = 2

    interface CallbackDispatcher {
        fun invokeSync(cbId: Long, methodId: Int, handle: Long, arg0: Long, argsBuf: ByteBuffer)

        fun invokeAsync(cbId: Long, methodId: Int, handle: Long, arg0: Long, argsBuf: ByteBuffer)
    }

    // JNA Direct Mapping requires method names matching the C ABI symbols exported by Go c-shared.
    @Suppress("ktlint:standard:function-naming")
    internal object NativeBridge {
        @JvmStatic
        external fun gobind_init_events(): Int

        @JvmStatic
        external fun gobind_drain_events(
            bufAddr: Long,
            bufCap: Int,
            ackPinsAddr: Long,
            ackCount: Int,
        ): Int

        @JvmStatic
        external fun gobind_shutdown_events()

        @JvmStatic
        external fun gobind_free(addr: Long)

        @JvmStatic
        external fun gobind_alloc(size: Int): Long

        @JvmStatic
        external fun gobind_release_handle(handle: Long)

        @JvmStatic
        external fun gobind_clone_handle(handle: Long): Long

        @JvmStatic
        external fun gobind_release_pin(pinId: Long)

        @JvmStatic
        external fun gobind_cancel_go_call(callId: Long)

        @JvmStatic
        external fun gobind_complete_kotlin_call(
            cbId: Long,
            status: Int,
            scalar: Long,
            dataAddr: Long,
            dataLen: Int,
        )
    }

    private class PendingGoCall<T>(
        private val cont: CancellableContinuation<T>,
        private val decode: (Long, ByteBuffer, OwnedNativeBuffer?) -> T,
        private val onCancelValue: ((T) -> Unit)?,
        private val onFinally: (() -> Unit)?,
    ) {
        fun complete(status: Int, scalar: Long, data: ByteBuffer, owned: OwnedNativeBuffer?) {
            val needsDispatch = isUnconfinedOrNoDispatcher(cont.context)
            val outcome: Result<T>? = try {
                decodeOutcome(status, scalar, data, owned)
            } catch (t: Throwable) {
                owned?.close()
                Result.failure(t)
            } finally {
                runFinallySafe(onFinally)
            }
            if (outcome == null) return
            outcome.fold(
                onSuccess = { value -> dispatch(needsDispatch) { deliverSuccess(value) } },
                onFailure = { cause -> resumeFailure(cause, needsDispatch) },
            )
        }

        private fun decodeOutcome(
            status: Int,
            scalar: Long,
            data: ByteBuffer,
            owned: OwnedNativeBuffer?,
        ): Result<T>? {
            if (status == STATUS_OK) {
                if (onCancelValue != null || cont.isActive) {
                    return Result.success(decode(scalar, data, owned))
                }
                owned?.close()
                return null
            }
            owned?.close()
            if (!cont.isActive) return null
            val msg = GoCallFrame.readUtf8(data)
            val err: Throwable = if (status == STATUS_CANCELED) {
                CancellationException(msg)
            } else {
                GoException(msg)
            }
            return Result.failure(err)
        }

        private fun deliverSuccess(value: T) {
            val cancelHandler = onCancelValue
            if (cancelHandler != null) {
                cont.resume(value) { _, leaked, _ -> cancelHandler(leaked) }
            } else if (cont.isActive) {
                cont.resume(value)
            }
        }

        private fun resumeFailure(cause: Throwable, needsDispatch: Boolean) {
            dispatch(needsDispatch) {
                if (cont.isActive) cont.resumeWithException(cause)
            }
        }

        private inline fun dispatch(needsDispatch: Boolean, crossinline action: () -> Unit) {
            if (needsDispatch) {
                callbackScope.launch { action() }
            } else {
                action()
            }
        }
    }

    private class CallbackSlot {
        @Volatile
        private var canceled: Boolean = false

        @Volatile
        private var job: Job? = null

        fun attachJob(j: Job) {
            job = j
            if (canceled) j.cancel()
        }

        fun cancel() {
            canceled = true
            job?.cancel()
        }
    }

    private val loadLock = Any()

    @Volatile
    private var loadedLibrary: String? = null

    @Volatile
    private var loadedNativeLib: NativeLibrary? = null

    @Volatile
    private var activeDispatcher: CallbackDispatcher? = null

    private val nextCallId = AtomicLong(0L)
    private val inFlightGoCalls = ConcurrentHashMap<Long, PendingGoCall<*>>()
    private val inFlightKotlinCalls = ConcurrentHashMap<Long, CallbackSlot>()
    private val nextKotlinHandle = AtomicLong(1L)
    private val kotlinHandles = ConcurrentHashMap<Long, Any>()
    private val callbackScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val eventHandler = object : GoEventLoop.EventHandler {
        override fun onGoDone(
            callId: Long,
            status: Int,
            scalar: Long,
            data: ByteBuffer,
            owned: OwnedNativeBuffer?,
        ) {
            val slot = inFlightGoCalls.remove(callId)
            if (slot == null) {
                owned?.close()
                return
            }
            slot.complete(status, scalar, data, owned)
        }

        override fun onCancelKotlinCall(cbId: Long) {
            inFlightKotlinCalls[cbId]?.cancel()
        }

        override fun onDropKotlinHandle(handle: Long) {
            kotlinHandles.remove(handle)
        }

        override fun onInvokeKotlinSync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
        ) = dispatchKotlinCallback(cbId) { dispatcher ->
            dispatcher.invokeSync(cbId, methodId, handle, arg0, argsBuf)
        }

        override fun onInvokeKotlinAsync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
        ) = dispatchKotlinCallback(cbId) { dispatcher ->
            dispatcher.invokeAsync(cbId, methodId, handle, arg0, argsBuf)
        }
    }

    private val eventLoop = GoEventLoop(eventHandler)

    fun load(libraryName: String, dispatcher: CallbackDispatcher? = null): NativeLibrary {
        require(libraryName.isNotBlank()) { "Native library name must not be blank" }
        synchronized(loadLock) {
            val current = loadedLibrary
            if (current == libraryName) {
                if (dispatcher != null && activeDispatcher == null) {
                    activeDispatcher = dispatcher
                }
                return checkNotNull(loadedNativeLib)
            }
            if (current != null) {
                throw IllegalStateException(
                    "GoRuntime already loaded native library \"$current\"; " +
                        "cannot load \"$libraryName\" in the same process",
                )
            }
            try {
                val lib = NativeLibrary.getInstance(libraryName)
                Native.register(NativeBridge::class.java, lib)
                activeDispatcher = dispatcher
                val dupFd = NativeBridge.gobind_init_events()
                if (dupFd < 0) {
                    throw IllegalStateException("gobind_init_events failed: $dupFd")
                }
                try {
                    eventLoop.start(dupFd)
                } catch (t: Throwable) {
                    NativeBridge.gobind_shutdown_events()
                    throw t
                }
                loadedNativeLib = lib
                loadedLibrary = libraryName
                return lib
            } catch (t: Throwable) {
                activeDispatcher = null
                throw t
            }
        }
    }

    fun requireLoaded() = check(loadedLibrary != null) {
        "GoRuntime native library has not been loaded"
    }

    fun loadedLibraryName(): String? = loadedLibrary

    fun registerHandle(target: Any, handleRef: AtomicLong): Runnable {
        val action = Runnable {
            val h = handleRef.getAndSet(0L)
            if (h != 0L) NativeBridge.gobind_release_handle(h)
        }
        val cleanable = SystemCleaner.cleaner.register(target, action)
        return Runnable { cleanable.clean() }
    }

    fun cloneHandle(handle: Long): Long {
        val cloned = NativeBridge.gobind_clone_handle(handle)
        if (cloned == 0L) throw GoException("Go handle is closed")
        return cloned
    }

    fun requireHandle(handle: Long): Long =
        if (handle == 0L) throw GoException("nil handle returned") else handle

    fun insertKotlinHandle(obj: Any): Long {
        val id = nextKotlinHandle.getAndIncrement()
        kotlinHandles[id] = obj
        return id
    }

    fun <T : Any> getKotlinHandle(id: Long, cls: Class<T>): T {
        val obj = kotlinHandles[id] ?: throw GoException("Unknown Kotlin handle: $id")
        if (!cls.isInstance(obj)) {
            throw GoException("Kotlin handle $id is ${obj.javaClass.name}, expected ${cls.name}")
        }
        return checkNotNull(cls.cast(obj))
    }

    fun activeKotlinHandleCount(): Int = kotlinHandles.size

    fun checkSyncStatus(status: Int, frame: GoCallFrame) {
        if (status == STATUS_OK) return
        val msg = readFramePayload(frame, GoCallFrame::readUtf8)
        if (status == STATUS_CANCELED) throw CancellationException(msg)
        throw GoException(msg)
    }

    fun takeSyncBytes(status: Int, frame: GoCallFrame): ByteArray {
        checkSyncStatus(status, frame)
        return readFramePayload(frame, GoCallFrame::readRawBytes)
    }

    fun takeSyncString(status: Int, frame: GoCallFrame): String {
        checkSyncStatus(status, frame)
        return readFramePayload(frame, GoCallFrame::readUtf8)
    }

    inline fun <T> takeSyncRecord(
        status: Int,
        frame: GoCallFrame,
        decode: (GoBufferReader) -> T,
    ): T {
        checkSyncStatus(status, frame)
        return readFramePayload(frame) { buf -> decode(GoBufferReader(buf)) }
    }

    fun takeSyncOwnedBuffer(status: Int, frame: GoCallFrame): OwnedNativeBuffer {
        checkSyncStatus(status, frame)
        return OwnedNativeBuffer.fromGoPin(
            pinId = frame.readOwnedPinId(),
            addr = frame.readHeapPtr(),
            len = frame.readPayloadLength(),
        )
    }

    inline fun <T> readFramePayload(frame: GoCallFrame, reader: (ByteBuffer) -> T): T =
        frame.readPayload({ freeGoHeap(it) }, reader)

    fun checkAsyncStartError(errAddr: Long) {
        if (errAddr == 0L) return
        val msg = try {
            GoCallFrame.readLengthPrefixedUtf8(errAddr)
        } finally {
            NativeBridge.gobind_free(errAddr)
        }
        throw GoException(msg)
    }

    suspend fun <T> awaitGoCall(
        decode: (Long, ByteBuffer) -> T,
        onCancelValue: ((T) -> Unit)? = null,
        onFinally: (() -> Unit)? = null,
        start: (Long) -> Long,
    ): T = awaitGoCallCore(
        decode = { scalar, data, owned ->
            owned?.close()
            decode(scalar, data)
        },
        onCancelValue = onCancelValue,
        onFinally = onFinally,
        start = start,
    )

    suspend fun awaitGoCallOwned(
        onFinally: (() -> Unit)? = null,
        start: (Long) -> Long,
    ): OwnedNativeBuffer = awaitGoCallCore(
        decode = { _, data, owned ->
            when {
                owned != null -> owned
                data.remaining() == 0 -> OwnedNativeBuffer.empty()
                else -> throw GoException("Expected owned native buffer payload")
            }
        },
        onCancelValue = { it.close() },
        onFinally = onFinally,
        start = start,
    )

    fun launchCallbackUnit(cbId: Long, cancellable: Boolean = true, block: suspend () -> Unit) =
        launchCallbackCore(cbId, cancellable) {
            block()
            completeScalar(cbId, 0L)
        }

    fun launchCallbackScalar(cbId: Long, cancellable: Boolean = true, block: suspend () -> Long) =
        launchCallbackCore(cbId, cancellable) { completeScalar(cbId, block()) }

    fun launchCallbackString(
        cbId: Long,
        cancellable: Boolean = true,
        block: suspend () -> String,
    ) = launchCallbackCore(cbId, cancellable) { completeString(cbId, block()) }

    fun launchCallbackBytes(
        cbId: Long,
        cancellable: Boolean = true,
        block: suspend () -> ByteArray,
    ) = launchCallbackCore(cbId, cancellable) { completeBytes(cbId, block()) }

    fun <T> launchCallbackRecord(
        cbId: Long,
        sizeOf: (T) -> Int,
        encode: (T, GoBufferWriter) -> Unit,
        cancellable: Boolean = true,
        block: suspend () -> T,
    ) = launchCallbackCore(cbId, cancellable) {
        completeRecord(cbId, block(), sizeOf, encode)
    }

    @PublishedApi
    internal fun freeGoHeap(addr: Long) = NativeBridge.gobind_free(addr)

    internal fun releasePin(pinId: Long) = NativeBridge.gobind_release_pin(pinId)

    internal fun reportCallbackThrowable(t: Throwable) {
        try {
            System.err.println("gobind callback failure: ${t.stackTraceToString()}")
        } catch (_: Throwable) {
            // Never allow logging failure to kill the Go event loop.
        }
    }

    private suspend fun <T> awaitGoCallCore(
        decode: (Long, ByteBuffer, OwnedNativeBuffer?) -> T,
        onCancelValue: ((T) -> Unit)?,
        onFinally: (() -> Unit)?,
        start: (Long) -> Long,
    ): T {
        var registered = false
        try {
            requireLoaded()
            return suspendCancellableCoroutine { cont ->
                val callId = nextCallId.incrementAndGet()
                val slot = PendingGoCall(cont, decode, onCancelValue, onFinally)
                inFlightGoCalls[callId] = slot
                registered = true
                try {
                    checkAsyncStartError(start(callId))
                } catch (t: Throwable) {
                    if (inFlightGoCalls.remove(callId, slot)) {
                        runFinallySafe(onFinally)
                    }
                    if (cont.isActive) cont.resumeWithException(t)
                    return@suspendCancellableCoroutine
                }
                cont.invokeOnCancellation { NativeBridge.gobind_cancel_go_call(callId) }
            }
        } catch (t: Throwable) {
            if (!registered) runFinallySafe(onFinally)
            throw t
        }
    }

    private inline fun dispatchKotlinCallback(cbId: Long, call: (CallbackDispatcher) -> Unit) {
        try {
            val dispatcher = activeDispatcher
                ?: throw GoException("No CallbackDispatcher registered")
            call(dispatcher)
        } catch (e: CancellationException) {
            completeKotlinErrorSafe(cbId, STATUS_CANCELED, e.message ?: "canceled")
        } catch (t: Throwable) {
            completeKotlinErrorSafe(cbId, STATUS_ERROR, t.message ?: t.javaClass.name)
        }
    }

    @OptIn(DelicateCoroutinesApi::class)
    private fun launchCallbackCore(cbId: Long, cancellable: Boolean, runner: suspend () -> Unit) {
        val slot = if (cancellable) {
            CallbackSlot().also { inFlightKotlinCalls[cbId] = it }
        } else {
            null
        }
        val start = if (cancellable) CoroutineStart.ATOMIC else CoroutineStart.DEFAULT
        try {
            // Async callbacks use ATOMIC on Dispatchers.IO so pre-canceled invocations still run
            // adoptFd / finally; sync callbacks dispatch on Dispatchers.IO so user code never
            // executes on the QueuedWork event-loop thread.
            val job = callbackScope.launch(start = start) {
                try {
                    runner()
                } catch (e: CancellationException) {
                    completeKotlinErrorSafe(cbId, STATUS_CANCELED, e.message ?: "canceled")
                } catch (t: Throwable) {
                    completeKotlinErrorSafe(cbId, STATUS_ERROR, t.message ?: t.javaClass.name)
                } finally {
                    if (slot != null) inFlightKotlinCalls.remove(cbId, slot)
                }
            }
            slot?.attachJob(job)
        } catch (t: Throwable) {
            if (slot != null) inFlightKotlinCalls.remove(cbId, slot)
            throw t
        }
    }

    private fun completeScalar(cbId: Long, scalar: Long) =
        NativeBridge.gobind_complete_kotlin_call(cbId, STATUS_OK, scalar, 0L, 0)

    private fun completeString(cbId: Long, value: String) =
        completeKotlinPayload(cbId, STATUS_OK, value)

    private fun completeBytes(cbId: Long, bytes: ByteArray) =
        completeKotlinWire(cbId, STATUS_OK, bytes.size) { it.writeRawBytes(bytes) }

    private fun <T> completeRecord(
        cbId: Long,
        value: T,
        sizeOf: (T) -> Int,
        encode: (T, GoBufferWriter) -> Unit,
    ) = completeKotlinWire(cbId, STATUS_OK, sizeOf(value)) { encode(value, it) }

    private inline fun completeKotlinWire(
        cbId: Long,
        status: Int,
        size: Int,
        write: (GoBufferWriter) -> Unit,
    ) = GoCallFrame.withWireInput(frame = null, size = size, write = write) { addr, len ->
        NativeBridge.gobind_complete_kotlin_call(cbId, status, 0L, addr, len)
    }

    private fun completeKotlinPayload(cbId: Long, status: Int, value: String) =
        completeKotlinWire(cbId, status, GoBufferWriter.utf8Length(value)) {
            it.writeRawUtf8(value)
        }

    private fun completeKotlinErrorSafe(cbId: Long, status: Int, message: String) {
        try {
            completeKotlinPayload(cbId, status, message)
        } catch (t: Throwable) {
            reportCallbackThrowable(t)
            NativeBridge.gobind_complete_kotlin_call(cbId, status, 0L, 0L, 0)
        }
    }

    private fun runFinallySafe(onFinally: (() -> Unit)?) {
        if (onFinally == null) return
        try {
            onFinally()
        } catch (t: Throwable) {
            reportCallbackThrowable(t)
        }
    }

    private fun isUnconfinedOrNoDispatcher(ctx: CoroutineContext): Boolean {
        val interceptor = ctx[ContinuationInterceptor]
        return interceptor == null || interceptor === Dispatchers.Unconfined
    }
}
