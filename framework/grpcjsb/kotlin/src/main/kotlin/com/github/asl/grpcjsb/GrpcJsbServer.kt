package com.github.asl.grpcjsb

import android.util.Log
import com.github.asl.foundation.os.DefaultScheduledExecutor
import com.github.asl.grpcjsb.proto.ClientFrame
import com.github.asl.grpcjsb.proto.CloseCall
import com.github.asl.grpcjsb.proto.MetadataEntry
import com.github.asl.grpcjsb.proto.ServerFrame
import com.google.protobuf.InvalidProtocolBufferException
import io.grpc.Attributes
import io.grpc.BindableService
import io.grpc.HandlerRegistry
import io.grpc.Server
import io.grpc.ServerCallHandler
import io.grpc.ServerInterceptor
import io.grpc.ServerInterceptors
import io.grpc.ServerMethodDefinition
import io.grpc.ServerServiceDefinition
import io.grpc.Status
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor

/**
 * In-process [io.grpc.Server] speaking multiplexed `grpcjsb.ClientFrame` / `grpcjsb.ServerFrame`
 * frames over arbitrary binary transports (such as Android WebView bridges).
 */
class GrpcJsbServer private constructor(
    staticServices: List<ServerServiceDefinition>,
    private val fallbackRegistries: List<HandlerRegistry>,
    private val interceptors: List<ServerInterceptor>,
    private val executor: Executor,
    private val deadlineScheduler: ScheduledExecutorService,
) : Server() {
    class Builder {
        private val services = ArrayList<ServerServiceDefinition>()
        private val fallbackRegistries = ArrayList<HandlerRegistry>()
        private val interceptors = ArrayList<ServerInterceptor>()
        private var deadlineScheduler: ScheduledExecutorService = DefaultScheduledExecutor

        fun addService(service: BindableService): Builder = addService(service.bindService())

        fun addService(service: ServerServiceDefinition): Builder = apply {
            services += service
        }

        fun fallbackHandlerRegistry(registry: HandlerRegistry): Builder = apply {
            fallbackRegistries += registry
        }

        fun intercept(interceptor: ServerInterceptor): Builder = apply {
            interceptors += interceptor
        }

        internal fun deadlineScheduler(scheduler: ScheduledExecutorService): Builder = apply {
            deadlineScheduler = scheduler
        }

        fun build(): GrpcJsbServer = GrpcJsbServer(
            staticServices = services.toList(),
            fallbackRegistries = fallbackRegistries.toList(),
            interceptors = interceptors.toList(),
            executor = Dispatchers.IO.asExecutor(),
            deadlineScheduler = deadlineScheduler,
        )
    }

    /** One multiplexed peer connection (e.g. a single WebView document lifecycle). */
    inner class Connection internal constructor(
        private val transport: GrpcJsbFrameTransport,
        private val attributes: Attributes,
        private val authority: String?,
    ) : AutoCloseable {
        private val closed = AtomicBoolean(false)
        private val streams = ConcurrentHashMap<Int, GrpcJsbServerCall<*, *>>()

        fun onClientFrame(frameBytes: ByteArray) {
            val frame = try {
                ClientFrame.parseFrom(frameBytes)
            } catch (error: InvalidProtocolBufferException) {
                Log.w("GrpcJsbServer", "Ignoring malformed ClientFrame", error)
                return
            }
            val streamId = frame.streamId
            if (streamId == 0) return

            when (frame.kindCase) {
                ClientFrame.KindCase.START -> startStream(
                    streamId = streamId,
                    methodName = frame.start.method,
                    headerEntries = frame.start.headersList,
                    timeoutMs = frame.start.timeoutMs,
                )

                ClientFrame.KindCase.MESSAGE -> streams[streamId]
                    ?.onClientMessage(frame.message.toByteArray())

                ClientFrame.KindCase.HALF_CLOSE -> streams[streamId]?.onClientHalfClose()

                ClientFrame.KindCase.CANCEL -> streams.remove(streamId)
                    ?.onClientCancel("Cancelled by client")

                ClientFrame.KindCase.KIND_NOT_SET, null -> Unit
            }
        }

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            connections.remove(this)
            val active = streams.values.toList()
            streams.clear()
            for (call in active) {
                call.onClientCancel("Connection closed")
            }
            checkTerminated()
        }

        internal fun hasActiveStreams(): Boolean = streams.isNotEmpty()

        private fun startStream(
            streamId: Int,
            methodName: String,
            headerEntries: List<MetadataEntry>,
            timeoutMs: Long,
        ) {
            if (closed.get() || shutdownFlag.get()) {
                sendImmediateClose(
                    streamId,
                    Status.UNAVAILABLE.withDescription("Server is shut down"),
                )
                return
            }
            val resolved = resolveMethod(methodName, authority)
            if (resolved == null) {
                sendImmediateClose(
                    streamId,
                    Status.UNIMPLEMENTED.withDescription("Method not found: $methodName"),
                )
                return
            }
            launchCall(streamId, resolved, headerEntries, timeoutMs)
        }

        private fun <ReqT, RespT> launchCall(
            streamId: Int,
            resolved: ResolvedMethod<ReqT, RespT>,
            headerEntries: List<MetadataEntry>,
            timeoutMs: Long,
        ) {
            val call = GrpcJsbServerCall(
                streamId = streamId,
                descriptor = resolved.definition.methodDescriptor,
                transport = transport,
                callAttributes = attributes,
                callAuthority = authority,
                delegateExecutor = executor,
                deadlineScheduler = deadlineScheduler,
                timeoutMs = timeoutMs,
                onTerminal = {
                    streams.remove(streamId)
                    checkTerminated()
                },
            )
            if (streams.putIfAbsent(streamId, call) != null) {
                call.discard()
                sendImmediateClose(
                    streamId,
                    Status.ALREADY_EXISTS.withDescription("Duplicate stream id: $streamId"),
                )
                return
            }
            if (closed.get() || shutdownFlag.get()) {
                if (streams.remove(streamId, call)) {
                    call.discard()
                    sendImmediateClose(
                        streamId,
                        Status.UNAVAILABLE.withDescription("Server is shut down"),
                    )
                }
                return
            }
            val handler = if (resolved.alreadyIntercepted) {
                resolved.definition.serverCallHandler
            } else {
                wrapHandler(resolved.definition.serverCallHandler)
            }
            call.start(handler, MetadataCodec.toGrpc(headerEntries))
        }

        private fun sendImmediateClose(streamId: Int, status: Status) {
            val frame = ServerFrame.newBuilder()
                .setStreamId(streamId)
                .setClose(
                    CloseCall.newBuilder()
                        .setStatusCode(status.code.value())
                        .setStatusMessage(status.description.orEmpty()),
                )
                .build()
            transport.sendServerFrame(frame.toByteArray())
        }
    }

    private data class ResolvedMethod<ReqT, RespT>(
        val definition: ServerMethodDefinition<ReqT, RespT>,
        val alreadyIntercepted: Boolean,
    )

    private val lifecycleLock = Any()
    private val staticIndex: ServiceMethodIndex = ServiceMethodIndex.fromDefinitions(
        staticServices.map {
            if (interceptors.isEmpty()) it else ServerInterceptors.intercept(it, interceptors)
        },
    )
    private val connections = ConcurrentHashMap.newKeySet<Connection>()
    private val startedFlag = AtomicBoolean(false)
    private val shutdownFlag = AtomicBoolean(false)
    private val terminatedFlag = AtomicBoolean(false)
    private val terminatedLatch = CountDownLatch(1)

    override fun start(): Server {
        synchronized(lifecycleLock) {
            check(!terminatedFlag.get()) { "GrpcJsbServer already terminated" }
            check(!startedFlag.get()) { "GrpcJsbServer already started" }
            startedFlag.set(true)
        }
        return this
    }

    override fun getPort(): Int = -1

    override fun getServices(): List<ServerServiceDefinition> = immutableServices + mutableServices

    override fun getImmutableServices(): List<ServerServiceDefinition> = staticIndex.services

    override fun getMutableServices(): List<ServerServiceDefinition> =
        fallbackRegistries.flatMap { it.services }

    override fun shutdown(): Server {
        shutdownFlag.set(true)
        checkTerminated()
        return this
    }

    override fun shutdownNow(): Server {
        shutdownFlag.set(true)
        for (connection in connections.toList()) {
            connection.close()
        }
        checkTerminated()
        return this
    }

    override fun isShutdown(): Boolean = shutdownFlag.get()

    override fun isTerminated(): Boolean = terminatedFlag.get()

    override fun awaitTermination(timeout: Long, unit: TimeUnit): Boolean =
        terminatedLatch.await(timeout, unit)

    override fun awaitTermination() {
        terminatedLatch.await()
    }

    fun openConnection(
        transport: GrpcJsbFrameTransport,
        attributes: Attributes = Attributes.EMPTY,
        authority: String? = null,
    ): Connection {
        check(startedFlag.get()) { "GrpcJsbServer must be started before opening connections" }
        check(!shutdownFlag.get()) { "GrpcJsbServer is shut down" }
        val connection = Connection(transport, attributes, authority)
        connections.add(connection)
        if (shutdownFlag.get()) {
            connection.close()
        }
        return connection
    }

    private fun resolveMethod(methodName: String, authority: String?): ResolvedMethod<*, *>? {
        staticIndex.methods[methodName]?.let {
            return ResolvedMethod(it, alreadyIntercepted = true)
        }
        for (registry in fallbackRegistries) {
            registry.lookupMethod(methodName, authority)?.let {
                return ResolvedMethod(it, alreadyIntercepted = false)
            }
        }
        return null
    }

    private fun <ReqT, RespT> wrapHandler(
        handler: ServerCallHandler<ReqT, RespT>,
    ): ServerCallHandler<ReqT, RespT> = interceptors.fold(handler) { next, interceptor ->
        ServerCallHandler { call, headers -> interceptor.interceptCall(call, headers, next) }
    }

    private fun checkTerminated() {
        if (!shutdownFlag.get()) return
        val anyStreams = connections.any { it.hasActiveStreams() }
        if (!anyStreams && terminatedFlag.compareAndSet(false, true)) {
            terminatedLatch.countDown()
        }
    }

    companion object {
        fun builder(): Builder = Builder()
    }
}
