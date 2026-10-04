/* runsc 接入边:门铃(port+token)→ 回拨 TCP → 轻量帧
 * (1B 类型 + 4B 大端长度 + 载荷)→ runsc CLI 语义 → 对象协议调用。
 * 全部发生在 supervisor 进程的 Dispatchers.IO;stdio 经管道泵接。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.net.Socket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger

class RunscBridge(
    private val service: SupervisorService,
    private val port: Int,
    private val token: String,
) {
    private var inputPump: Thread? = null
    fun attach(scope: CoroutineScope) {
        scope.launch(Dispatchers.IO) {
            runCatching {
                /* 门铃可能先于 supervisor 初始化完成——先等就绪门。 */
                service.awaitReady()
                serve()
            }.onFailure { Log.w(TAG, "runsc 接入边终止: $it") }
        }
    }

    private fun serve() {
        Socket("127.0.0.1", port).use { socket ->
            val input = DataInputStream(socket.getInputStream())
            val output = DataOutputStream(socket.getOutputStream())
            writeFrame(output, FRAME_TOKEN, token.toByteArray())
            val (kind, payload) = readFrame(input)
            check(kind == FRAME_START) { "runsc 首帧不是 Start($kind)" }
            val argv = String(payload).split('\u0000')
            Log.i(TAG, "runsc 接入: ${argv.joinToString(" ")}")
            val code = dispatch(argv, input, output)
            writeFrame(output, FRAME_EXIT, code)
            /* 带未读数据 close 会触发 RST、丢弃已写帧(runsc 的 StdinEof
             * 在短命令分支里从不被消费)——先半关输出并排干残余输入。 */
            socket.shutdownOutput()
            val reader = inputPump
            if (reader != null) reader.join(2_000)
            else runCatching { while (true) readFrame(input) }
        }
    }

    /* —— 帧编解码 —— */

    private fun writeFrame(output: DataOutputStream, kind: Int, payload: ByteArray = ByteArray(0)) {
        synchronized(output) {
            output.writeByte(kind)
            output.writeInt(payload.size)
            if (payload.isNotEmpty()) output.write(payload)
            output.flush()
        }
    }

    private fun writeFrame(output: DataOutputStream, kind: Int, code: Int) {
        val payload = ByteArray(4)
        payload[0] = (code ushr 24).toByte()
        payload[1] = (code ushr 16).toByte()
        payload[2] = (code ushr 8).toByte()
        payload[3] = code.toByte()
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

    private fun dispatch(argv: List<String>, input: DataInputStream, output: DataOutputStream): Int {
        var bundle = ""
        var i = 1
        while (i < argv.size && argv[i].startsWith("-")) {
            when {
                argv[i] == "-bundle" || argv[i] == "--bundle" || argv[i] == "-b" -> {
                    i++
                    if (i >= argv.size) return errorOut(output, "runsc: --bundle 缺路径")
                    bundle = argv[i]
                }
                argv[i].startsWith("-bundle=") -> bundle = argv[i].removePrefix("-bundle=")
                argv[i].startsWith("--bundle=") -> bundle = argv[i].removePrefix("--bundle=")
                else -> {
                    /* 其他全局旗标(-platform/-root/-debug 等)原样吞掉。 */
                    if (i + 1 < argv.size && !argv[i + 1].startsWith("-") && !argv[i].contains("=")) i++
                }
            }
            i++
        }
        if (i >= argv.size) return errorOut(output, "runsc: 缺子命令")
        val cmd = argv[i]
        val args = argv.subList(i + 1, argv.size)
        return try {
            when (cmd) {
                "run" -> cmdRun(bundle, args, input, output)
                "exec" -> cmdExec(args, input, output)
                "state" -> {
                    requireId(args)
                    val c = containerOf(args[0])
                    writeFrame(output, FRAME_STDOUT, (c.state().let {
                        "${it.containerId} ${it.state} ${it.exitCode}\n"
                    }.toByteArray()))
                    0
                }
                "kill" -> {
                    val all = args.contains("--all")
                    val positional = args.filter { it != "--all" }
                    requireId(positional)
                    val signo = positional.getOrNull(1)?.let { it.toIntOrNull() ?: error("非法信号: $it") } ?: 15
                    containerOf(positional[0]).signal(signo, all)
                    0
                }
                "delete" -> {
                    requireId(args)
                    containerOf(args[0]).delete()
                    0
                }
                "list" -> {
                    val text = service.listContainersLocal()
                        .joinToString("\n") { "${it.containerId} ${it.state} ${it.exitCode}" } + "\n"
                    writeFrame(output, FRAME_STDOUT, text.toByteArray())
                    0
                }
                "pause" -> {
                    requireId(args)
                    containerOf(args[0]).pause()
                    0
                }
                "resume" -> {
                    requireId(args)
                    containerOf(args[0]).resume()
                    0
                }
                else -> errorOut(output, "runsc: 未知子命令 $cmd")
            }
        } catch (t: Throwable) {
            errorOut(output, "runsc $cmd: ${t.message ?: t}")
        }
    }

    private fun cmdRun(
        bundle: String, args: List<String>,
        input: DataInputStream, output: DataOutputStream,
    ): Int {
        /* --bundle 可在全局位也可在子命令后(upstream 风格)。 */
        var bundlePath = bundle
        val rest = mutableListOf<String>()
        var j = 0
        while (j < args.size) {
            when {
                args[j] == "-bundle" || args[j] == "--bundle" || args[j] == "-b" -> {
                    j++
                    if (j >= args.size) return errorOut(output, "runsc run: --bundle 缺路径")
                    bundlePath = args[j]
                }
                args[j].startsWith("-bundle=") -> bundlePath = args[j].removePrefix("-bundle=")
                args[j].startsWith("--bundle=") -> bundlePath = args[j].removePrefix("--bundle=")
                else -> rest.add(args[j])
            }
            j++
        }
        requireId(rest)
        if (bundlePath.isEmpty()) return errorOut(output, "runsc run: 缺 --bundle")
        val config = File(bundlePath, "config.json")
        if (!config.isFile) return errorOut(output, "runsc run: bundle 无 config.json")
        val specJson = config.readText()
        val container = service.createContainerLocal(ContainerParams(rest[0], specJson))
        val relay = stdioRelay(input, output)
        return try {
            container.start(relay.stdio)
            relay.onPeerGone { runCatching { container.delete() } }
            val exitLatch = CountDownLatch(1)
            val code = AtomicInteger(-1)
            container.addListener(object : IContainerListener.Stub() {
                override fun onExit(c: Int) {
                    code.set(c)
                    exitLatch.countDown()
                }
            })
            exitLatch.await()
            code.get()
        } finally {
            /* 先关 stdio 让泵线程见 EOF,再 join 等尾数据全部写成帧——
             * 否则 serve() 的 EXIT 帧会抢在输出泵前到达 runsc。 */
            closeStdio(relay.stdio)
            relay.pumps.forEach { it.join(2_000) }
            runCatching { container.delete() }
        }
    }

    private fun containerOf(id: String): IContainer =
        service.getContainerLocal(id) ?: throw IllegalStateException("容器不存在: $id")

    private fun cmdExec(args: List<String>, input: DataInputStream, output: DataOutputStream): Int {
        require(args.size >= 2) { "exec 需要容器 ID 和命令" }
        val argv = args.drop(1).let { if (it.firstOrNull() == "--") it.drop(1) else it }
        require(argv.isNotEmpty()) { "exec 缺命令" }
        val container = containerOf(args[0])
        val relay = stdioRelay(input, output)
        return try {
            val session = container.exec(argv.toTypedArray(), relay.stdio)
            relay.onPeerGone { runCatching { session.signal(9) } }
            val exited = CountDownLatch(1)
            val code = AtomicInteger(-1)
            session.addListener(object : IExecSessionListener.Stub() {
                override fun onExit(c: Int) {
                    code.set(c)
                    exited.countDown()
                }
            })
            exited.await()
            code.get()
        } finally {
            closeStdio(relay.stdio)
            relay.pumps.forEach { it.join(2_000) }
        }
    }

    private fun requireId(args: List<String>) =
        require(args.isNotEmpty()) { "缺容器 ID" }

    private fun errorOut(output: DataOutputStream, message: String): Int {
        Log.w(TAG, "runsc 命令失败: $message")
        writeFrame(output, FRAME_ERROR, message.toByteArray())
        return 1
    }

    /* —— stdio 管道泵(container ↔ 帧)—— */

    private class StdioRelay(
        val stdio: Array<ParcelFileDescriptor?>,
        val pumps: MutableList<Thread>,
    ) {
        /* runsc 客户端消失(TCP 断开)时的兜底:杀死容器,解开 exitLatch
         * 等待——否则容器随挂死的桥永久泄漏。 */
        private var lost = false
        private var delivered = false
        private var handler: (() -> Unit)? = null
        fun onPeerGone(callback: () -> Unit) {
            val action = synchronized(this) {
                handler = callback
                if (lost && !delivered) { delivered = true; callback } else null
            }
            action?.invoke()
        }
        fun peerGone() {
            val action = synchronized(this) {
                lost = true
                if (!delivered && handler != null) { delivered = true; handler } else null
            }
            action?.invoke()
        }
    }

    private fun stdioRelay(input: DataInputStream, output: DataOutputStream): StdioRelay {
        val stdin = ParcelFileDescriptor.createPipe()
        val stdout = ParcelFileDescriptor.createPipe()
        val stderr = ParcelFileDescriptor.createPipe()
        val relay = StdioRelay(arrayOf(stdin[0], stdout[1], stderr[1]), mutableListOf())
        /* guest stdin:帧 → 管道写端。 */
        val stdinPump = Thread({
            val alive = runCatching {
                ParcelFileDescriptor.AutoCloseOutputStream(stdin[1]).use { writer ->
                    var closed = false
                    while (true) {
                        val (kind, payload) = readFrame(input)
                        when (kind) {
                            FRAME_STDIN -> {
                                check(!closed) { "stdin EOF 后收到数据" }
                                writer.write(payload)
                            }
                            FRAME_STDIN_EOF -> {
                                if (!closed) { writer.close(); closed = true }
                                // EOF 只结束 guest 输入；继续由唯一读者
                                // 监听客户端死亡，零 syscall init 也可清理。
                            }
                            else -> return@runCatching false
                        }
                    }
                }
                @Suppress("UNREACHABLE_CODE")
                true
            }.getOrDefault(false)
            runCatching { stdin[1].close() }
            /* 读到 EOF/错误且非主动 StdinEof:客户端已死。 */
            if (!alive) relay.peerGone()
        }, "runsc-stdin").apply { isDaemon = true; start() }
        inputPump = stdinPump
        /* guest stdout/stderr:管道读端 → 帧;句柄留给调用方 join。 */
        fun pump(pipe: ParcelFileDescriptor, kind: Int) {
            relay.pumps.add(Thread({
                runCatching {
                    ParcelFileDescriptor.AutoCloseInputStream(pipe).use { reader ->
                        val buf = ByteArray(16 * 1024)
                        while (true) {
                            val n = reader.read(buf)
                            if (n <= 0) break
                            writeFrame(output, kind, buf.copyOf(n))
                        }
                    }
                }
            }, "runsc-out-$kind").apply { isDaemon = true; start() })
        }
        pump(stdout[0], FRAME_STDOUT)
        pump(stderr[0], FRAME_STDERR)
        return relay
    }

    private fun closeStdio(stdio: Array<ParcelFileDescriptor?>) {
        stdio.forEach { runCatching { it?.close() } }
    }

    companion object {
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
