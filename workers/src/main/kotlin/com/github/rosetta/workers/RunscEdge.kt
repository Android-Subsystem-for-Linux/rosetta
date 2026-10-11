/* runsc 接入边:门铃(port+token)→ gRPC Attach 回拨 CLI。
 * Supervisor 本地 API 负责命令语义;stdio 使用有背压的双向流。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.runsc.v1.RunscEdgeGrpcKt
import com.github.rosetta.workers.runsc.v1.RunscEdgeProto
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
import java.io.File
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.consumeAsFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject

class RunscEdge(
    private val service: SupervisorService,
    private val port: Int,
    private val token: String,
    private val dispatcher: CoroutineDispatcher = Dispatchers.IO,
) {
    @Suppress("TooGenericExceptionCaught")
    fun attach(scope: CoroutineScope) {
        scope.launch(dispatcher) {
            try {
                service.awaitReady()
                serve()
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                Log.w(TAG, "runsc 接入边终止: $error")
            }
        }
    }

    private suspend fun serve() = coroutineScope {
        val session = AttachSession(coroutineContext.job)
        val channel = OkHttpChannelBuilder.forAddress("127.0.0.1", port)
            .usePlaintext()
            .intercept(session.disconnectInterceptor())
            .build()
        try {
            val headers = Metadata().apply { put(TOKEN_METADATA, token) }
            val stub = RunscEdgeGrpcKt.RunscEdgeCoroutineStub(channel)
            var command: Job? = null
            stub.attach(session.output.consumeAsFlow(), headers).collect { frame ->
                if (frame.kindCase == RunscEdgeProto.DownFrame.KindCase.START) {
                    check(command == null) { "runsc 重复 Start" }
                    session.monitorTransport(channel)
                    val argv = frame.start.argvList
                    Log.i(TAG, "runsc 接入: ${argv.joinToString(" ")}")
                    command = launch {
                        val code = dispatch(argv, session, this@coroutineScope)
                        session.stopInput()
                        session.exitQueued.set(true)
                        session.output.send(
                            RunscEdgeProto.UpFrame.newBuilder()
                                .setExit(RunscEdgeProto.Exit.newBuilder().setCode(code))
                                .build(),
                        )
                        session.output.close()
                    }
                } else {
                    check(command != null) { "runsc 首消息不是 Start" }
                    session.receive(frame)
                }
            }
            check(session.exitQueued.get()) { "runsc 未收到退出结果便结束流" }
            command?.join()
        } finally {
            // Release stdin backpressure and blocked I/O before joining child jobs.
            session.close()
            channel.shutdownNow()
        }
    }

    private class AttachSession(private val owner: Job) {
        val output = Channel<RunscEdgeProto.UpFrame>(OUTPUT_QUEUE_CAPACITY)
        val input = Channel<RunscEdgeProto.DownFrame>(INPUT_QUEUE_CAPACITY)
        val exitQueued = AtomicBoolean(false)
        private val inputStopped = AtomicBoolean(false)
        private val closed = AtomicBoolean(false)

        @Volatile private var relay: StdioRelay? = null

        fun register(relay: StdioRelay) {
            this.relay = relay
            if (closed.get()) relay.close()
        }

        suspend fun receive(frame: RunscEdgeProto.DownFrame) {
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

        suspend fun stdout(bytes: ByteArray) {
            output.send(
                RunscEdgeProto.UpFrame.newBuilder().setStdout(ByteString.copyFrom(bytes)).build(),
            )
        }

        fun stopInput() {
            inputStopped.set(true)
            input.cancel()
            relay?.closeInput()
        }

        fun close() {
            closed.set(true)
            stopInput()
            relay?.close()
            output.cancel()
        }

        // RPC onClose may await buffered messages; channel state does not depend on stdin demand.
        fun monitorTransport(channel: ManagedChannel) {
            if (closed.get() || exitQueued.get()) return
            val state = channel.getState(false)
            if (state != ConnectivityState.READY) {
                Log.w(TAG, "runsc 回拨连接断开: $state")
                close()
                owner.cancel("runsc 回拨连接断开: $state")
                return
            }
            channel.notifyWhenStateChanged(state) { monitorTransport(channel) }
        }

        fun disconnectInterceptor(): ClientInterceptor = object : ClientInterceptor {
            override fun <ReqT : Any?, RespT : Any?> interceptCall(
                method: MethodDescriptor<ReqT, RespT>,
                callOptions: CallOptions,
                next: GrpcChannel,
            ): ClientCall<ReqT, RespT> = object : SimpleForwardingClientCall<ReqT, RespT>(
                next.newCall(method, callOptions),
            ) {
                override fun start(listener: ClientCall.Listener<RespT>, headers: Metadata) {
                    val observer =
                        object : SimpleForwardingClientCallListener<RespT>(
                            listener,
                        ) {
                            override fun onClose(status: Status, trailers: Metadata) {
                                super.onClose(status, trailers)
                                if (!status.isOk || !exitQueued.get()) {
                                    this@AttachSession.close()
                                    owner.cancel("runsc 接入流终止", status.asRuntimeException())
                                }
                            }
                        }
                    super.start(observer, headers)
                }
            }
        }
    }

    /* —— runsc CLI 语义(与 cmd/runsc 的全局旗标兼容)—— */

    internal data class Command(val name: String, val bundle: String, val args: List<String>)

    // CLI boundary: report command failures to the caller; VM Errors still propagate.
    @Suppress("TooGenericExceptionCaught")
    private suspend fun dispatch(
        argv: List<String>,
        session: AttachSession,
        sessionScope: CoroutineScope,
    ): Int = try {
        val command = parseCommand(argv)
        val args = command.args
        when (command.name) {
            "run" -> cmdRun(command.bundle, args, session, sessionScope)

            "exec" -> cmdExec(args, session, sessionScope)

            "state" -> cmdState(args, session)

            "kill" -> cmdKill(args)

            "delete" -> {
                containerOfId(args).delete()
                0
            }

            "list" -> cmdList(session)

            "workers" -> cmdWorkers(session)

            "pause" -> {
                containerOfId(args).pause()
                0
            }

            "resume" -> {
                containerOfId(args).resume()
                0
            }

            else -> errorOut(session, "runsc: 未知子命令 ${command.name}")
        }
    } catch (error: CancellationException) {
        throw error
    } catch (error: Exception) {
        errorOut(session, "runsc: ${error.message ?: error}")
    }

    private suspend fun containerOfId(args: List<String>): IContainer {
        require(args.isNotEmpty()) { "缺容器 ID" }
        return containerOf(args[0])
    }

    private suspend fun cmdState(args: List<String>, session: AttachSession): Int {
        val state = containerOfId(args).state()
        session.stdout("${state.containerId} ${state.state} ${state.exitCode}\n".toByteArray())
        return 0
    }

    private suspend fun cmdKill(args: List<String>): Int {
        val all = args.contains("--all")
        val positional = args.filter { it != "--all" }
        val container = containerOfId(positional)
        val signo = positional.getOrNull(1)?.let { it.toIntOrNull() ?: error("非法信号: $it") }
            ?: OsConstants.SIGTERM
        container.signal(signo, all)
        return 0
    }

    private suspend fun cmdList(session: AttachSession): Int {
        val text = service.listContainersLocal()
            .joinToString("\n") { "${it.containerId} ${it.state} ${it.exitCode}" } + "\n"
        session.stdout(text.toByteArray())
        return 0
    }

    private suspend fun cmdWorkers(session: AttachSession): Int {
        val rows = service.listWorkersLocal().map {
            JSONObject().put("id", it.id.value).put("role", it.role.value)
                .put("state", it.state.name).put("component", it.component)
                .put("containerId", it.containerId).put("ownerSentryId", it.ownerSentryId?.value)
                .put("pid", it.pid).put("uid", it.uid).put("usage", it.usage?.name)
        }
        session.stdout((JSONArray(rows).toString() + "\n").toByteArray())
        return 0
    }

    private suspend fun cmdRun(
        bundle: String,
        args: List<String>,
        session: AttachSession,
        sessionScope: CoroutineScope,
    ): Int {
        /* --bundle 可在全局位也可在子命令后(upstream 风格)。 */
        var bundlePath = bundle
        val rest = mutableListOf<String>()
        var index = 0
        while (index < args.size) {
            val found = bundleAt(args, index)
            if (found != null) {
                bundlePath = found.first
                index = found.second
            } else {
                rest.add(args[index])
            }
            index++
        }
        require(rest.isNotEmpty()) { "缺容器 ID" }
        require(bundlePath.isNotEmpty()) { "runsc run: 缺 --bundle" }
        val config = File(bundlePath, "config.json")
        require(config.isFile) { "runsc run: bundle 无 config.json" }
        val specJson = config.readText()
        val relay = stdioRelay(session, sessionScope)
        var container: IContainer? = null
        return try {
            val created = service.createContainerLocal(ContainerParams(rest[0], specJson))
            container = created
            created.start(relay.stdio)
            val exit = CompletableDeferred<Int>()
            created.addListener(object : IContainerListener.Stub() {
                override fun onExit(c: Int) {
                    exit.complete(c)
                }
            })
            exit.await()
        } finally {
            withContext(NonCancellable + dispatcher) {
                finishRelay(session, relay)
                runCatching { container?.delete() }
            }
        }
    }

    private suspend fun containerOf(id: String): IContainer =
        checkNotNull(service.getContainerLocal(id)) { "容器不存在: $id" }

    private suspend fun cmdExec(
        args: List<String>,
        session: AttachSession,
        sessionScope: CoroutineScope,
    ): Int {
        require(args.size >= 2) { "exec 需要容器 ID 和命令" }
        val argv = args.drop(1).let { if (it.firstOrNull() == "--") it.drop(1) else it }
        require(argv.isNotEmpty()) { "exec 缺命令" }
        val container = containerOf(args[0])
        val relay = stdioRelay(session, sessionScope)
        var exec: IExecSession? = null
        var completed = false
        return try {
            val started = container.exec(argv.toTypedArray(), relay.stdio)
            exec = started
            val exit = CompletableDeferred<Int>()
            started.addListener(object : IExecSessionListener.Stub() {
                override fun onExit(c: Int) {
                    exit.complete(c)
                }
            })
            exit.await().also { completed = true }
        } finally {
            withContext(NonCancellable + dispatcher) {
                if (!completed) runCatching { exec?.signal(OsConstants.SIGKILL) }
                finishRelay(session, relay)
            }
        }
    }

    private suspend fun errorOut(session: AttachSession, message: String): Int {
        Log.w(TAG, "runsc 命令失败: $message")
        session.output.send(
            RunscEdgeProto.UpFrame.newBuilder()
                .setError(RunscEdgeProto.EdgeError.newBuilder().setMessage(message))
                .build(),
        )
        return 1
    }

    /* —— stdio 管道泵(container ↔ gRPC)—— */

    private class StdioRelay(
        val stdio: Array<ParcelFileDescriptor?>,
        val inputEnd: ParcelFileDescriptor.AutoCloseOutputStream,
        val outputEnds: List<ParcelFileDescriptor.AutoCloseInputStream>,
    ) {
        @Volatile var outputPumps: List<Job> = emptyList()

        @Volatile var inputPump: Job? = null
        val closing = AtomicBoolean(false)
        val inputClosing = AtomicBoolean(false)

        fun closeInput() {
            inputClosing.set(true)
            inputPump?.cancel()
            runCatching { inputEnd.close() }
        }

        fun close() {
            closing.set(true)
            closeInput()
            stdio.forEach { runCatching { it?.close() } }
            outputEnds.forEach { runCatching { it.close() } }
            outputPumps.forEach { it.cancel() }
        }
    }

    private fun createStdioRelay(): StdioRelay {
        val pipes = mutableListOf<ParcelFileDescriptor>()
        return try {
            val stdin = ParcelFileDescriptor.createPipe().also { pipes.addAll(it) }
            val stdout = ParcelFileDescriptor.createPipe().also { pipes.addAll(it) }
            val stderr = ParcelFileDescriptor.createPipe().also { pipes.addAll(it) }
            StdioRelay(
                arrayOf(stdin[0], stdout[1], stderr[1]),
                ParcelFileDescriptor.AutoCloseOutputStream(stdin[1]),
                listOf(stdout[0], stderr[0]).map {
                    ParcelFileDescriptor.AutoCloseInputStream(it)
                },
            )
        } catch (error: IOException) {
            pipes.forEach { runCatching { it.close() } }
            throw error
        }
    }

    private fun stdioRelay(session: AttachSession, sessionScope: CoroutineScope): StdioRelay {
        val relay = createStdioRelay()
        session.register(relay)
        relay.inputPump = sessionScope.launch(dispatcher) {
            try {
                relayInput(session.input, relay.inputEnd.channel)
            } catch (error: IOException) {
                currentCoroutineContext().ensureActive()
                if (!relay.inputClosing.get()) throw error
            } finally {
                runCatching { relay.inputEnd.close() }
            }
        }
        relay.outputPumps = relay.outputEnds.mapIndexed { index, pipe ->
            sessionScope.launch(dispatcher) {
                try {
                    relayOutput(pipe.channel, index != 0, session.output)
                } catch (error: IOException) {
                    currentCoroutineContext().ensureActive()
                    if (!relay.closing.get()) throw error
                } finally {
                    runCatching { pipe.close() }
                }
            }
        }
        return relay
    }

    private suspend fun relayInput(input: Channel<RunscEdgeProto.DownFrame>, pipe: FileChannel) {
        var stdinClosed = false
        for (frame in input) {
            if (frame.kindCase == RunscEdgeProto.DownFrame.KindCase.STDIN_EOF) {
                if (!stdinClosed) {
                    pipe.close()
                    stdinClosed = true
                }
                continue
            }
            check(!stdinClosed) { "stdin EOF 后收到数据" }
            val bytes = frame.stdin.asReadOnlyByteBuffer()
            runInterruptible {
                while (bytes.hasRemaining()) pipe.write(bytes)
            }
        }
    }

    private suspend fun relayOutput(
        pipe: FileChannel,
        stderr: Boolean,
        output: Channel<RunscEdgeProto.UpFrame>,
    ) {
        val bytes = ByteBuffer.allocateDirect(IO_BUFFER_BYTES)
        // Buffer signatures are also available on API26, before covariant ByteBuffer overrides.
        val state: Buffer = bytes
        while (true) {
            state.clear()
            val count = runInterruptible { pipe.read(bytes) }
            if (count < 0) return
            if (count == 0) continue
            state.flip()
            val payload = ByteString.copyFrom(bytes)
            val frame = RunscEdgeProto.UpFrame.newBuilder()
            if (stderr) frame.stderr = payload else frame.stdout = payload
            output.send(frame.build())
        }
    }

    private suspend fun finishRelay(session: AttachSession, relay: StdioRelay) {
        session.stopInput()
        relay.stdio.forEach { runCatching { it?.close() } }
        relay.inputPump?.join()
        relay.outputPumps.forEachIndexed { index, pump ->
            val drained = withTimeoutOrNull(PUMP_JOIN_TIMEOUT) {
                pump.join()
                true
            } ?: false
            if (!drained) {
                relay.closing.set(true)
                runCatching { relay.outputEnds[index].close() }
                pump.cancelAndJoin()
            }
        }
        relay.close()
    }

    companion object {
        private val BUNDLE_FLAGS = setOf("-bundle", "--bundle", "-b")
        private val SUBCOMMANDS =
            setOf("run", "exec", "state", "kill", "delete", "list", "workers", "pause", "resume")

        /**
         * 解析全局旗标与子命令。只解释 `--bundle`,其余全局旗标跳过:没有 `=` 时,
         * 后一个参数既不是旗标也不是子命令才算它的值,布尔旗标因此不会吞掉子命令。
         */
        internal fun parseCommand(argv: List<String>): Command {
            var bundle = ""
            var index = 1
            while (index < argv.size && argv[index].startsWith("-")) {
                val found = bundleAt(argv, index)
                if (found != null) {
                    bundle = found.first
                    index = found.second
                } else if (consumesValue(argv, index)) {
                    index++
                }
                index++
            }
            require(index < argv.size) { "runsc: 缺子命令" }
            return Command(argv[index], bundle, argv.subList(index + 1, argv.size))
        }

        private fun consumesValue(argv: List<String>, index: Int): Boolean {
            val next = argv.getOrNull(index + 1) ?: return false
            return !argv[index].contains("=") && !next.startsWith("-") && next !in SUBCOMMANDS
        }

        /** argv[index] 是 bundle 旗标时返回 (路径, 已消耗的最后一个下标)。 */
        private fun bundleAt(argv: List<String>, index: Int): Pair<String, Int>? {
            val flag = argv[index]
            val inline = BUNDLE_FLAGS.firstOrNull { flag.startsWith("$it=") }
            return when {
                inline != null -> flag.removePrefix("$inline=") to index

                flag in BUNDLE_FLAGS -> {
                    require(index + 1 < argv.size) { "runsc: $flag 缺路径" }
                    argv[index + 1] to index + 1
                }

                else -> null
            }
        }

        private val PUMP_JOIN_TIMEOUT = 2.seconds
        private val TOKEN_METADATA = Metadata.Key.of(
            "x-rosetta-token",
            Metadata.ASCII_STRING_MARSHALLER,
        )
        private const val INPUT_QUEUE_CAPACITY = 16
        private const val OUTPUT_QUEUE_CAPACITY = 64
        private const val IO_BUFFER_BYTES = 16 * 1024
        private const val TAG = "RunscEdge"
    }
}
