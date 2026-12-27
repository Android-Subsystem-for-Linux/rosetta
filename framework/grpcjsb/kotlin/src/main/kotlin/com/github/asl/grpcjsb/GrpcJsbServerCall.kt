package com.github.asl.grpcjsb

import com.github.asl.grpcjsb.proto.CloseCall
import com.github.asl.grpcjsb.proto.ResponseHeaders
import com.github.asl.grpcjsb.proto.ServerFrame
import com.google.protobuf.ByteString
import io.grpc.Attributes
import io.grpc.Context
import io.grpc.Metadata
import io.grpc.MethodDescriptor
import io.grpc.ServerCall
import io.grpc.ServerCallHandler
import io.grpc.Status
import io.grpc.StatusException
import io.grpc.StatusRuntimeException
import java.io.ByteArrayInputStream
import java.util.concurrent.Executor
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

internal class GrpcJsbServerCall<ReqT, RespT>(
    private val streamId: Int,
    private val descriptor: MethodDescriptor<ReqT, RespT>,
    private val transport: GrpcJsbFrameTransport,
    private val callAttributes: Attributes,
    private val callAuthority: String?,
    delegateExecutor: Executor,
    deadlineScheduler: ScheduledExecutorService,
    private val timeoutMs: Long,
    private val onTerminal: () -> Unit,
) : ServerCall<ReqT, RespT>() {
    private val serialExecutor = SerialExecutor(delegateExecutor)
    private val cancellableContext: Context.CancellableContext = if (timeoutMs > 0L) {
        Context.ROOT.withDeadlineAfter(timeoutMs, TimeUnit.MILLISECONDS, deadlineScheduler)
    } else {
        Context.ROOT.withCancellation()
    }
    private val stateLock = Any()
    private val sendLock = Any()

    private val pendingMessages = ArrayDeque<ByteArray>()
    private var pendingBytes = 0L
    private var listener: Listener<ReqT>? = null
    private var requested = 0L
    private var halfCloseReceived = false
    private var halfCloseDelivered = false
    private var headersSent = false
    private var cancelDelivered = false

    @Volatile
    private var closed = false

    @Volatile
    private var cancelled = false

    init {
        if (timeoutMs > 0L) {
            cancellableContext.addListener(
                { context ->
                    if (context.cancellationCause() is TimeoutException) {
                        onDeadlineExceeded()
                    }
                },
                serialExecutor,
            )
        }
    }

    override fun getMethodDescriptor(): MethodDescriptor<ReqT, RespT> = descriptor

    override fun getAttributes(): Attributes = callAttributes

    override fun getAuthority(): String? = callAuthority

    override fun isCancelled(): Boolean = cancelled || cancellableContext.isCancelled

    override fun isReady(): Boolean = !closed && !cancelled

    override fun request(numMessages: Int) {
        require(numMessages > 0) { "numMessages must be positive: $numMessages" }
        val shouldDrain = synchronized(stateLock) {
            if (closed || cancelled) return
            requested = (requested + numMessages).coerceAtMost(Int.MAX_VALUE.toLong())
            listener != null
        }
        if (shouldDrain) {
            serialExecutor.execute(::drainOnSerialThread)
        }
    }

    override fun sendHeaders(headers: Metadata) {
        synchronized(sendLock) {
            if (closed || cancelled) return
            check(!headersSent) { "sendHeaders already called for stream $streamId" }
            headersSent = true
            val frame = ServerFrame.newBuilder()
                .setStreamId(streamId)
                .setHeaders(
                    ResponseHeaders.newBuilder()
                        .addAllHeaders(MetadataCodec.toProto(headers)),
                )
                .build()
            transport.sendServerFrame(frame.toByteArray())
        }
    }

    override fun sendMessage(message: RespT) {
        synchronized(sendLock) {
            if (closed || cancelled) return
            check(headersSent) {
                "sendHeaders must be called before sendMessage for stream $streamId"
            }
            val payload = descriptor.responseMarshaller.stream(message).use { it.readBytes() }
            val frame = ServerFrame.newBuilder()
                .setStreamId(streamId)
                .setMessage(ByteString.copyFrom(payload))
                .build()
            transport.sendServerFrame(frame.toByteArray())
        }
    }

    override fun close(status: Status, trailers: Metadata) {
        val wasCancelled: Boolean
        val activeListener: Listener<ReqT>?
        synchronized(stateLock) {
            if (closed) return
            closed = true
            pendingMessages.clear()
            pendingBytes = 0L
            wasCancelled = cancelled
            activeListener = listener
        }
        onTerminal()
        if (wasCancelled) return

        sendCloseFrame(status, trailers)

        val cancelCause = if (status.isOk) null else status.asRuntimeException()
        if (activeListener != null) {
            serialExecutor.execute {
                try {
                    cancellableContext.run { activeListener.onComplete() }
                } finally {
                    cancellableContext.cancel(cancelCause)
                }
            }
        } else {
            cancellableContext.cancel(cancelCause)
        }
    }

    fun start(handler: ServerCallHandler<ReqT, RespT>, headers: Metadata) {
        serialExecutor.execute {
            if (closed || cancelled) {
                cancellableContext.close()
                return@execute
            }
            val created = try {
                cancellableContext.call { handler.startCall(this, headers) }
            } catch (error: Exception) {
                closeWithFailure(error)
                return@execute
            }
            val shouldCancel: Boolean
            val shouldComplete: Boolean
            synchronized(stateLock) {
                listener = created
                shouldCancel = cancelled
                shouldComplete = closed && !cancelled
            }
            when {
                shouldCancel -> deliverCancelOnce(created)

                shouldComplete -> {
                    try {
                        cancellableContext.run { created.onComplete() }
                    } finally {
                        cancellableContext.close()
                    }
                }

                else -> {
                    try {
                        cancellableContext.run { created.onReady() }
                    } catch (error: Exception) {
                        closeWithFailure(error)
                        return@execute
                    }
                    drainOnSerialThread()
                }
            }
        }
    }

    fun onClientMessage(payload: ByteArray) {
        var overflow = false
        val shouldDrain = synchronized(stateLock) {
            if (closed || cancelled || halfCloseReceived) return
            if (pendingBytes + payload.size > MAX_PENDING_MESSAGE_BYTES) {
                overflow = true
                false
            } else {
                pendingMessages.addLast(payload)
                pendingBytes += payload.size
                listener != null && requested > 0
            }
        }
        if (overflow) {
            close(
                Status.RESOURCE_EXHAUSTED.withDescription(
                    "Pending message buffer exceeded $MAX_PENDING_MESSAGE_BYTES bytes",
                ),
                Metadata(),
            )
            return
        }
        if (shouldDrain) {
            serialExecutor.execute(::drainOnSerialThread)
        }
    }

    fun onClientHalfClose() {
        val shouldDrain = synchronized(stateLock) {
            if (closed || cancelled || halfCloseReceived) return
            halfCloseReceived = true
            listener != null && pendingMessages.isEmpty()
        }
        if (shouldDrain) {
            serialExecutor.execute(::drainOnSerialThread)
        }
    }

    fun discard() {
        cancellableContext.close()
    }

    fun onClientCancel(reason: String) {
        val activeListener: Listener<ReqT>?
        synchronized(stateLock) {
            if (closed || cancelled) return
            cancelled = true
            pendingMessages.clear()
            pendingBytes = 0L
            activeListener = listener
        }
        onTerminal()
        cancellableContext.cancel(Status.CANCELLED.withDescription(reason).asRuntimeException())
        if (activeListener != null) {
            serialExecutor.execute { deliverCancelOnce(activeListener) }
        }
    }

    private fun onDeadlineExceeded() {
        val activeListener: Listener<ReqT>?
        synchronized(stateLock) {
            if (closed || cancelled) return
            closed = true
            cancelled = true
            pendingMessages.clear()
            pendingBytes = 0L
            activeListener = listener
        }
        onTerminal()
        sendCloseFrame(
            Status.DEADLINE_EXCEEDED.withDescription("Deadline exceeded (${timeoutMs}ms)"),
            Metadata(),
        )
        if (activeListener != null) {
            deliverCancelOnce(activeListener)
        }
    }

    private fun sendCloseFrame(status: Status, trailers: Metadata) {
        synchronized(sendLock) {
            val detail = status.description ?: status.cause?.message.orEmpty()
            val frame = ServerFrame.newBuilder()
                .setStreamId(streamId)
                .setClose(
                    CloseCall.newBuilder()
                        .setStatusCode(status.code.value())
                        .setStatusMessage(detail)
                        .addAllTrailers(MetadataCodec.toProto(trailers)),
                )
                .build()
            transport.sendServerFrame(frame.toByteArray())
        }
    }

    private fun deliverCancelOnce(activeListener: Listener<ReqT>) {
        val runNow = synchronized(stateLock) {
            if (cancelDelivered) {
                false
            } else {
                cancelDelivered = true
                true
            }
        }
        if (runNow) {
            cancellableContext.run { activeListener.onCancel() }
        }
    }

    private fun drainOnSerialThread() {
        while (true) {
            val nextMessage: ByteArray?
            val deliverHalfClose: Boolean
            val activeListener: Listener<ReqT>
            synchronized(stateLock) {
                activeListener = listener ?: return
                if (closed || cancelled) return
                if (requested > 0 && pendingMessages.isNotEmpty()) {
                    requested--
                    nextMessage = pendingMessages.removeFirst()
                    pendingBytes -= nextMessage.size
                    deliverHalfClose = false
                } else if (halfCloseReceived && !halfCloseDelivered && pendingMessages.isEmpty()) {
                    halfCloseDelivered = true
                    nextMessage = null
                    deliverHalfClose = true
                } else {
                    return
                }
            }
            try {
                if (nextMessage != null) {
                    val parsed = descriptor.requestMarshaller.parse(
                        ByteArrayInputStream(nextMessage),
                    )
                    cancellableContext.run { activeListener.onMessage(parsed) }
                } else if (deliverHalfClose) {
                    cancellableContext.run { activeListener.onHalfClose() }
                }
            } catch (error: Exception) {
                closeWithFailure(error)
                return
            }
        }
    }

    private fun closeWithFailure(error: Exception) {
        val status = when (error) {
            is StatusException,
            is StatusRuntimeException,
            -> Status.fromThrowable(error)

            else ->
                Status.INTERNAL
                    .withDescription(error.message ?: error.javaClass.simpleName)
                    .withCause(error)
        }
        val trailers = Status.trailersFromThrowable(error) ?: Metadata()
        close(status, trailers)
    }

    private class SerialExecutor(private val delegate: Executor) : Executor {
        private val lock = Any()
        private val queue = ArrayDeque<Runnable>()
        private var running = false

        override fun execute(command: Runnable) {
            val shouldSchedule = synchronized(lock) {
                queue.addLast(command)
                if (running) {
                    false
                } else {
                    running = true
                    true
                }
            }
            if (shouldSchedule) {
                try {
                    delegate.execute(::runLoop)
                } catch (error: RuntimeException) {
                    synchronized(lock) { running = false }
                    throw error
                }
            }
        }

        private fun runLoop() {
            while (true) {
                val next = synchronized(lock) {
                    if (queue.isEmpty()) {
                        running = false
                        return
                    }
                    queue.removeFirst()
                }
                try {
                    next.run()
                } catch (error: Throwable) {
                    val reschedule = synchronized(lock) {
                        if (queue.isEmpty()) {
                            running = false
                            false
                        } else {
                            true
                        }
                    }
                    if (reschedule) {
                        delegate.execute(::runLoop)
                    }
                    throw error
                }
            }
        }
    }

    private companion object {
        const val MAX_PENDING_MESSAGE_BYTES = 16L * 1024L * 1024L
    }
}
