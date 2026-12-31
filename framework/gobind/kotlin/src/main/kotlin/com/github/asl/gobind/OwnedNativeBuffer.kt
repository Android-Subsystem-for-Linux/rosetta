package com.github.asl.gobind

import com.github.asl.foundation.os.SystemCleaner
import com.sun.jna.Native
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Reference-counted native byte buffer supporting bidirectional zero-copy transfers with Go.
 *
 * Instances are either writable (allocated by Kotlin via [allocate]) or read-only (pinned in Go
 * via `runtime.Pinner` and released with `gobind_release_pin`). Concurrent async borrows keep the
 * native backing memory alive even if the caller invokes [close] before Go finishes, and a
 * [SystemCleaner.cleaner] fallback reclaims leaked buffers on GC.
 */
class OwnedNativeBuffer private constructor(
    val size: Int,
    private val addr: Long,
    private val writable: Boolean,
    private val releaseState: ReleaseState?,
) : AutoCloseable {
    private val cleanable: SystemCleaner.Cleanable? =
        if (releaseState != null && releaseState.hasNativeBacking) {
            SystemCleaner.cleaner.register(this, releaseState)
        } else {
            null
        }

    fun asReadOnlyBuffer(): ByteBuffer {
        checkOpen()
        if (size == 0) {
            return GoCallFrame.EMPTY_BUFFER
        }
        return GoCallFrame.wrapNativeBuffer(addr, size)
            .asReadOnlyBuffer()
            .order(ByteOrder.nativeOrder())
    }

    fun asWritableBuffer(): ByteBuffer {
        checkOpen()
        check(writable) { "OwnedNativeBuffer is read-only" }
        if (size == 0) {
            return ByteBuffer.allocate(0).order(ByteOrder.nativeOrder())
        }
        return GoCallFrame.wrapNativeBuffer(addr, size)
    }

    fun toByteArray(): ByteArray {
        val rs = releaseState ?: return ByteArray(0)
        check(rs.retainBorrow()) { CLOSED_MSG }
        return try {
            if (size == 0) {
                ByteArray(0)
            } else {
                GoCallFrame.readRawBytes(GoCallFrame.wrapNativeBuffer(addr, size))
            }
        } finally {
            rs.releaseBorrow()
        }
    }

    /**
     * Retains an active native borrow for a generated Go call and returns the native base address
     * (`0L` for zero-length buffers). Callers must pair every successful call with [releaseBorrow].
     */
    fun borrowAddressAndRetain(): Long {
        val rs = releaseState ?: return 0L
        check(rs.retainBorrow()) { CLOSED_MSG }
        return addr
    }

    /** Releases a borrow previously acquired via [borrowAddressAndRetain]. */
    fun releaseBorrow() {
        releaseState?.releaseBorrow()
    }

    override fun close() {
        val rs = releaseState ?: return
        rs.closeOwner()
        cleanable?.clean()
    }

    private fun checkOpen() {
        val rs = releaseState ?: return
        check(!rs.isOwnerClosed()) { CLOSED_MSG }
    }

    // Separate non-inner state registered with SystemCleaner so GC can collect OwnedNativeBuffer.
    private class ReleaseState(private val addr: Long, private val pinId: Long) : Runnable {
        // Bit 31: owner closed; bits 0..30: active refs (1 for owner + 1 per in-flight borrow).
        private val state = AtomicInteger(1)
        private val freed = AtomicBoolean(false)

        val hasNativeBacking: Boolean
            get() = pinId != 0L || addr != 0L

        fun isOwnerClosed(): Boolean = (state.get() and OWNER_CLOSED_BIT) != 0

        fun retainBorrow(): Boolean {
            while (true) {
                val cur = state.get()
                if ((cur and OWNER_CLOSED_BIT) != 0) return false
                val refs = cur and REF_COUNT_MASK
                check(refs in 1 until REF_COUNT_MASK) {
                    "OwnedNativeBuffer refcount out of range: $refs"
                }
                if (state.compareAndSet(cur, cur + 1)) return true
            }
        }

        fun releaseBorrow() {
            while (true) {
                val cur = state.get()
                val refs = cur and REF_COUNT_MASK
                val minRefs = if ((cur and OWNER_CLOSED_BIT) == 0) 2 else 1
                check(refs >= minRefs) { "OwnedNativeBuffer borrow underflow" }
                val next = (cur and OWNER_CLOSED_BIT) or (refs - 1)
                if (state.compareAndSet(cur, next)) {
                    if (refs == 1) freeNativeOnce()
                    return
                }
            }
        }

        fun closeOwner() {
            while (true) {
                val cur = state.get()
                if ((cur and OWNER_CLOSED_BIT) != 0) return
                val refs = cur and REF_COUNT_MASK
                val next = OWNER_CLOSED_BIT or (refs - 1)
                if (state.compareAndSet(cur, next)) {
                    if (refs == 1) freeNativeOnce()
                    return
                }
            }
        }

        override fun run() {
            closeOwner()
        }

        private fun freeNativeOnce() {
            if (!freed.compareAndSet(false, true)) return
            if (pinId != 0L) {
                GoRuntime.releasePin(pinId)
            } else if (addr != 0L) {
                Native.free(addr)
            }
        }
    }

    companion object {
        private const val OWNER_CLOSED_BIT: Int = Int.MIN_VALUE
        private const val REF_COUNT_MASK: Int = Int.MAX_VALUE
        private const val CLOSED_MSG: String = "OwnedNativeBuffer is closed"

        private val EMPTY: OwnedNativeBuffer = OwnedNativeBuffer(
            size = 0,
            addr = 0L,
            writable = false,
            releaseState = null,
        )

        fun empty(): OwnedNativeBuffer = EMPTY

        fun allocate(size: Int): OwnedNativeBuffer {
            require(size >= 0) { "OwnedNativeBuffer size must be non-negative: $size" }
            if (size == 0) {
                return OwnedNativeBuffer(
                    size = 0,
                    addr = 0L,
                    writable = true,
                    releaseState = ReleaseState(addr = 0L, pinId = 0L),
                )
            }
            val addr = GoCallFrame.allocNative(size)
            val rs = try {
                ReleaseState(addr = addr, pinId = 0L)
            } catch (t: Throwable) {
                GoCallFrame.freeNative(addr)
                throw t
            }
            return try {
                OwnedNativeBuffer(size = size, addr = addr, writable = true, releaseState = rs)
            } catch (t: Throwable) {
                rs.closeOwner()
                throw t
            }
        }

        internal fun fromGoPin(pinId: Long, addr: Long, len: Int): OwnedNativeBuffer {
            if (len == 0 && pinId == 0L) return EMPTY
            if (len <= 0) {
                if (pinId != 0L) GoRuntime.releasePin(pinId)
                if (len == 0) return EMPTY
                throw GoException("Invalid owned native buffer length: $len")
            }
            if (addr == 0L || pinId == 0L) {
                if (pinId != 0L) GoRuntime.releasePin(pinId)
                throw GoException(
                    "Invalid owned native buffer pointer (addr=$addr, pinId=$pinId, len=$len)",
                )
            }
            val rs = try {
                ReleaseState(addr = addr, pinId = pinId)
            } catch (t: Throwable) {
                GoRuntime.releasePin(pinId)
                throw t
            }
            return try {
                OwnedNativeBuffer(size = len, addr = addr, writable = false, releaseState = rs)
            } catch (t: Throwable) {
                rs.closeOwner()
                throw t
            }
        }
    }
}
