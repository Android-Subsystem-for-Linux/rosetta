package com.github.asl.devtools

import android.os.MessageQueue.OnFileDescriptorEventListener
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.asl.binder.discovery.BinderDiscovery
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.foundation.os.QueuedWork
import com.github.asl.process.Boss
import com.google.protobuf.ByteString
import com.google.protobuf.Empty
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
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.ClosedChannelException
import java.nio.channels.FileChannel
import java.nio.channels.ReadableByteChannel
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.resume
import kotlin.time.Duration
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.asExecutor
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
internal class DevToolsSession(
    private val connector: BossConnector,
    private val discovery: BinderDiscovery,
    private val port: Int,
    private val token: String,
) {
    val output = Channel<UpFrame>(OUTPUT_QUEUE_CAPACITY)
    val input = Channel<DownFrame>(INPUT_QUEUE_CAPACITY)
    private val exitQueued = AtomicBoolean(false)
    private val inputStopped = AtomicBoolean(false)
    private val closed = AtomicBoolean(false)
    private lateinit var owner: Job
    private lateinit var endpoint: CompletableDeferred<Boss>
    private lateinit var startReceived: CompletableDeferred<Unit>
    private val controlMutex = Mutex()

    @Volatile
    private var pendingStart: CompletableDeferred<BossStartResult>? = null

    @Volatile
    var commandStarted = false
        private set

    @Volatile
    private var stdio: RunscStdio? = null

    suspend fun run(startupTimeout: Duration) = coroutineScope {
        owner = coroutineContext.job
        endpoint = CompletableDeferred(owner)
        startReceived = CompletableDeferred(owner)
        val ioExecutor = Dispatchers.IO.asExecutor()
        val channel = OkHttpChannelBuilder.forAddress("127.0.0.1", port)
            .executor(ioExecutor)
            .transportExecutor(ioExecutor)
            .offloadExecutor(ioExecutor)
            .usePlaintext()
            .intercept(disconnectInterceptor())
            .build()
        try {
            val headers = Metadata().apply { put(TOKEN_METADATA, token) }
            val stub = DevToolsEdgeGrpcKt.DevToolsEdgeCoroutineStub(channel)
            val startup = launch { connect(startupTimeout) }
            var command: Job? = null
            stub.attach(output.consumeAsFlow(), headers).collect { frame ->
                when (frame.kindCase) {
                    DownFrame.KindCase.BOSS_START_RESULT -> {
                        check(!commandStarted) { "runsc 业务阶段收到启动结果" }
                        val pending = controlMutex.withLock { pendingStart }
                        check(pending != null && pending.complete(frame.bossStartResult)) {
                            "runsc 收到无对应请求或重复的启动结果"
                        }
                    }

                    DownFrame.KindCase.START -> {
                        check(endpoint.isCompleted) { "runsc Start 早于 BossConnected" }
                        val boss = endpoint.await()
                        controlMutex.withLock {
                            check(!commandStarted && !exitQueued.get()) { "runsc Start 阶段非法" }
                            commandStarted = true
                            startReceived.complete(Unit)
                        }
                        monitorTransport(channel)
                        command = this@coroutineScope.launch {
                            val code = DevToolsCommand(
                                boss,
                                discovery,
                                this@DevToolsSession,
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
                val boss = connector.connect { requestBossStart() }
                endpoint.complete(boss)
                output.send(
                    UpFrame.newBuilder()
                        .setBossConnected(Empty.getDefaultInstance())
                        .build(),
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

    private suspend fun requestBossStart() {
        val result = CompletableDeferred<BossStartResult>(owner)
        controlMutex.withLock {
            check(pendingStart == null) { "runsc 已有未完成启动请求" }
            pendingStart = result
        }
        try {
            output.send(
                UpFrame.newBuilder()
                    .setStartBoss(Empty.getDefaultInstance())
                    .build(),
            )
            val reply = result.await()
            when (reply.resultCase) {
                BossStartResult.ResultCase.OK -> Unit
                BossStartResult.ResultCase.ERROR -> error(reply.error)
                else -> error("runsc 启动结果缺少状态")
            }
        } finally {
            withContext(NonCancellable) {
                controlMutex.withLock { if (pendingStart === result) pendingStart = null }
            }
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
            UpFrame.newBuilder()
                .setError(EdgeError.newBuilder().setMessage(message)).build(),
        )
        finish(1)
    }

    private suspend fun finish(code: Int) {
        stopInput()
        exitQueued.set(true)
        output.send(
            UpFrame.newBuilder()
                .setExit(Exit.newBuilder().setCode(code)).build(),
        )
        output.close()
    }

    internal fun register(value: RunscStdio) {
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
            if (frame.kindCase == DownFrame.KindCase.STDIN_EOF) {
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

    suspend fun relayOutput(channel: ReadableByteChannel, stderr: Boolean) = relayOutput(stderr) {
        try {
            runInterruptible(Dispatchers.IO) { channel.read(it) }
        } catch (error: IOException) {
            currentCoroutineContext().ensureActive()
            throw error
        }
    }

    suspend fun relayOutput(stream: SharedReadableChannel) {
        stream.use { relayOutput(it, false) }
    }

    suspend fun relaySocket(socket: ParcelFileDescriptor) = socket.use {
        val fd = it.fileDescriptor
        FileInputStream(fd).use { source ->
            FileOutputStream(fd).use { sink ->
                coroutineScope {
                    val sender = launch {
                        try {
                            relayInput(sink.channel) {
                                try {
                                    Os.shutdown(fd, OsConstants.SHUT_WR)
                                } catch (error: ErrnoException) {
                                    if (!isPeerClosedWrite(error)) throw error
                                }
                            }
                        } catch (error: IOException) {
                            currentCoroutineContext().ensureActive()
                            if (isPeerClosedWrite(error)) {
                                stopInput()
                            } else {
                                throw error
                            }
                        } catch (error: ErrnoException) {
                            currentCoroutineContext().ensureActive()
                            if (isPeerClosedWrite(error)) {
                                stopInput()
                            } else {
                                throw error
                            }
                        }
                    }
                    try {
                        relayOutput(source.channel, false)
                        output.send(
                            UpFrame.newBuilder().setStdoutEof(Empty.getDefaultInstance()).build(),
                        )
                        awaitSocketClose(fd)
                    } finally {
                        sender.cancel()
                    }
                }
            }
        }
    }

    private fun isPeerClosedWrite(error: Throwable): Boolean =
        generateSequence(error) { it.cause }.any { cause ->
            cause is ClosedChannelException ||
                (
                    cause is ErrnoException &&
                        (
                            cause.errno == OsConstants.EPIPE ||
                                cause.errno == OsConstants.ECONNRESET ||
                                cause.errno == OsConstants.ENOTCONN
                            )
                    )
        }

    private suspend fun awaitSocketClose(fd: FileDescriptor) {
        try {
            suspendCancellableCoroutine<Unit> { wait ->
                // A half-close leaves input readable at EOF. Wait for a hangup or error.
                QueuedWork.queue.addOnFileDescriptorEventListener(
                    fd,
                    OnFileDescriptorEventListener.EVENT_ERROR,
                ) { _, _ ->
                    wait.resume(Unit)
                    0
                }
            }
        } finally {
            QueuedWork.queue.removeOnFileDescriptorEventListener(fd)
        }
    }

    private suspend fun relayOutput(stderr: Boolean, read: suspend (ByteBuffer) -> Int) {
        val bytes = ByteBuffer.allocateDirect(OUTPUT_CHUNK_BYTES)
        // Upcast to Buffer so API 29-30 ART does not resolve JDK 9+ covariant ByteBuffer overrides.
        val state: Buffer = bytes
        while (true) {
            state.clear()
            val count = read(bytes)
            if (count < 0) return
            if (count == 0) continue
            state.flip()
            val payload = ByteString.copyFrom(bytes)
            val frame = UpFrame.newBuilder()
            if (stderr) frame.stderr = payload else frame.stdout = payload
            output.send(frame.build())
        }
    }

    private suspend fun receive(frame: DownFrame) {
        when (frame.kindCase) {
            DownFrame.KindCase.STDIN, DownFrame.KindCase.STDIN_EOF -> Unit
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
            owner.cancel(CancellationException("runsc 回拨连接断开: $state"))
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
                            Log.w(TAG, "devtools 接入流终止: $status")
                            this@DevToolsSession.close()
                            owner.cancel(
                                CancellationException(
                                    "devtools 接入流终止",
                                    status.asRuntimeException(),
                                ),
                            )
                        }
                    }
                }
                super.start(observer, headers)
            }
        }
    }

    companion object {
        private val TOKEN_METADATA = Metadata.Key.of(
            "x-asl-token",
            Metadata.ASCII_STRING_MARSHALLER,
        )
        private const val INPUT_QUEUE_CAPACITY = 16
        private const val OUTPUT_QUEUE_CAPACITY = 64
        private const val OUTPUT_CHUNK_BYTES = 16 * 1024
        private const val TAG = "DevToolsSession"
    }
}
