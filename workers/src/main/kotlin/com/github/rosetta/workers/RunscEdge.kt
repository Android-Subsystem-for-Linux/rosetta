/*
 * RunscEdge.kt —— JVM 接入边，转发 runsc 的 stdio 和退出码。
 *
 * cli(cmd/runsc,纯 Go)= gRPC 服务端(127.0.0.1 临时端口);本 worker
 * = grpc-kotlin CoroutineStub 回连:Attach bidi(Down{Start.argv,
 * stdin 帧,eof} 入 / Up{stdout,stderr,Exit} 出)。零解析零翻译:
 * Start.argv 原样 \u0000 拼接喂 AIDL runsc 入口;stdio 帧 ↔
 * ParcelFileDescriptor 管道桥。
 *
 * 阻塞的 AIDL 与管道读写运行在 Dispatchers.IO；发送 Exit 前有界
 * 等待 stdout/stderr 读泵排空。
 *
 * 断连 = kill 语义:Attach 流断(cli 死)→ stdio 管道全关 →
 * guest init stdin EOF / stdout EPIPE。
 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.workers.runsc.v1.RunscEdgeGrpcKt
import com.github.rosetta.workers.runsc.v1.RunscEdgeProto
import com.google.protobuf.ByteString
import io.grpc.okhttp.OkHttpChannelBuilder
import io.ktor.utils.io.core.buildPacket
import io.ktor.utils.io.core.readBytes
import io.ktor.utils.io.core.writeFully
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.consumeAsFlow
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.io.readByteArray

private const val TAG = "RunscEdge"

/** 边缘 worker 入口:回连 cli 的 Attach 会话(协程;scope 内编排)。 */
fun CoroutineScope.runEdgeAttach(port: Int, admin: IRosettaGateway) {
    launch(Dispatchers.IO) {
        try {
            pipeAttach(port, admin)
        } catch (e: Exception) {
            Log.w(TAG, "Attach 会话终结: $e")
        }
    }
}

private suspend fun pipeAttach(port: Int, admin: IRosettaGateway) {
    val channel = OkHttpChannelBuilder.forAddress("127.0.0.1", port)
        .usePlaintext().build()
    val stub = RunscEdgeGrpcKt.RunscEdgeCoroutineStub(channel)
    val upCh = Channel<RunscEdgeProto.UpFrame>(capacity = 64)
    val downFlow = stub.attach(upCh.consumeAsFlow())

    // stdio 三对管道(AIDL runsc 消费端)
    val stdinPipe = ParcelFileDescriptor.createPipe()
    val stdoutPipe = ParcelFileDescriptor.createPipe()
    val stderrPipe = ParcelFileDescriptor.createPipe()

    // 会话协程域:reader ×2 / AIDL 阻塞面 / stdin 写泵全在此(全 IO)
    val sess = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    fun closeAll() {
        runCatching { stdinPipe[0].close(); stdinPipe[1].close() }
        runCatching { stdoutPipe[0].close(); stdoutPipe[1].close() }
        runCatching { stderrPipe[0].close(); stderrPipe[1].close() }
    }

    try {
        var stdinCh: Channel<ByteArray>? = null
        downFlow.collect { frame ->
            when (frame.kindCase) {
                RunscEdgeProto.DownFrame.KindCase.START -> {
                    val argv = frame.start.argvList
                    /* AIDL 会话协程:阻塞 runsc + 终帧序。阻塞调用在
                     * IO 协程 = 合法形态;collect 不等它(collect 继续
                     * 收 stdin 帧)。 */
                    sess.launch {
                        // reader 协程 ×2:stdout/stderr → Up 帧
                        val readers = listOf(stdoutPipe[0] to false, stderrPipe[0] to true)
                            .map { (readEnd, isErr) -> launch { pipePump(readEnd, isErr, upCh) } }
                        // AIDL runsc(阻塞;argv \u0000 拼接;stdio fd
                        // 所有权移交 detachFd)
                        val a0 = argv.joinToString("\u0000")
                        val code = try {
                            admin.runsc(a0,
                                stdinPipe[0], stdoutPipe[1], stderrPipe[1])
                        } catch (e: Exception) {
                            Log.w(TAG, "runsc 异常: $e"); -111
                        }
                        /* 关闭本侧写端后有界排空输出；运行中的容器可能
                         * 仍持有写端，不能无限等待 EOF。 */
                        runCatching { stdoutPipe[1].close() }
                        runCatching { stderrPipe[1].close() }
                        kotlinx.coroutines.withTimeoutOrNull(1_000L) {
                            readers.joinAll()
                        }
                        upCh.trySend(RunscEdgeProto.UpFrame.newBuilder()
                            .setExit(RunscEdgeProto.Exit.newBuilder().setCode(code))
                            .build())
                    }
                }
                RunscEdgeProto.DownFrame.KindCase.STDIN -> {
                    if (stdinCh == null) {
                        // stdin 写泵协程(懒起;阻塞写在 IO 协程)
                        val ch = Channel<ByteArray>(capacity = 16)
                        stdinCh = ch
                        sess.launch {
                            // AutoCloseOutputStream:流与 PFD 同对象同源,
                            // 免裸流/finalizer 背关 fd 后的 PFD 双关。
                            val w = ParcelFileDescriptor.AutoCloseOutputStream(stdinPipe[1])
                            try {
                                for (chunk in ch) {
                                    w.write(chunk)
                                    w.flush()
                                }
                            } catch (_: Exception) {
                            } finally {
                                runCatching { w.close() } // 流关 = PFD 同源关
                            }
                        }
                    }
                    stdinCh?.trySend(frame.stdin.toByteArray())
                }
                RunscEdgeProto.DownFrame.KindCase.STDIN_EOF -> {
                    if (frame.stdinEof) stdinCh?.close()
                }
                else -> {}
            }
        }
    } finally {
        sess.cancel()
        closeAll()
        channel.shutdown()
    }
}

/** 管道读泵：读块后经 Ktor IO packet 组装上行帧。 */
private fun pipePump(readEnd: ParcelFileDescriptor, isErr: Boolean, upCh: Channel<RunscEdgeProto.UpFrame>) {
    val r = ParcelFileDescriptor.AutoCloseInputStream(readEnd)
    val buf = ByteArray(16384)
    try {
        while (true) {
            val n = r.read(buf)
            if (n <= 0) break
            // Ktor IO 字节面(ktor-io):packet 承载本帧载荷
            val payload = buildPacket { writeFully(buf, 0, n) }.readByteArray()
            val b = RunscEdgeProto.UpFrame.newBuilder()
            if (isErr) b.stderr = ByteString.copyFrom(payload)
            else b.stdout = ByteString.copyFrom(payload)
            upCh.trySend(b.build())
        }
    } catch (_: Exception) {
    }
}
