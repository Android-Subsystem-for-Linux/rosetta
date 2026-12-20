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

    interface CallbackDispatcher {
        fun invokeSync(methodId: Int, handle: Long, args: ByteArray, out3: Pointer)

        fun invokeAsync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            args: ByteArray,
            out3: Pointer,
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
        external fun gobind_free(ptr: Pointer)

        @JvmStatic
        external fun gobind_alloc(size: Int): Pointer?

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
            data: ByteArray?,
            dataLen: Int,
        )
    }

    private class PendingGoCall<T>(
        private val cont: CancellableContinuation<T>,
        private val decode: (ByteArray) -> T,
        private val onCancelValue: ((T) -> Unit)?,
    ) {
        fun complete(status: Int, bytes: ByteArray) {
            when (status) {
                STATUS_OK -> {
                    val value = try {
                        decode(bytes)
                    } catch (t: Throwable) {
                        if (cont.isActive) cont.resumeWithException(t)
                        return
                    }
                    val cancelHandler = onCancelValue
                    if (cancelHandler != null) {
                        cont.resume(value) { _, leaked, _ -> cancelHandler(leaked) }
                    } else {
                        cont.resume(value)
                    }
                }

                STATUS_CANCELED -> {
                    if (cont.isActive) {
                        val message = bytes.toString(Charsets.UTF_8)
                        cont.resumeWithException(CancellationException(message))
                    }
                }

                else -> {
                    if (cont.isActive) {
                        cont.resumeWithException(GoException(bytes.toString(Charsets.UTF_8)))
                    }
                }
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
            if (canceled) {
                j.cancel()
            }
        }

        fun cancel() {
            canceled = true
            job?.cancel()
        }
    }

    internal interface OnGoCallDone : Callback {
        fun invoke(callId: Long, status: Int, dataPtr: Pointer?, dataLen: Int)
    }

    internal interface OnCancelKotlinCall : Callback {
        fun invoke(cbId: Long)
    }

    internal interface OnDropKotlinHandle : Callback {
        fun invoke(handle: Long)
    }

    internal interface OnInvokeKotlinSync : Callback {
        fun invoke(methodId: Int, handle: Long, argsPtr: Pointer?, argsLen: Int, out3: Pointer)
    }

    internal interface OnInvokeKotlinAsync : Callback {
        fun invoke(
            cbId: Long,
            methodId: Int,
            handle: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            out3: Pointer,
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
    private val callbackScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    private val onGoCallDoneCb: OnGoCallDone = object : OnGoCallDone {
        override fun invoke(callId: Long, status: Int, dataPtr: Pointer?, dataLen: Int) {
            try {
                val bytes = readCallbackBytes(dataPtr, dataLen)
                val slot = inFlightGoCalls.remove(callId) ?: return
                slot.complete(status, bytes)
            } catch (_: Throwable) {
                // Never allow a JVM exception to escape across a JNA libffi callback.
            }
        }
    }

    private val onCancelKotlinCallCb: OnCancelKotlinCall = object : OnCancelKotlinCall {
        override fun invoke(cbId: Long) {
            try {
                inFlightKotlinCalls[cbId]?.cancel()
            } catch (_: Throwable) {
                // Never allow a JVM exception to escape across a JNA libffi callback.
            }
        }
    }

    private val onDropKotlinHandleCb: OnDropKotlinHandle = object : OnDropKotlinHandle {
        override fun invoke(handle: Long) {
            try {
                kotlinHandles.remove(handle)
            } catch (_: Throwable) {
                // Never allow a JVM exception to escape across a JNA libffi callback.
            }
        }
    }

    private val onInvokeKotlinSyncCb: OnInvokeKotlinSync = object : OnInvokeKotlinSync {
        override fun invoke(
            methodId: Int,
            handle: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            out3: Pointer,
        ) {
            try {
                val args = readCallbackBytes(argsPtr, argsLen)
                val dispatcher = activeDispatcher
                if (dispatcher == null) {
                    writeOutErrorSafe(out3, STATUS_ERROR, "No CallbackDispatcher registered")
                    return
                }
                dispatcher.invokeSync(methodId, handle, args, out3)
            } catch (e: CancellationException) {
                writeOutErrorSafe(out3, STATUS_CANCELED, e.message ?: "canceled")
            } catch (t: Throwable) {
                writeOutErrorSafe(out3, STATUS_ERROR, t.message ?: t.javaClass.name)
            }
        }
    }

    private val onInvokeKotlinAsyncCb: OnInvokeKotlinAsync = object : OnInvokeKotlinAsync {
        override fun invoke(
            cbId: Long,
            methodId: Int,
            handle: Long,
            argsPtr: Pointer?,
            argsLen: Int,
            out3: Pointer,
        ): Int = try {
            val args = readCallbackBytes(argsPtr, argsLen)
            val dispatcher = activeDispatcher
            if (dispatcher == null) {
                writeOutErrorSafe(out3, STATUS_ERROR, "No CallbackDispatcher registered")
                STATUS_ERROR
            } else {
                dispatcher.invokeAsync(cbId, methodId, handle, args, out3)
            }
        } catch (e: CancellationException) {
            writeOutErrorSafe(out3, STATUS_CANCELED, e.message ?: "canceled")
            STATUS_CANCELED
        } catch (t: Throwable) {
            writeOutErrorSafe(out3, STATUS_ERROR, t.message ?: t.javaClass.name)
            STATUS_ERROR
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

    fun requireLoaded() {
        check(loadedLibrary != null) { "GoRuntime native library has not been loaded" }
    }

    fun loadedLibraryName(): String? = loadedLibrary

    fun registerHandle(target: Any, handleRef: AtomicLong): Runnable {
        val action = Runnable {
            val h = handleRef.getAndSet(0L)
            if (h != 0L) {
                NativeBridge.gobind_release_handle(h)
            }
        }
        val cleanable = SystemCleaner.register(target, action)
        return Runnable { cleanable.clean() }
    }

    fun cloneHandle(handle: Long): Long {
        val cloned = NativeBridge.gobind_clone_handle(handle)
        if (cloned == 0L) {
            throw GoException("Go handle is closed")
        }
        return cloned
    }

    fun requireHandle(handle: Long): Long {
        if (handle == 0L) {
            throw GoException("nil handle returned")
        }
        return handle
    }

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

    fun checkSyncError(out3: LongArray) {
        val status = out3[0].toInt()
        if (status == STATUS_OK) return
        val msg = takeRawOutBytes(out3).toString(Charsets.UTF_8)
        if (status == STATUS_CANCELED) {
            throw CancellationException(msg)
        }
        throw GoException(msg)
    }

    fun takeSyncBytes(out3: LongArray): ByteArray {
        checkSyncError(out3)
        return takeRawOutBytes(out3)
    }

    fun writeOutScalar(out3: Pointer, value: Long) {
        out3.setLong(0L, STATUS_OK.toLong())
        out3.setLong(8L, value)
        out3.setLong(16L, 0L)
    }

    fun writeOutBytes(out3: Pointer, status: Int, bytes: ByteArray) {
        if (bytes.isEmpty()) {
            out3.setLong(0L, status.toLong())
            out3.setLong(8L, 0L)
            out3.setLong(16L, 0L)
            return
        }
        val ptr = NativeBridge.gobind_alloc(bytes.size)
            ?: throw GoException("gobind_alloc(${bytes.size}) returned null")
        ptr.write(0L, bytes, 0, bytes.size)
        out3.setLong(0L, status.toLong())
        out3.setLong(8L, Pointer.nativeValue(ptr))
        out3.setLong(16L, bytes.size.toLong())
    }

    fun writeOutError(out3: Pointer, status: Int, message: String) {
        writeOutBytes(out3, status, message.toByteArray(Charsets.UTF_8))
    }

    fun directBufferPointer(buf: ByteBuffer, paramName: String): Pair<Pointer?, Int> {
        require(buf.isDirect) { "Parameter $paramName must be a direct ByteBuffer" }
        require(!buf.isReadOnly) { "Parameter $paramName must be a writable direct ByteBuffer" }
        val len = buf.remaining()
        if (len == 0) return null to 0
        val ptr = Native.getDirectBufferPointer(buf).share(buf.position().toLong())
        return ptr to len
    }

    suspend fun <T> awaitGoCall(
        decode: (ByteArray) -> T,
        onCancelValue: ((T) -> Unit)? = null,
        start: (Long, LongArray) -> Unit,
    ): T {
        requireLoaded()
        return suspendCancellableCoroutine { cont ->
            val callId = nextCallId.incrementAndGet()
            val slot = PendingGoCall(cont, decode, onCancelValue)
            inFlightGoCalls[callId] = slot
            val out3 = LongArray(3)
            try {
                start(callId, out3)
                checkSyncError(out3)
            } catch (t: Throwable) {
                inFlightGoCalls.remove(callId, slot)
                if (cont.isActive) cont.resumeWithException(t)
                return@suspendCancellableCoroutine
            }
            cont.invokeOnCancellation {
                NativeBridge.gobind_cancel_go_call(callId)
            }
        }
    }

    fun launchCallback(cbId: Long, block: suspend () -> ByteArray) {
        val slot = CallbackSlot()
        inFlightKotlinCalls[cbId] = slot
        val job = callbackScope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                val payload = block()
                completeKotlinCall(cbId, STATUS_OK, payload)
            } catch (e: CancellationException) {
                completeKotlinCall(
                    cbId,
                    STATUS_CANCELED,
                    (e.message ?: "canceled").toByteArray(Charsets.UTF_8),
                )
            } catch (t: Throwable) {
                completeKotlinCall(
                    cbId,
                    STATUS_ERROR,
                    (t.message ?: t.javaClass.name).toByteArray(Charsets.UTF_8),
                )
            } finally {
                inFlightKotlinCalls.remove(cbId, slot)
            }
        }
        slot.attachJob(job)
    }

    private fun completeKotlinCall(cbId: Long, status: Int, bytes: ByteArray) {
        NativeBridge.gobind_complete_kotlin_call(
            cbId,
            status,
            if (bytes.isEmpty()) null else bytes,
            bytes.size,
        )
    }

    private fun readCallbackBytes(dataPtr: Pointer?, dataLen: Int): ByteArray {
        if (dataPtr == null || dataLen <= 0) return ByteArray(0)
        return dataPtr.getByteArray(0L, dataLen)
    }

    private fun takeRawOutBytes(out3: LongArray): ByteArray {
        val ptr = out3[1]
        val len = out3[2].toInt()
        if (ptr == 0L) return ByteArray(0)
        val nativePtr = Pointer(ptr)
        return try {
            if (len <= 0) ByteArray(0) else nativePtr.getByteArray(0L, len)
        } finally {
            NativeBridge.gobind_free(nativePtr)
        }
    }

    private fun writeOutErrorSafe(out3: Pointer, status: Int, message: String) {
        try {
            writeOutError(out3, status, message)
        } catch (_: Throwable) {
            out3.setLong(0L, status.toLong())
            out3.setLong(8L, 0L)
            out3.setLong(16L, 0L)
        }
    }
}
