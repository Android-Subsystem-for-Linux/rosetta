package com.github.rosetta.workers

import android.os.Looper
import android.os.MessageQueue.OnFileDescriptorEventListener
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.workers.parcel.SharedByteStream
import com.github.rosetta.workers.runsc.RunscEdgeGrpcKt
import com.github.rosetta.workers.runsc.RunscEdgeProto
import com.google.protobuf.ByteString
import io.grpc.CallOptions
import io.grpc.Channel as GrpcChannel
import io.grpc.ClientCall
import io.grpc.ClientInterceptor
import io.grpc.ConnectivityState
import io.grpc.ForwardingClientCall.SimpleForwardingClientCall
import io.grpc.ForwardingClientCallListener.SimpleForwardingClientCallListener
import io.grpc.ManagedChannel
import io.grpc.Metadata
import io.grpc.MethodDescriptor
import io.grpc.Status
import io.grpc.okhttp.OkHttpChannelBuilder
import java.io.FileDescriptor
import java.io.FileInputStream
import java.io.FileOutputStream
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.resume
import kotlin.time.Duration
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.consumeAsFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** One authenticated CLI stream and its command/stdio children. */
internal class RunscSession(
    private val provider: RunscEdgeProvider,
    private val port: Int,
    private val token: String,
) {
    val output = Channel<RunscEdgeProto.UpFrame>(OUTPUT_QUEUE_CAPACITY)
    val input = Channel<RunscEdgeProto.DownFrame>(INPUT_QUEUE_CAPACITY)
    private val exitQueued = AtomicBoolean(false)
    private val inputStopped = AtomicBoolean(false)
    private val closed = AtomicBoolean(false)
    private lateinit var owner: Job
    private lateinit var endpoint: CompletableDeferred<ISupervisor>
    private lateinit var startReceived: CompletableDeferred<Unit>
    private val controlMutex = Mutex()
    private var pendingStart: CompletableDeferred<RunscEdgeProto.SupervisorStartResult>? = null

    @Volatile
    var commandStarted = false
        private set

    @Volatile
    private var stdio: RunscStdio? = null

    suspend fun run(startupTimeout: Duration) = coroutineScope {
        owner = coroutineContext.job
        endpoint = CompletableDeferred(owner)
        startReceived = CompletableDeferred(owner)
        val channel = OkHttpChannelBuilder.forAddress("127.0.0.1", port)
            .usePlaintext().intercept(disconnectInterceptor()).build()
        try {
            val headers = Metadata().apply { put(TOKEN_METADATA, token) }
            val stub = RunscEdgeGrpcKt.RunscEdgeCoroutineStub(channel)
            val startup = launch { connect(startupTimeout) }
            var command: Job? = null
            stub.attach(output.consumeAsFlow(), headers).collect { frame ->
                when (frame.kindCase) {
                    RunscEdgeProto.DownFrame.KindCase.SUPERVISOR_START_RESULT -> {
                        check(!commandStarted) { "runsc 业务阶段收到启动结果" }
                        val pending = controlMutex.withLock { pendingStart }
                        check(pending != null && pending.complete(frame.supervisorStartResult)) {
                            "runsc 收到无对应请求或重复的启动结果"
                        }
                    }

                    RunscEdgeProto.DownFrame.KindCase.START -> {
                        check(endpoint.isCompleted) { "runsc Start 早于 SupervisorConnected" }
                        val supervisor = endpoint.await()
                        controlMutex.withLock {
                            check(!commandStarted && !exitQueued.get()) { "runsc Start 阶段非法" }
                            commandStarted = true
                            startReceived.complete(Unit)
                        }
                        monitorTransport(channel)
                        command = launch {
                            val code = RunscCommand(
                                supervisor,
                                this@RunscSession,
                            ).execute(frame.start)
                            finish(code)
                        }
                    }

                    else -> {
                        check(commandStarted) { "runsc 启动阶段收到业务输入" }
                        receive(frame)
                    }
                }
            }
            check(exitQueued.get()) { "runsc 未收到退出结果便结束流" }
            startup.join()
            command?.join()
        } finally {
            close()
            channel.shutdownNow()
        }
    }

    // Startup failures use the same Error/Exit path as command failures.
    @Suppress("TooGenericExceptionCaught")
    private suspend fun connect(timeout: Duration) {
        try {
            withTimeout(timeout) {
                val supervisor = provider.connectSupervisor { requestSupervisorStart() }
                endpoint.complete(supervisor)
                output.send(
                    RunscEdgeProto.UpFrame.newBuilder()
                        .setSupervisorConnected(
                            RunscEdgeProto.SupervisorConnected.getDefaultInstance(),
                        ).build(),
                )
                startReceived.await()
            }
        } catch (error: TimeoutCancellationException) {
            currentCoroutineContext().ensureActive()
            fail("runsc 启动超时: ${error.message}")
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            fail("runsc 启动失败: ${error.message ?: error.javaClass.simpleName}")
        }
    }

    private suspend fun requestSupervisorStart() {
        val result = CompletableDeferred<RunscEdgeProto.SupervisorStartResult>(owner)
        controlMutex.withLock {
            check(pendingStart == null) { "runsc 已有未完成启动请求" }
            pendingStart = result
        }
        try {
            output.send(
                RunscEdgeProto.UpFrame.newBuilder()
                    .setStartSupervisor(
                        RunscEdgeProto.StartSupervisor.getDefaultInstance(),
                    ).build(),
            )
            val reply = result.await()
            require(reply.success == reply.error.isEmpty()) { "runsc 启动结果矛盾" }
            check(reply.success) { reply.error }
        } finally {
            controlMutex.withLock { if (pendingStart === result) pendingStart = null }
            result.cancel()
        }
    }

    private suspend fun fail(message: String) {
        controlMutex.withLock {
            // A timeout racing with accepted Start cannot terminate an executing command.
            if (commandStarted || exitQueued.get()) return
            exitQueued.set(true)
        }
        output.send(
            RunscEdgeProto.UpFrame.newBuilder()
                .setError(RunscEdgeProto.EdgeError.newBuilder().setMessage(message)).build(),
        )
        finish(1)
    }

    private suspend fun finish(code: Int) {
        stopInput()
        exitQueued.set(true)
        output.send(
            RunscEdgeProto.UpFrame.newBuilder()
                .setExit(RunscEdgeProto.Exit.newBuilder().setCode(code)).build(),
        )
        output.close()
    }

    fun register(value: RunscStdio) {
        stdio = value
        if (closed.get()) value.close()
    }

    fun stopInput() {
        inputStopped.set(true)
        input.cancel()
        stdio?.closeInput()
    }

    suspend fun relayInput(channel: FileChannel, end: () -> Unit = { channel.close() }) {
        var ended = false
        for (frame in input) {
            if (frame.kindCase == RunscEdgeProto.DownFrame.KindCase.STDIN_EOF) {
                if (!ended) {
                    end()
                    ended = true
                }
                continue
            }
            check(!ended) { "stdin EOF 后收到数据" }
            val bytes = frame.stdin.asReadOnlyByteBuffer()
            runInterruptible { while (bytes.hasRemaining()) channel.write(bytes) }
        }
    }

    suspend fun relayOutput(channel: FileChannel, stderr: Boolean) =
        relayOutput(stderr) { runInterruptible { channel.read(it) } }

    suspend fun relayOutput(stream: SharedByteStream) {
        stream.use { relayOutput(false) { destination -> it.read(destination) } }
    }

    suspend fun relaySocket(socket: ParcelFileDescriptor) = socket.use {
        val fd = it.fileDescriptor
        FileInputStream(fd).use { source ->
            FileOutputStream(fd).use { sink ->
                coroutineScope {
                    val sender = launch {
                        relayInput(sink.channel) { Os.shutdown(fd, OsConstants.SHUT_WR) }
                    }
                    try {
                        relayOutput(source.channel, false)
                        output.send(RunscEdgeProto.UpFrame.newBuilder().setStdoutEof(true).build())
                        awaitSocketClose(fd)
                    } finally {
                        sender.cancel()
                    }
                }
            }
        }
    }

    private suspend fun awaitSocketClose(fd: FileDescriptor) = withContext(Dispatchers.Main) {
        val queue = Looper.getMainLooper().queue
        try {
            suspendCancellableCoroutine<Unit> { wait ->
                // A half-close leaves input readable at EOF. Wait for a hangup or error.
                queue.addOnFileDescriptorEventListener(
                    fd,
                    OnFileDescriptorEventListener.EVENT_ERROR,
                ) { _, _ ->
                    wait.resume(Unit)
                    0
                }
            }
        } finally {
            queue.removeOnFileDescriptorEventListener(fd)
        }
    }

    private suspend fun relayOutput(stderr: Boolean, read: suspend (ByteBuffer) -> Int) {
        val bytes = ByteBuffer.allocateDirect(OUTPUT_CHUNK_BYTES)
        // Buffer's methods are available on API26 without covariant ByteBuffer overrides.
        val state: Buffer = bytes
        while (true) {
            state.clear()
            val count = read(bytes)
            if (count < 0) return
            if (count == 0) continue
            state.flip()
            val payload = ByteString.copyFrom(bytes)
            val frame = RunscEdgeProto.UpFrame.newBuilder()
            if (stderr) frame.stderr = payload else frame.stdout = payload
            output.send(frame.build())
        }
    }

    private suspend fun receive(frame: RunscEdgeProto.DownFrame) {
        when (frame.kindCase) {
            RunscEdgeProto.DownFrame.KindCase.STDIN -> Unit

            RunscEdgeProto.DownFrame.KindCase.STDIN_EOF ->
                require(frame.stdinEof) { "runsc stdin_eof 必须为 true" }

            else -> error("runsc 输入消息非法: ${frame.kindCase}")
        }
        if (inputStopped.get()) return
        try {
            input.send(frame)
        } catch (error: CancellationException) {
            currentCoroutineContext().ensureActive()
            if (!inputStopped.get()) throw error
        }
    }

    private fun close() {
        closed.set(true)
        stopInput()
        stdio?.close()
        output.cancel()
        endpoint.cancel()
        startReceived.cancel()
        pendingStart?.cancel()
    }

    // Channel callbacks remain observable when stdin backpressure blocks response collection.
    private fun monitorTransport(channel: ManagedChannel) {
        if (closed.get() || exitQueued.get()) return
        val state = channel.getState(false)
        if (state != ConnectivityState.READY) {
            close()
            owner.cancel("runsc 回拨连接断开: $state")
            return
        }
        channel.notifyWhenStateChanged(state) { monitorTransport(channel) }
    }

    private fun disconnectInterceptor(): ClientInterceptor = object : ClientInterceptor {
        override fun <ReqT : Any?, RespT : Any?> interceptCall(
            method: MethodDescriptor<ReqT, RespT>,
            callOptions: CallOptions,
            next: GrpcChannel,
        ): ClientCall<ReqT, RespT> = object : SimpleForwardingClientCall<ReqT, RespT>(
            next.newCall(method, callOptions),
        ) {
            override fun start(listener: ClientCall.Listener<RespT>, headers: Metadata) {
                val observer = object : SimpleForwardingClientCallListener<RespT>(listener) {
                    override fun onClose(status: Status, trailers: Metadata) {
                        super.onClose(status, trailers)
                        if (commandStarted && (!status.isOk || !exitQueued.get())) {
                            Log.w(TAG, "runsc 接入流终止: $status")
                            this@RunscSession.close()
                            owner.cancel("runsc 接入流终止", status.asRuntimeException())
                        }
                    }
                }
                super.start(observer, headers)
            }
        }
    }

    companion object {
        private val TOKEN_METADATA = Metadata.Key.of(
            "x-rosetta-token",
            Metadata.ASCII_STRING_MARSHALLER,
        )
        private const val INPUT_QUEUE_CAPACITY = 16
        private const val OUTPUT_QUEUE_CAPACITY = 64
        private const val OUTPUT_CHUNK_BYTES = 16 * 1024
        private const val TAG = "RunscSession"
    }
}
