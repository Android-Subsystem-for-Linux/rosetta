package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import com.github.rosetta.workers.runsc.v1.RunscEdgeProto
import com.google.protobuf.ByteString
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withTimeoutOrNull

/** Owns exactly the local pipe references, including immediate post-Binder handoff closure. */
internal class RunscStdio(private val session: RunscSession, scope: CoroutineScope) {
    private val ends = RunscPipes()
    private val closing = AtomicBoolean(false)
    private val inputClosing = AtomicBoolean(false)

    @Volatile
    private var outputPumps: List<Job> = emptyList()

    @Volatile
    private var inputPump: Job? = null

    init {
        session.register(this)
        inputPump = scope.launch {
            try {
                relayInput(ends.input.channel)
            } catch (error: IOException) {
                currentCoroutineContext().ensureActive()
                if (!inputClosing.get()) throw error
            } finally {
                runCatching { ends.input.close() }
            }
        }
        outputPumps = ends.outputs.mapIndexed { index, pipe ->
            scope.launch {
                try {
                    relayOutput(pipe.channel, index != 0)
                } catch (error: IOException) {
                    currentCoroutineContext().ensureActive()
                    if (!closing.get()) throw error
                } finally {
                    runCatching { pipe.close() }
                }
            }
        }
    }

    fun <T> handoff(action: (Array<ParcelFileDescriptor?>) -> T): T = ends.handoff(action)

    fun closeInput() {
        inputClosing.set(true)
        inputPump?.cancel()
        runCatching { ends.input.close() }
    }

    fun close() {
        closing.set(true)
        closeInput()
        ends.close()
        outputPumps.forEach { it.cancel() }
    }

    suspend fun finish() {
        session.stopInput()
        ends.closeDescriptors()
        inputPump?.join()
        outputPumps.forEachIndexed { index, pump ->
            val drained = withTimeoutOrNull(PUMP_JOIN_TIMEOUT) {
                pump.join()
                true
            } ?: false
            if (!drained) {
                closing.set(true)
                runCatching { ends.outputs[index].close() }
                pump.cancelAndJoin()
            }
        }
        close()
    }

    private suspend fun relayInput(pipe: FileChannel) {
        var stdinClosed = false
        for (frame in session.input) {
            if (frame.kindCase == RunscEdgeProto.DownFrame.KindCase.STDIN_EOF) {
                if (!stdinClosed) {
                    pipe.close()
                    stdinClosed = true
                }
                continue
            }
            check(!stdinClosed) { "stdin EOF 后收到数据" }
            val bytes = frame.stdin.asReadOnlyByteBuffer()
            runInterruptible { while (bytes.hasRemaining()) pipe.write(bytes) }
        }
    }

    private suspend fun relayOutput(pipe: FileChannel, stderr: Boolean) {
        val bytes = ByteBuffer.allocateDirect(IO_BUFFER_BYTES)
        // The Buffer signatures exist on API26, before covariant ByteBuffer overrides.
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
            session.output.send(frame.build())
        }
    }

    companion object {
        private val PUMP_JOIN_TIMEOUT = 2.seconds
        private const val IO_BUFFER_BYTES = 16 * 1024
    }
}
