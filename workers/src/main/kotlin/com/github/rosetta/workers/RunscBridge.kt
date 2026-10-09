/* runsc 接入边:门铃(port+token)→ gRPC Attach 回拨 CLI。
 * Supervisor 本地 API 负责命令语义;stdio 使用有背压的双向流。 */
package com.github.rosetta.workers

import android.os.Build
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import android.util.Log
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.runsc.v1.RunscEdgeGrpcKt
import com.github.rosetta.workers.runsc.v1.RunscEdgeProto
import com.google.protobuf.ByteString
import com.sun.jna.Library
import com.sun.jna.Native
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
import java.io.FileDescriptor
import java.io.IOException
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
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject

class RunscBridge(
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
            // Also releases stdin backpressure and poll loops before joining child jobs.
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

    private data class Command(val name: String, val bundle: String, val args: List<String>)

    private fun parseCommand(argv: List<String>): Command {
        var bundle = ""
        var index = 1
        while (index < argv.size && argv[index].startsWith("-")) {
            when {
                argv[index] in BUNDLE_FLAGS -> {
                    index++
                    require(index < argv.size) { "runsc: --bundle 缺路径" }
                    bundle = argv[index]
                }

                argv[index].startsWith("-bundle=") -> bundle = argv[index].removePrefix("-bundle=")

                argv[index].startsWith("--bundle=") ->
                    bundle =
                        argv[index].removePrefix("--bundle=")

                else -> {
                    // Consume the value of other global flags, preserving runsc CLI behavior.
                    if (index + 1 < argv.size && !argv[index + 1].startsWith("-") &&
                        !argv[index].contains("=")
                    ) {
                        index++
                    }
                }
            }
            index++
        }
        require(index < argv.size) { "runsc: 缺子命令" }
        return Command(argv[index], bundle, argv.subList(index + 1, argv.size))
    }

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
        var j = 0
        while (j < args.size) {
            when {
                args[j] == "-bundle" || args[j] == "--bundle" || args[j] == "-b" -> {
                    j++
                    require(j < args.size) { "runsc run: --bundle 缺路径" }
                    bundlePath = args[j]
                }

                args[j].startsWith("-bundle=") -> bundlePath = args[j].removePrefix("-bundle=")

                args[j].startsWith("--bundle=") -> bundlePath = args[j].removePrefix("--bundle=")

                else -> rest.add(args[j])
            }
            j++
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
        val inputEnd: ParcelFileDescriptor,
        val outputEnds: List<ParcelFileDescriptor>,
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
                stdin[1],
                listOf(stdout[0], stderr[0]),
            ).also {
                nonBlocking(it.inputEnd)
                it.outputEnds.forEach(::nonBlocking)
            }
        } catch (error: ErrnoException) {
            pipes.forEach { runCatching { it.close() } }
            throw error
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
                relayInput(session.input, relay.inputEnd)
            } catch (error: ErrnoException) {
                if (!relay.inputClosing.get()) throw error
            } finally {
                runCatching { relay.inputEnd.close() }
            }
        }
        relay.outputPumps = relay.outputEnds.mapIndexed { index, pipe ->
            sessionScope.launch(dispatcher) {
                try {
                    relayOutput(pipe.fileDescriptor, index != 0, session.output)
                } catch (error: ErrnoException) {
                    if (!relay.closing.get()) throw error
                } finally {
                    runCatching { pipe.close() }
                }
            }
        }
        return relay
    }

    private interface Libc : Library {
        fun fcntl(fd: Int, command: Int, argument: Int): Int
    }

    private fun nonBlocking(pipe: ParcelFileDescriptor) {
        val flags = fcntl(pipe, OsConstants.F_GETFL, 0)
        fcntl(pipe, OsConstants.F_SETFL, flags or OsConstants.O_NONBLOCK)
    }

    private fun fcntl(pipe: ParcelFileDescriptor, command: Int, argument: Int): Int {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            return Os.fcntlInt(pipe.fileDescriptor, command, argument)
        }
        val result = libc.fcntl(pipe.fd, command, argument)
        if (result < 0) throw ErrnoException("fcntl", Native.getLastError())
        return result
    }

    private suspend fun waitPipe(descriptor: FileDescriptor, events: Int) {
        val poll = StructPollfd().apply {
            fd = descriptor
            this.events = events.toShort()
        }
        while (true) {
            currentCoroutineContext().ensureActive()
            try {
                if (Os.poll(arrayOf(poll), PIPE_POLL_MILLIS) > 0) {
                    currentCoroutineContext().ensureActive()
                    return
                }
            } catch (error: ErrnoException) {
                if (error.errno != OsConstants.EINTR) throw error
            }
        }
    }

    private suspend fun relayInput(
        input: Channel<RunscEdgeProto.DownFrame>,
        pipe: ParcelFileDescriptor,
    ) {
        val descriptor = pipe.fileDescriptor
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
            writePipe(descriptor, frame.stdin.toByteArray())
        }
    }

    private suspend fun writePipe(descriptor: FileDescriptor, bytes: ByteArray) {
        var offset = 0
        while (offset < bytes.size) {
            waitPipe(descriptor, OsConstants.POLLOUT)
            try {
                offset += Os.write(descriptor, bytes, offset, bytes.size - offset)
            } catch (error: ErrnoException) {
                if (error.errno != OsConstants.EAGAIN && error.errno != OsConstants.EINTR) {
                    throw error
                }
            }
        }
    }

    private suspend fun relayOutput(
        descriptor: FileDescriptor,
        stderr: Boolean,
        output: Channel<RunscEdgeProto.UpFrame>,
    ) {
        val bytes = ByteArray(IO_BUFFER_BYTES)
        while (true) {
            waitPipe(descriptor, OsConstants.POLLIN)
            val count = try {
                Os.read(descriptor, bytes, 0, bytes.size)
            } catch (error: ErrnoException) {
                if (error.errno == OsConstants.EAGAIN || error.errno == OsConstants.EINTR) continue
                throw error
            }
            if (count == 0) return
            val payload = ByteString.copyFrom(bytes, 0, count)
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
        private val libc: Libc by lazy { Native.load("c", Libc::class.java) }
        private val BUNDLE_FLAGS = setOf("-bundle", "--bundle", "-b")
        private val PUMP_JOIN_TIMEOUT = 2.seconds
        private val TOKEN_METADATA = Metadata.Key.of(
            "x-rosetta-token",
            Metadata.ASCII_STRING_MARSHALLER,
        )
        private const val INPUT_QUEUE_CAPACITY = 16
        private const val OUTPUT_QUEUE_CAPACITY = 64
        private const val PIPE_POLL_MILLIS = 100
        private const val IO_BUFFER_BYTES = 16 * 1024
        private const val TAG = "RunscBridge"
    }
}
