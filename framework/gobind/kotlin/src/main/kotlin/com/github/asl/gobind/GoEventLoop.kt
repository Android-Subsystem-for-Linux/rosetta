package com.github.asl.gobind

import android.os.MessageQueue
import android.os.ParcelFileDescriptor
import com.github.asl.foundation.os.QueuedWork
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Unidirectional Go -> Kotlin event loop backed by a 64 KiB shared native buffer and 1 KiB
 * `ackPins` batch buffer.
 *
 * Adopts the Go wake fd and attaches it directly to [QueuedWork.queue] via
 * [MessageQueue.addOnFileDescriptorEventListener] (zero extra persistent threads, bounded batches
 * per turn, no user code executed on the `QueuedWork` thread).
 */
internal class GoEventLoop(private val handler: EventHandler) {
    internal interface EventHandler {
        fun onGoDone(
            callId: Long,
            status: Int,
            scalar: Long,
            data: ByteBuffer,
            owned: OwnedNativeBuffer?,
        )

        fun onCancelKotlinCall(cbId: Long)

        fun onDropKotlinHandle(handle: Long)

        fun onInvokeKotlinSync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
        )

        fun onInvokeKotlinAsync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
        )
    }

    private var sharedBufAddr: Long = 0L
    private var sharedBuf: ByteBuffer = GoCallFrame.EMPTY_BUFFER
    private var inlineView: ByteBuffer = GoCallFrame.EMPTY_BUFFER
    private var ackPinsAddr: Long = 0L
    private var ackPinsBuf: ByteBuffer = GoCallFrame.EMPTY_BUFFER
    private var pendingAckCount: Int = 0

    fun start(dupFd: Int) {
        val pfd = ParcelFileDescriptor.adoptFd(dupFd)
        try {
            allocateBuffers()
            // Adopted PFD is retained by the listener closure until unregistration so GC cannot
            // finalize and close dupFd while ALooper is polling pfd.fileDescriptor.
            QueuedWork.queue.addOnFileDescriptorEventListener(
                pfd.fileDescriptor,
                MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT,
            ) { _, _ -> onLooperFdReadable(pfd) }
        } catch (t: Throwable) {
            freeBuffers()
            closeQuietly(pfd)
            throw t
        }
    }

    private fun allocateBuffers() {
        val shared = GoCallFrame.allocNative(SHARED_BUF_CAP)
        val acks = try {
            GoCallFrame.allocNative(MAX_ACK_PINS * Long.SIZE_BYTES)
        } catch (t: Throwable) {
            GoCallFrame.freeNative(shared)
            throw t
        }
        sharedBufAddr = shared
        ackPinsAddr = acks
        sharedBuf = GoCallFrame.wrapNativeBuffer(shared, SHARED_BUF_CAP)
        inlineView = sharedBuf.duplicate().asReadOnlyBuffer().order(ByteOrder.nativeOrder())
        ackPinsBuf = GoCallFrame.wrapNativeBuffer(acks, MAX_ACK_PINS * Long.SIZE_BYTES)
        pendingAckCount = 0
    }

    private fun freeBuffers() {
        val shared = sharedBufAddr
        val acks = ackPinsAddr
        sharedBufAddr = 0L
        ackPinsAddr = 0L
        sharedBuf = GoCallFrame.EMPTY_BUFFER
        inlineView = GoCallFrame.EMPTY_BUFFER
        ackPinsBuf = GoCallFrame.EMPTY_BUFFER
        pendingAckCount = 0
        if (acks != 0L) GoCallFrame.freeNative(acks)
        if (shared != 0L) GoCallFrame.freeNative(shared)
    }

    private fun onLooperFdReadable(pfd: ParcelFileDescriptor): Int {
        var batches = 0
        while (batches < MAX_BATCHES_PER_TURN) {
            val ackCount = pendingAckCount
            pendingAckCount = 0
            val n = GoRuntime.NativeBridge.gobind_drain_events(
                sharedBufAddr,
                SHARED_BUF_CAP,
                ackPinsAddr,
                ackCount,
            )
            if (n < 0) {
                QueuedWork.queue.removeOnFileDescriptorEventListener(pfd.fileDescriptor)
                closeQuietly(pfd)
                return 0
            }
            if (n == 0) {
                break
            }
            parseBatch(sharedBuf, inlineView, n, handler, ::recordAckPin)
            batches++
        }
        flushPendingAcks()
        return MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT
    }

    private fun recordAckPin(pinId: Long) {
        ackPinsBuf.putLong(pendingAckCount * Long.SIZE_BYTES, pinId)
        pendingAckCount++
        if (pendingAckCount == MAX_ACK_PINS) {
            flushPendingAcks()
        }
    }

    private fun flushPendingAcks() {
        val count = pendingAckCount
        if (count == 0) return
        pendingAckCount = 0
        GoRuntime.NativeBridge.gobind_drain_events(0L, 0, ackPinsAddr, count)
    }

    private fun closeQuietly(pfd: ParcelFileDescriptor) {
        try {
            pfd.close()
        } catch (_: Throwable) {
            // Closing an adopted wake FD on teardown/shutdown is best-effort.
        }
    }

    companion object {
        const val HEADER_SIZE: Int = 56
        const val SHARED_BUF_CAP: Int = 65536
        const val MAX_ACK_PINS: Int = 128
        private const val MAX_BATCHES_PER_TURN: Int = 4

        const val EV_GO_DONE: Int = 1
        const val EV_CANCEL_KT: Int = 2
        const val EV_DROP_KT_HANDLE: Int = 3
        const val EV_INVOKE_KT_SYNC: Int = 4
        const val EV_INVOKE_KT_ASYNC: Int = 5

        const val FLAG_INLINE: Int = 1
        const val FLAG_GO_PIN: Int = 2
        const val FLAG_OWNED: Int = 4

        internal fun alignUp8(n: Int): Int = (n + 7) and 7.inv()

        internal fun parseBatch(
            buf: ByteBuffer,
            inlineView: ByteBuffer,
            totalBytes: Int,
            handler: EventHandler,
            onAckPin: (Long) -> Unit,
        ) {
            var offset = 0
            while (offset + HEADER_SIZE <= totalBytes) {
                val kind = buf.getInt(offset)
                val aux = buf.getInt(offset + 4)
                val id = buf.getLong(offset + 8)
                val argA = buf.getLong(offset + 16)
                val argB = buf.getLong(offset + 24)
                val dataAddr = buf.getLong(offset + 32)
                val pinId = buf.getLong(offset + 40)
                val dataLen = buf.getInt(offset + 48)
                val flags = buf.getInt(offset + 52)

                val isInline = (flags and FLAG_INLINE) != 0
                val payloadStart = offset + HEADER_SIZE
                val nextOffset = if (isInline) {
                    if (dataLen < 0 || dataLen > totalBytes - payloadStart) break
                    payloadStart + alignUp8(dataLen)
                } else {
                    payloadStart
                }

                dispatchEvent(
                    kind = kind,
                    aux = aux,
                    id = id,
                    argA = argA,
                    argB = argB,
                    dataAddr = dataAddr,
                    pinId = pinId,
                    dataLen = dataLen,
                    flags = flags,
                    payloadStart = payloadStart,
                    inlineView = inlineView,
                    handler = handler,
                    onAckPin = onAckPin,
                )
                offset = nextOffset
            }
        }

        private fun dispatchEvent(
            kind: Int,
            aux: Int,
            id: Long,
            argA: Long,
            argB: Long,
            dataAddr: Long,
            pinId: Long,
            dataLen: Int,
            flags: Int,
            payloadStart: Int,
            inlineView: ByteBuffer,
            handler: EventHandler,
            onAckPin: (Long) -> Unit,
        ) {
            val isInline = (flags and FLAG_INLINE) != 0
            val isGoPin = (flags and FLAG_GO_PIN) != 0
            val isOwned = (flags and FLAG_OWNED) != 0
            val transferOwned = kind == EV_GO_DONE && aux == GoRuntime.STATUS_OK && isOwned
            val ackPinAfter = isGoPin && !transferOwned && pinId != 0L
            try {
                when (kind) {
                    EV_GO_DONE -> dispatchGoDone(
                        callId = id,
                        status = aux,
                        scalar = argA,
                        isInline = isInline,
                        isGoPin = isGoPin,
                        transferOwned = transferOwned,
                        payloadStart = payloadStart,
                        dataAddr = dataAddr,
                        pinId = pinId,
                        dataLen = dataLen,
                        inlineView = inlineView,
                        handler = handler,
                    )

                    EV_CANCEL_KT -> handler.onCancelKotlinCall(id)

                    EV_DROP_KT_HANDLE -> handler.onDropKotlinHandle(id)

                    EV_INVOKE_KT_SYNC, EV_INVOKE_KT_ASYNC -> {
                        val argsBuf = resolvePayloadBuffer(
                            isInline,
                            isGoPin,
                            payloadStart,
                            dataAddr,
                            dataLen,
                            inlineView,
                        )
                        if (kind == EV_INVOKE_KT_SYNC) {
                            handler.onInvokeKotlinSync(id, aux, argA, argB, argsBuf)
                        } else {
                            handler.onInvokeKotlinAsync(id, aux, argA, argB, argsBuf)
                        }
                    }
                }
            } catch (t: Throwable) {
                GoRuntime.reportCallbackThrowable(t)
            } finally {
                if (ackPinAfter) {
                    onAckPin(pinId)
                }
            }
        }

        private fun dispatchGoDone(
            callId: Long,
            status: Int,
            scalar: Long,
            isInline: Boolean,
            isGoPin: Boolean,
            transferOwned: Boolean,
            payloadStart: Int,
            dataAddr: Long,
            pinId: Long,
            dataLen: Int,
            inlineView: ByteBuffer,
            handler: EventHandler,
        ) {
            val owned = if (transferOwned) {
                if (isGoPin) {
                    OwnedNativeBuffer.fromGoPin(pinId, dataAddr, dataLen)
                } else {
                    OwnedNativeBuffer.empty()
                }
            } else {
                null
            }
            val data = if (transferOwned) {
                GoCallFrame.EMPTY_BUFFER
            } else {
                resolvePayloadBuffer(isInline, isGoPin, payloadStart, dataAddr, dataLen, inlineView)
            }
            try {
                handler.onGoDone(callId, status, scalar, data, owned)
            } catch (t: Throwable) {
                owned?.close()
                throw t
            }
        }

        private fun resolvePayloadBuffer(
            isInline: Boolean,
            isGoPin: Boolean,
            payloadStart: Int,
            dataAddr: Long,
            dataLen: Int,
            inlineView: ByteBuffer,
        ): ByteBuffer {
            if (dataLen <= 0) return GoCallFrame.EMPTY_BUFFER
            if (isInline) {
                inlineView.clear()
                inlineView.limit(payloadStart + dataLen)
                inlineView.position(payloadStart)
                return inlineView
            }
            if (isGoPin) {
                return GoCallFrame.wrapNativeBuffer(dataAddr, dataLen)
            }
            return GoCallFrame.EMPTY_BUFFER
        }
    }
}
