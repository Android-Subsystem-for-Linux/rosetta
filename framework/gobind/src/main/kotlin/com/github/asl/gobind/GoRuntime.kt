package com.github.asl.gobind

import com.github.asl.foundation.SystemCleaner
import com.sun.jna.Callback
import com.sun.jna.CallbackReference
import com.sun.jna.CallbackThreadInitializer
import com.sun.jna.Native
import com.sun.jna.NativeLibrary
import com.sun.jna.Pointer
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
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine

/**
 * Process-wide JNA runtime shared by all `gobind`-generated Kotlin bindings.
 *
 * Enforces the Go `c-shared` single-library-per-process constraint, manages the 5 static JNA
 * callbacks and bidirectional `context.Context` <-> `suspend` cancellation tables, and delegates
 * GC fallback cleanup of Go handles to [SystemCleaner].
 */
object GoRuntime {
    const val STATUS_OK: Int = 0
    const val STATUS_ERROR: Int = 1
    const val STATUS_CANCELED: Int = 2

    val EMPTY_NATIVE_BUFFER: ByteBuffer = GoCallFrame.EMPTY_BUFFER

    interface CallbackDispatcher {
        fun invokeSync(
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
            outFrame: Pointer,
        ): Int

        fun invokeAsync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
            outFrame: Pointer,
        ): Int
    }

    // JNA Direct Mapping requires method names matching the C ABI symbols exported by Go c-shared.
    @Suppress("ktlint:standard:function-naming")
    internal object NativeBridge {
        @JvmStatic
        external fun gobind_init_callbacks(
            doneFn: Pointer,
            cancelFn: Pointer,
            dropFn: Pointer,
            syncFn: Pointer,
            asyncFn: Pointer,
        )

        @JvmStatic
        external fun gobind_free(addr: Long)

        @JvmStatic
        external fun gobind_alloc(size: Int): Long

        @JvmStatic
        external fun gobind_release_handle(handle: Long)

        @JvmStatic
        external fun gobind_clone_handle(handle: Long): Long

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
        private val decode: (Long, ByteBuffer) -> T,
        private val onCancelValue: ((T) -> Unit)?,
    ) {
        fun complete(status: Int, scalar: Long, data: ByteBuffer) {
            val needsDispatch = isUnconfinedOrNoDispatcher(cont.context)
            when (status) {
                STATUS_OK -> {
                    val value = try {
                        decode(scalar, data)
                    } catch (t: Throwable) {
                        resumeFailure(t, needsDispatch)
                        return
                    }
                    dispatch(needsDispatch) { deliverSuccess(value) }
                }

                STATUS_CANCELED -> {
                    if (cont.isActive) {
                        resumeFailure(CancellationException(readUtf8(data)), needsDispatch)
                    }
                }

                else -> {
                    if (cont.isActive) {
                        resumeFailure(GoException(readUtf8(data)), needsDispatch)
                    }
                }
            }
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

    internal interface OnGoCallDone : Callback {
        fun invoke(callId: Long, status: Int, scalar: Long, dataPtr: Pointer?, dataLen: Int)
    }

    internal interface OnCancelKotlinCall : Callback {
        fun invoke(cbId: Long)
    }

    internal interface OnDropKotlinHandle : Callback {
        fun invoke(handle: Long)
    }

    internal interface OnInvokeKotlinSync : Callback {
        fun invoke(
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            outFrame: Pointer,
        ): Int
    }

    internal interface OnInvokeKotlinAsync : Callback {
        fun invoke(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            outFrame: Pointer,
        ): Int
    }

    private val loadLock = Any()

    @Volatile
    private var loadedLibrary: String? = null

    @Volatile
    private var loadedNativeLib: NativeLibrary? = null

    @Volatile
    private var activeDispatcher: CallbackDispatcher? = null

    private var loadingThread: Thread? = null
    private val nextCallId = AtomicLong(0L)
    private val inFlightGoCalls = ConcurrentHashMap<Long, PendingGoCall<*>>()
    private val inFlightKotlinCalls = ConcurrentHashMap<Long, CallbackSlot>()
    private val nextKotlinHandle = AtomicLong(1L)
    private val kotlinHandles = ConcurrentHashMap<Long, Any>()
    private val callbackScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val onGoCallDoneCb: OnGoCallDone = object : OnGoCallDone {
        override fun invoke(
            callId: Long,
            status: Int,
            scalar: Long,
            dataPtr: Pointer?,
            dataLen: Int,
        ) = runCallbackGuarded {
            inFlightGoCalls.remove(callId)
                ?.complete(status, scalar, wrapPointerBuffer(dataPtr, dataLen))
        }
    }

    private val onCancelKotlinCallCb: OnCancelKotlinCall = object : OnCancelKotlinCall {
        override fun invoke(cbId: Long) = runCallbackGuarded {
            inFlightKotlinCalls[cbId]?.cancel()
        }
    }

    private val onDropKotlinHandleCb: OnDropKotlinHandle = object : OnDropKotlinHandle {
        override fun invoke(handle: Long) = runCallbackGuarded {
            kotlinHandles.remove(handle)
        }
    }

    private val onInvokeKotlinSyncCb: OnInvokeKotlinSync = object : OnInvokeKotlinSync {
        override fun invoke(
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            outFrame: Pointer,
        ): Int = dispatchKotlinCallback(outFrame, argsPtr, argsLen) { dispatcher, argsBuf ->
            dispatcher.invokeSync(methodId, handle, arg0, argsBuf, outFrame)
        }
    }

    private val onInvokeKotlinAsyncCb: OnInvokeKotlinAsync = object : OnInvokeKotlinAsync {
        override fun invoke(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            outFrame: Pointer,
        ): Int = dispatchKotlinCallback(outFrame, argsPtr, argsLen) { dispatcher, argsBuf ->
            dispatcher.invokeAsync(cbId, methodId, handle, arg0, argsBuf, outFrame)
        }
    }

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
            if (loadingThread === Thread.currentThread()) {
                throw IllegalStateException("Recursive GoRuntime.load during initialization")
            }
            loadingThread = Thread.currentThread()
            try {
                val lib = NativeLibrary.getInstance(libraryName)
                Native.register(NativeBridge::class.java, lib)
                activeDispatcher = dispatcher
                val threadInit = CallbackThreadInitializer(true, false, "gobind-cb")
                Native.setCallbackThreadInitializer(onGoCallDoneCb, threadInit)
                Native.setCallbackThreadInitializer(onCancelKotlinCallCb, threadInit)
                Native.setCallbackThreadInitializer(onDropKotlinHandleCb, threadInit)
                Native.setCallbackThreadInitializer(onInvokeKotlinSyncCb, threadInit)
                Native.setCallbackThreadInitializer(onInvokeKotlinAsyncCb, threadInit)
                NativeBridge.gobind_init_callbacks(
                    CallbackReference.getFunctionPointer(onGoCallDoneCb),
                    CallbackReference.getFunctionPointer(onCancelKotlinCallCb),
                    CallbackReference.getFunctionPointer(onDropKotlinHandleCb),
                    CallbackReference.getFunctionPointer(onInvokeKotlinSyncCb),
                    CallbackReference.getFunctionPointer(onInvokeKotlinAsyncCb),
                )
                loadedNativeLib = lib
                loadedLibrary = libraryName
                return lib
            } catch (t: Throwable) {
                activeDispatcher = null
                throw t
            } finally {
                loadingThread = null
            }
        }
    }

    fun requireLoaded() = check(loadedLibrary != null) {
        "GoRuntime native library has not been loaded"
    }

    fun loadedLibraryName(): String? = loadedLibrary

    fun wrapNativeBuffer(addr: Long, len: Int): ByteBuffer = GoCallFrame.wrapNativeBuffer(addr, len)

    fun wrapPointerBuffer(ptr: Pointer?, len: Int): ByteBuffer =
        GoCallFrame.wrapPointerBuffer(ptr, len)

    fun readRawBytes(buf: ByteBuffer): ByteArray = GoCallFrame.readRawBytes(buf)

    fun readUtf8(buf: ByteBuffer): String = GoCallFrame.readUtf8(buf)

    fun directBufferAddr(buf: ByteBuffer, paramName: String): Long =
        GoCallFrame.directBufferAddr(buf, paramName)

    fun registerHandle(target: Any, handleRef: AtomicLong): Runnable {
        val action = Runnable {
            val h = handleRef.getAndSet(0L)
            if (h != 0L) NativeBridge.gobind_release_handle(h)
        }
        val cleanable = SystemCleaner.register(target, action)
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
        return cls.cast(obj) ?: throw GoException("Unknown Kotlin handle: $id")
    }

    fun activeKotlinHandleCount(): Int = kotlinHandles.size

    fun checkSyncStatus(status: Int, frame: GoCallFrame) {
        if (status == STATUS_OK) return
        val msg = readFramePayload(frame, ::readUtf8)
        if (status == STATUS_CANCELED) throw CancellationException(msg)
        throw GoException(msg)
    }

    fun takeSyncBytes(status: Int, frame: GoCallFrame): ByteArray {
        checkSyncStatus(status, frame)
        return readFramePayload(frame, ::readRawBytes)
    }

    fun takeSyncString(status: Int, frame: GoCallFrame): String {
        checkSyncStatus(status, frame)
        return readFramePayload(frame, ::readUtf8)
    }

    inline fun <T> takeSyncRecord(
        status: Int,
        frame: GoCallFrame,
        decode: (GoBufferReader) -> T,
    ): T {
        checkSyncStatus(status, frame)
        return readFramePayload(frame) { buf -> decode(GoBufferReader(buf)) }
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
        start: (Long) -> Long,
    ): T {
        requireLoaded()
        return suspendCancellableCoroutine { cont ->
            val callId = nextCallId.incrementAndGet()
            val slot = PendingGoCall(cont, decode, onCancelValue)
            inFlightGoCalls[callId] = slot
            try {
                checkAsyncStartError(start(callId))
            } catch (t: Throwable) {
                inFlightGoCalls.remove(callId, slot)
                if (cont.isActive) cont.resumeWithException(t)
                return@suspendCancellableCoroutine
            }
            cont.invokeOnCancellation { NativeBridge.gobind_cancel_go_call(callId) }
        }
    }

    fun writeOutScalar(outFrame: Pointer, value: Long): Int {
        GoCallFrame.writeHeader(outFrame, value, 0L)
        return STATUS_OK
    }

    fun writeOutBytes(outFrame: Pointer, status: Int, bytes: ByteArray): Int =
        GoCallFrame.writeOutBytes(outFrame, status, bytes, ::allocGoHeap, ::freeGoHeap)

    fun writeOutString(outFrame: Pointer, status: Int, value: String): Int =
        GoCallFrame.writeOutPayload(
            outFrame,
            status,
            GoBufferWriter.utf8Length(value),
            ::allocGoHeap,
            ::freeGoHeap,
        ) { it.writeRawUtf8(value) }

    inline fun writeOutRecord(outFrame: Pointer, size: Int, write: (GoBufferWriter) -> Unit): Int =
        GoCallFrame.writeOutPayload(
            outFrame,
            STATUS_OK,
            size,
            { allocGoHeap(it) },
            { freeGoHeap(it) },
            write,
        )

    fun writeOutError(outFrame: Pointer, status: Int, message: String): Int =
        writeOutString(outFrame, status, message)

    fun launchCallbackUnit(cbId: Long, block: suspend () -> Unit) = launchCallbackCore(cbId) {
        block()
        NativeBridge.gobind_complete_kotlin_call(cbId, STATUS_OK, 0L, 0L, 0)
    }

    fun launchCallbackScalar(cbId: Long, block: suspend () -> Long) = launchCallbackCore(cbId) {
        val scalar = block()
        NativeBridge.gobind_complete_kotlin_call(cbId, STATUS_OK, scalar, 0L, 0)
    }

    fun launchCallbackString(cbId: Long, block: suspend () -> String) = launchCallbackCore(cbId) {
        completeKotlinPayload(cbId, STATUS_OK, block())
    }

    fun launchCallbackBytes(cbId: Long, block: suspend () -> ByteArray) = launchCallbackCore(cbId) {
        val bytes = block()
        completeKotlinWire(cbId, STATUS_OK, bytes.size) { it.writeRawBytes(bytes) }
    }

    fun <T> launchCallbackRecord(
        cbId: Long,
        sizeOf: (T) -> Int,
        encode: (T, GoBufferWriter) -> Unit,
        block: suspend () -> T,
    ) = launchCallbackCore(cbId) {
        val value = block()
        completeKotlinWire(cbId, STATUS_OK, sizeOf(value)) { encode(value, it) }
    }

    @PublishedApi
    internal fun allocGoHeap(size: Int): Long {
        val ptr = NativeBridge.gobind_alloc(size)
        if (ptr == 0L) throw GoException("gobind_alloc($size) returned null")
        return ptr
    }

    @PublishedApi
    internal fun freeGoHeap(addr: Long) = NativeBridge.gobind_free(addr)

    private inline fun runCallbackGuarded(block: () -> Unit) {
        try {
            block()
        } catch (t: Throwable) {
            reportCallbackThrowable(t)
        }
    }

    private inline fun dispatchKotlinCallback(
        outFrame: Pointer,
        argsPtr: Pointer?,
        argsLen: Int,
        call: (CallbackDispatcher, ByteBuffer) -> Int,
    ): Int = try {
        val dispatcher = activeDispatcher
        if (dispatcher == null) {
            writeOutErrorSafe(outFrame, STATUS_ERROR, "No CallbackDispatcher registered")
        } else {
            call(dispatcher, wrapPointerBuffer(argsPtr, argsLen))
        }
    } catch (e: CancellationException) {
        writeOutErrorSafe(outFrame, STATUS_CANCELED, e.message ?: "canceled")
    } catch (t: Throwable) {
        writeOutErrorSafe(outFrame, STATUS_ERROR, t.message ?: t.javaClass.name)
    }

    private fun launchCallbackCore(cbId: Long, runner: suspend () -> Unit) {
        val slot = CallbackSlot()
        inFlightKotlinCalls[cbId] = slot
        val job = callbackScope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                runner()
            } catch (e: CancellationException) {
                completeKotlinErrorSafe(cbId, STATUS_CANCELED, e.message ?: "canceled")
            } catch (t: Throwable) {
                completeKotlinErrorSafe(cbId, STATUS_ERROR, t.message ?: t.javaClass.name)
            } finally {
                inFlightKotlinCalls.remove(cbId, slot)
            }
        }
        slot.attachJob(job)
    }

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

    private fun writeOutErrorSafe(outFrame: Pointer, status: Int, message: String): Int = try {
        writeOutError(outFrame, status, message)
    } catch (t: Throwable) {
        reportCallbackThrowable(t)
        GoCallFrame.writeHeader(outFrame, 0L, 0L)
        status
    }

    private fun isUnconfinedOrNoDispatcher(ctx: CoroutineContext): Boolean {
        val interceptor = ctx[ContinuationInterceptor]
        return interceptor == null || interceptor === Dispatchers.Unconfined
    }

    private fun reportCallbackThrowable(t: Throwable) {
        try {
            System.err.println("gobind callback failure: ${t.stackTraceToString()}")
        } catch (_: Throwable) {
            // Never allow logging failure to escape across a JNA libffi callback.
        }
    }
}
