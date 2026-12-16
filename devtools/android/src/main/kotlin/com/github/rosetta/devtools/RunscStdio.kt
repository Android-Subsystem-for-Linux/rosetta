package com.github.rosetta.devtools

import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.OsConstants
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** Owns exactly the local pipe references, including immediate post-Binder handoff closure. */
internal class RunscStdio(private val session: DevToolsSession, scope: CoroutineScope) {
    private class Ends(
        val descriptors: Array<ParcelFileDescriptor?>,
        val input: ParcelFileDescriptor.AutoCloseOutputStream,
        val outputs: List<ParcelFileDescriptor.AutoCloseInputStream>,
    )

    private val ends = createEnds()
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
                session.relayInput(ends.input.channel)
            } catch (error: IOException) {
                currentCoroutineContext().ensureActive()
                if (isBrokenPipe(error)) {
                    session.stopInput()
                } else if (!inputClosing.get()) {
                    throw error
                }
            } finally {
                runCatching { ends.input.close() }.onFailure {}
            }
        }
        outputPumps = ends.outputs.mapIndexed { index, pipe ->
            scope.launch {
                try {
                    session.relayOutput(pipe.channel, index != 0)
                } catch (error: IOException) {
                    currentCoroutineContext().ensureActive()
                    if (!closing.get()) throw error
                } finally {
                    runCatching { pipe.close() }.onFailure {}
                }
            }
        }
    }

    suspend fun <T> handoff(action: suspend (Array<ParcelFileDescriptor?>) -> T): T = try {
        action(ends.descriptors)
    } finally {
        closeDescriptors()
    }

    fun closeInput() {
        inputClosing.set(true)
        inputPump?.cancel()
        runCatching { ends.input.close() }.onFailure {}
    }

    fun close() {
        closing.set(true)
        closeInput()
        closeDescriptors()
        ends.outputs.forEach { runCatching { it.close() }.onFailure {} }
        outputPumps.forEach { it.cancel() }
    }

    suspend fun finish() {
        session.stopInput()
        closeDescriptors()
        inputPump?.join()
        outputPumps.forEachIndexed { index, pump ->
            val drained = withTimeoutOrNull(PUMP_JOIN_TIMEOUT) {
                pump.join()
                true
            } ?: false
            if (!drained) {
                closing.set(true)
                runCatching { ends.outputs[index].close() }.onFailure {}
                pump.cancelAndJoin()
            }
        }
        close()
    }

    private fun isBrokenPipe(error: Throwable): Boolean = generateSequence(error) { it.cause }
        .any { it is ErrnoException && it.errno == OsConstants.EPIPE }

    private fun closeDescriptors() {
        ends.descriptors.forEach { runCatching { it?.close() }.onFailure {} }
    }

    private fun createEnds(): Ends {
        val pipes = mutableListOf<ParcelFileDescriptor>()
        return try {
            val stdin = ParcelFileDescriptor.createPipe().also { pipes.addAll(it) }
            val stdout = ParcelFileDescriptor.createPipe().also { pipes.addAll(it) }
            val stderr = ParcelFileDescriptor.createPipe().also { pipes.addAll(it) }
            Ends(
                arrayOf(stdin[0], stdout[1], stderr[1]),
                ParcelFileDescriptor.AutoCloseOutputStream(stdin[1]),
                listOf(stdout[0], stderr[0]).map { ParcelFileDescriptor.AutoCloseInputStream(it) },
            )
        } catch (error: IOException) {
            pipes.forEach { runCatching { it.close() }.onFailure {} }
            throw error
        }
    }

    companion object {
        private val PUMP_JOIN_TIMEOUT = 2.seconds
    }
}
