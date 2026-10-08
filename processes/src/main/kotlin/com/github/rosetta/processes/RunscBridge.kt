/* runsc 接入边:门铃(port+token)→ 回拨 TCP → 轻量帧
 * (1B 类型 + 4B 大端长度 + 载荷)→ runsc CLI 语义 → 对象协议调用。
 * 全部发生在 supervisor 进程的 Dispatchers.IO;stdio 经管道泵接。 */
package com.github.rosetta.processes

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ContainerParams
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.net.Socket
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject

class RunscBridge(
    private val service: SupervisorService,
    private val port: Int,
    private val token: String,
) {
    private var inputPump: Job? = null
    private val frameMutex = Mutex()
    fun attach(scope: CoroutineScope) {
        scope.launch(Dispatchers.IO) {
            runCatching {
                /* 门铃可能先于 supervisor 初始化完成——先等就绪门。 */
                service.awaitReady()
                serve()
            }.onFailure { Log.w(TAG, "runsc 接入边终止: $it") }
        }
    }

    private suspend fun serve() = coroutineScope {
        val socket = Socket("127.0.0.1", port)
        try {
            val input = DataInputStream(socket.getInputStream())
            val output = DataOutputStream(socket.getOutputStream())
            writeFrame(output, FRAME_TOKEN, token.toByteArray())
            val (kind, payload) = readFrame(input)
            check(kind == FRAME_START) { "runsc 首帧不是 Start($kind)" }
            val argv = String(payload).split('\u0000')
            Log.i(TAG, "runsc 接入: ${argv.joinToString(" ")}")
            val code = dispatch(argv, input, output, this)
            writeFrame(output, FRAME_EXIT, code)
            socket.shutdownOutput()
            val reader = inputPump
            if (reader == null) {
                socket.soTimeout = PUMP_JOIN_MS.toInt()
                runCatching { while (true) readFrame(input) }
            } else {
                withTimeoutOrNull(PUMP_JOIN_MS) { reader.join() }
            }
        } finally {
            // Closing the socket releases its blocking IO readers before coroutineScope joins them.
            socket.close()
        }
    }

    /* —— 帧编解码 —— */

    private suspend fun writeFrame(
        output: DataOutputStream,
        kind: Int,
        payload: ByteArray = ByteArray(0),
    ) {
        frameMutex.withLock {
            output.writeByte(kind)
            output.writeInt(payload.size)
            if (payload.isNotEmpty()) output.write(payload)
            output.flush()
        }
    }

    private suspend fun writeFrame(output: DataOutputStream, kind: Int, code: Int) {
        val payload = java.nio.ByteBuffer.allocate(Int.SIZE_BYTES).putInt(code).array()
        writeFrame(output, kind, payload)
    }

    private fun readFrame(input: DataInputStream): Pair<Int, ByteArray> {
        val kind = input.readUnsignedByte()
        val length = input.readInt()
        require(length in 0..MAX_FRAME) { "帧长度非法: $length" }
        val payload = ByteArray(length)
        input.readFully(payload)
        return kind to payload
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
        input: DataInputStream,
        output: DataOutputStream,
        sessionScope: CoroutineScope,
    ): Int = try {
        val command = parseCommand(argv)
        val args = command.args
        when (command.name) {
            "run" -> cmdRun(command.bundle, args, input, output, sessionScope)

            "exec" -> cmdExec(args, input, output, sessionScope)

            "state" -> cmdState(args, output)

            "kill" -> cmdKill(args)

            "delete" -> {
                containerOfId(args).delete()
                0
            }

            "list" -> cmdList(output)

            "systems" -> cmdSystems(output)

            "sandboxes" -> cmdSandboxes(output)

            "pause" -> {
                containerOfId(args).pause()
                0
            }

            "resume" -> {
                containerOfId(args).resume()
                0
            }

            else -> errorOut(output, "runsc: 未知子命令 ${command.name}")
        }
    } catch (error: Exception) {
        errorOut(output, "runsc: ${error.message ?: error}")
    }

    private suspend fun containerOfId(args: List<String>): IContainer {
        require(args.isNotEmpty()) { "缺容器 ID" }
        return containerOf(args[0])
    }

    private suspend fun cmdState(args: List<String>, output: DataOutputStream): Int {
        val state = containerOfId(args).state()
        writeFrame(
            output,
            FRAME_STDOUT,
            "${state.containerId} ${state.state} ${state.exitCode}\n".toByteArray(),
        )
        return 0
    }

    private suspend fun cmdKill(args: List<String>): Int {
        val all = args.contains("--all")
        val positional = args.filter { it != "--all" }
        val container = containerOfId(positional)
        val signo = positional.getOrNull(1)?.let { it.toIntOrNull() ?: error("非法信号: $it") }
            ?: android.system.OsConstants.SIGTERM
        container.signal(signo, all)
        return 0
    }

    private suspend fun cmdList(output: DataOutputStream): Int {
        val text = service.listContainersLocal()
            .joinToString("\n") { "${it.containerId} ${it.state} ${it.exitCode}" } + "\n"
        writeFrame(output, FRAME_STDOUT, text.toByteArray())
        return 0
    }

    private suspend fun cmdSystems(output: DataOutputStream): Int {
        val rows = service.listSystemsLocal().map {
            JSONObject().put("id", it.id.value).put("role", it.role.name)
                .put("state", it.state.name).put("component", it.component)
                .put("containerId", it.containerId).put("ownerSentryId", it.ownerSentryId?.value)
                .put("pid", it.pid).put("uid", it.uid)
        }
        writeFrame(output, FRAME_STDOUT, (JSONArray(rows).toString() + "\n").toByteArray())
        return 0
    }

    private suspend fun cmdSandboxes(output: DataOutputStream): Int {
        val rows = service.listSandboxesLocal().map {
            JSONObject().put("id", it.id.value).put("role", it.role.name)
                .put("state", it.state.name).put("component", it.component)
                .put("ownerSentryId", it.ownerSentryId?.value).put("operationId", it.operationId)
                .put("usage", it.usage?.name)
        }
        writeFrame(output, FRAME_STDOUT, (JSONArray(rows).toString() + "\n").toByteArray())
        return 0
    }

    private suspend fun cmdRun(
        bundle: String,
        args: List<String>,
        input: DataInputStream,
        output: DataOutputStream,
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
        val container = service.createContainerLocal(ContainerParams(rest[0], specJson))
        val relay = stdioRelay(input, output, sessionScope)
        return try {
            container.start(relay.stdio)
            relay.onPeerGone { runCatching { container.delete() } }
            val exit = CompletableDeferred<Int>()
            container.addListener(object : IContainerListener.Stub() {
                override fun onExit(c: Int) {
                    exit.complete(c)
                }
            })
            exit.await()
        } finally {
            /* 先关 stdio 让泵线程见 EOF,再 join 等尾数据全部写成帧——
             * 否则 serve() 的 EXIT 帧会抢在输出泵前到达 runsc。 */
            closeStdio(relay.stdio)
            relay.pumps.forEach { pump -> withTimeoutOrNull(PUMP_JOIN_MS) { pump.join() } }
            relay.readEnds.forEach { runCatching { it.close() } }
            runCatching { container.delete() }
        }
    }

    private suspend fun containerOf(id: String): IContainer =
        service.getContainerLocal(id) ?: throw IllegalStateException("容器不存在: $id")

    private suspend fun cmdExec(
        args: List<String>,
        input: DataInputStream,
        output: DataOutputStream,
        sessionScope: CoroutineScope,
    ): Int {
        require(args.size >= 2) { "exec 需要容器 ID 和命令" }
        val argv = args.drop(1).let { if (it.firstOrNull() == "--") it.drop(1) else it }
        require(argv.isNotEmpty()) { "exec 缺命令" }
        val container = containerOf(args[0])
        val relay = stdioRelay(input, output, sessionScope)
        return try {
            val session = container.exec(argv.toTypedArray(), relay.stdio)
            relay.onPeerGone { runCatching { session.signal(android.system.OsConstants.SIGKILL) } }
            val exit = CompletableDeferred<Int>()
            session.addListener(object : IExecSessionListener.Stub() {
                override fun onExit(c: Int) {
                    exit.complete(c)
                }
            })
            exit.await()
        } finally {
            closeStdio(relay.stdio)
            relay.pumps.forEach { pump -> withTimeoutOrNull(PUMP_JOIN_MS) { pump.join() } }
            relay.readEnds.forEach { runCatching { it.close() } }
        }
    }

    private suspend fun errorOut(output: DataOutputStream, message: String): Int {
        Log.w(TAG, "runsc 命令失败: $message")
        writeFrame(output, FRAME_ERROR, message.toByteArray())
        return 1
    }

    /* —— stdio 管道泵(container ↔ 帧)—— */

    private class StdioRelay(
        val stdio: Array<ParcelFileDescriptor?>,
        val readEnds: List<ParcelFileDescriptor>,
        val pumps: MutableList<Job>,
    ) {
        /* runsc 客户端消失(TCP 断开)时的兜底:杀死容器,解开 exitLatch
         * 等待——否则容器随挂死的桥永久泄漏。 */
        private val mutex = Mutex()
        private var lost = false
        private var delivered = false
        private var handler: (suspend () -> Unit)? = null
        suspend fun onPeerGone(callback: suspend () -> Unit) {
            val action = mutex.withLock {
                handler = callback
                if (lost && !delivered) {
                    delivered = true
                    callback
                } else {
                    null
                }
            }
            action?.invoke()
        }
        suspend fun peerGone() {
            val action = mutex.withLock {
                lost = true
                if (!delivered && handler != null) {
                    delivered = true
                    handler
                } else {
                    null
                }
            }
            action?.invoke()
        }
    }

    private fun relayInputFrames(input: DataInputStream, writer: java.io.OutputStream) {
        var stdinClosed = false
        while (true) {
            val (kind, payload) = readFrame(input)
            when (kind) {
                FRAME_STDIN -> {
                    check(!stdinClosed) { "stdin EOF 后收到数据" }
                    writer.write(payload)
                }

                FRAME_STDIN_EOF -> {
                    if (!stdinClosed) {
                        writer.close()
                        stdinClosed = true
                    }
                    // Keep the sole reader alive to observe client death after stdin EOF.
                }

                else -> return
            }
        }
    }

    private fun stdioRelay(
        input: DataInputStream,
        output: DataOutputStream,
        sessionScope: CoroutineScope,
    ): StdioRelay {
        val stdin = ParcelFileDescriptor.createPipe()
        val stdout = ParcelFileDescriptor.createPipe()
        val stderr = ParcelFileDescriptor.createPipe()
        val relay =
            StdioRelay(
                arrayOf(stdin[0], stdout[1], stderr[1]),
                listOf(stdin[1], stdout[0], stderr[0]),
                mutableListOf(),
            )
        /* guest stdin:帧 → 管道写端。 */
        val stdinPump = sessionScope.launch(Dispatchers.IO) {
            runCatching {
                ParcelFileDescriptor.AutoCloseOutputStream(stdin[1]).use { writer ->
                    relayInputFrames(input, writer)
                }
            }
            runCatching { stdin[1].close() }
            /* 读到 EOF/错误且非主动 StdinEof:客户端已死。 */
            relay.peerGone()
        }
        inputPump = stdinPump
        /* guest stdout/stderr:管道读端 → 帧;句柄留给调用方 join。 */
        fun pump(pipe: ParcelFileDescriptor, kind: Int) {
            relay.pumps.add(
                sessionScope.launch(Dispatchers.IO) {
                    runCatching {
                        ParcelFileDescriptor.AutoCloseInputStream(pipe).use { reader ->
                            val buf = ByteArray(IO_BUFFER_BYTES)
                            while (true) {
                                val n = reader.read(buf)
                                if (n <= 0) break
                                writeFrame(output, kind, buf.copyOf(n))
                            }
                        }
                    }
                },
            )
        }
        pump(stdout[0], FRAME_STDOUT)
        pump(stderr[0], FRAME_STDERR)
        return relay
    }

    private fun closeStdio(stdio: Array<ParcelFileDescriptor?>) {
        stdio.forEach { runCatching { it?.close() } }
    }

    companion object {
        private val BUNDLE_FLAGS = setOf("-bundle", "--bundle", "-b")
        private const val PUMP_JOIN_MS = 2_000L
        private const val IO_BUFFER_BYTES = 16 * 1024
        private const val TAG = "RunscBridge"
        private const val MAX_FRAME = 16 * 1024 * 1024
        private const val FRAME_TOKEN = 0x01
        private const val FRAME_START = 0x02
        private const val FRAME_STDIN = 0x03
        private const val FRAME_STDIN_EOF = 0x04
        private const val FRAME_STDOUT = 0x11
        private const val FRAME_STDERR = 0x12
        private const val FRAME_EXIT = 0x13
        private const val FRAME_ERROR = 0x14
    }
}
