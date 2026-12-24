package com.github.asl.rosetta

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import com.github.asl.container.SentryListener
import com.github.asl.container.SentryListenerBinder
import com.github.asl.process.Boss
import com.github.asl.process.BossBinder
import com.github.asl.process.BossService
import java.io.File
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.nanoseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** Test-side execution through public Binder RPC, with one fresh container per invocation. */
internal class UpstreamGuest(val boss: Boss) {
    data class Result(
        val rc: Int,
        val text: String,
        val error: String?,
        val containerId: String,
        val timings: Map<String, Double>,
    ) {
        private val markers = COMPLETED.findAll(text).toList()
        val started = STARTED.findAll(text).map { it.groupValues[1] }.toList()
        val failed = markers.filter { it.groupValues[1] == "FAILED" }.map { it.groupValues[2] }
        val exitCompleted = started.lastOrNull()?.let { last ->
            val terminal = markers.map { it.groupValues[2] }
            when {
                rc != 0 || ASSERTION.containsMatchIn(text) -> emptyList()
                last in terminal || !terminal.containsAll(started.dropLast(1)) -> emptyList()
                else -> listOf(last)
            }
        }.orEmpty()
        val completed = markers.map { it.groupValues[2] } + exitCompleted

        fun report(label: String): UpstreamRunReport = UpstreamRunReport(
            label = label, rc = rc, error = error,
            started = started, completed = completed, failed = failed,
            exitCompleted = exitCompleted, containerId = containerId, timingsSeconds = timings,
        )
    }

    /**
     * [launch] hands stdio to the created container (start by default);
     * [onStarted] runs while the guest executes, before its exit is awaited.
     */
    suspend fun run(
        specJson: String,
        directory: File,
        deadline: Long,
        input: ParcelFileDescriptor? = null,
        launch: suspend (
            GuestContainer,
            Array<ParcelFileDescriptor>,
        ) -> Unit = { container, stdio ->
            container.start(Array(stdio.size) { stdio[it] })
        },
        onStarted: suspend (GuestContainer) -> Unit = {},
    ): Result = coroutineScope {
        directory.mkdirs()
        File(directory, "config.json").writeText(specJson)
        Execution(specJson, directory, deadline, input, launch, onStarted, this).run()
    }

    private inner class Execution(
        private val specJson: String,
        directory: File,
        private val deadline: Long,
        private val input: ParcelFileDescriptor?,
        private val launch: suspend (GuestContainer, Array<ParcelFileDescriptor>) -> Unit,
        private val onStarted: suspend (GuestContainer) -> Unit,
        scope: CoroutineScope,
    ) {
        private val output = Output(directory, scope)
        private val id = "upstream-${UUID.randomUUID()}"
        private val exited = CompletableDeferred<Int>(scope.coroutineContext.job)
        private val listener = SentryListenerBinder.bind(
            object : SentryListener {
                override fun onExit(code: Int) {
                    exited.complete(code)
                }
            },
        )
        private val timings = linkedMapOf<String, Double>()
        private var container: GuestContainer? = null
        private var rc = 1
        private var failure: String? = null
        private var cancelled = false

        @Suppress("TooGenericExceptionCaught") // Preserve other cases after a single guest fails.
        suspend fun run(): Result {
            try {
                withTimeout(remaining(deadline)) {
                    start()
                    onStarted(checkNotNull(container))
                    val waiting = System.nanoTime()
                    rc = select {
                        exited.onAwait { it }
                        output.failure.onAwait { throw it }
                    }
                    timings["execution_wait"] = secondsSince(waiting)
                }
            } catch (error: TimeoutCancellationException) {
                currentCoroutineContext().ensureActive()
                rc = 124
                failure = error.message
            } catch (error: CancellationException) {
                cancelled = true
                throw error
            } catch (error: Exception) {
                failure = error.stackTraceToString()
            } finally {
                withContext(NonCancellable) { release() }
            }
            if (System.nanoTime() >= deadline) {
                rc = 124
            } else if (failure != null) {
                rc = 1
            }
            return Result(rc, output.text(), failure, id, timings)
        }

        private suspend fun start() {
            var stage = System.nanoTime()
            val created = GuestContainer.create(boss, id, specJson)
            container = created
            currentCoroutineContext().ensureActive()
            timings["create"] = secondsSince(stage)
            created.addListener(listener)
            stage = System.nanoTime()
            val stdin = input?.dup() ?: ParcelFileDescriptor.open(
                File("/dev/null"),
                ParcelFileDescriptor.MODE_READ_ONLY,
            )
            stdin.use { launch(created, arrayOf(it, output.stdout[1], output.stderr[1])) }
            output.closeWriters()
            timings["start"] = secondsSince(stage)
        }

        @Suppress("TooGenericExceptionCaught") // Output failures are part of this guest result.
        private suspend fun release() = withContext(Dispatchers.IO) {
            val cleanup = System.nanoTime()
            container?.let { target ->
                if (rc == 124 || failure != null ||
                    cancelled
                ) {
                    recordFailure { target.signal(target.id, 9, true) }
                }
                recordFailure { target.removeListener(listener) }
                recordFailure { target.delete() }
            }
            timings["delete"] = secondsSince(cleanup)
            val drain = System.nanoTime()
            try {
                output.finish(deadline)
            } catch (
                error: Exception,
            ) {
                failure = error.stackTraceToString()
            }
            timings["output_drain"] = secondsSince(drain)
            exited.cancel()
        }

        // Ordinary teardown errors must not leak the remaining resources.
        @Suppress("TooGenericExceptionCaught")
        private inline fun recordFailure(action: () -> Unit) {
            try {
                action()
            } catch (error: Exception) {
                failure = error.stackTraceToString()
            }
        }
    }

    class Output(private val directory: File, scope: CoroutineScope) : AutoCloseable {
        private val pipes = createPipes()
        val stdout = pipes.first
        val stderr = pipes.second
        val failure = CompletableDeferred<IOException>(scope.coroutineContext.job)
        private val closing = AtomicBoolean(false)
        private val readers = listOf(
            stdout[0] to "stdout.log",
            stderr[0] to "stderr.log",
        ).map { (fd, name) ->
            scope.launch(Dispatchers.IO) {
                try {
                    ParcelFileDescriptor.AutoCloseInputStream(fd).use { input ->
                        File(directory, name).outputStream().use { output ->
                            val bytes = ByteBuffer.allocateDirect(BUFFER_BYTES)
                            val state: Buffer = bytes
                            while (true) {
                                state.clear()
                                val count = runInterruptible { input.channel.read(bytes) }
                                if (count < 0) break
                                state.flip()
                                runInterruptible {
                                    while (bytes.hasRemaining()) output.channel.write(bytes)
                                }
                            }
                        }
                    }
                } catch (error: IOException) {
                    currentCoroutineContext().ensureActive()
                    if (!closing.get()) failure.complete(error)
                }
            }
        }

        fun closeWriters() {
            stdout[1].close()
            stderr[1].close()
        }

        suspend fun finish(deadline: Long) {
            try {
                closeWriters()
                withTimeout(minOf(remaining(deadline), DRAIN_TIMEOUT)) {
                    readers.joinAll()
                }
                if (failure.isCompleted && !failure.isCancelled) throw failure.await()
            } finally {
                close()
                withContext(NonCancellable) { readers.joinAll() }
            }
        }

        override fun close() {
            closing.set(true)
            pipes.toList().flatMap { it.toList() }.forEach {
                runCatching { it.close() }.onFailure {}
            }
            readers.forEach { it.cancel() }
            failure.cancel()
        }

        fun text(): String = listOf("stdout.log", "stderr.log").joinToString("") {
            File(directory, it).takeIf(File::exists)?.readText().orEmpty()
        }

        private fun createPipes(): Pair<Array<ParcelFileDescriptor>, Array<ParcelFileDescriptor>> {
            val first = ParcelFileDescriptor.createPipe()
            return try {
                first to ParcelFileDescriptor.createPipe()
            } catch (error: IOException) {
                first.forEach { it.close() }
                throw error
            }
        }
    }

    companion object {
        private val DRAIN_TIMEOUT = 2.seconds
        private const val BUFFER_BYTES = 16 * 1024
        private val COMPLETED =
            Regex("(?m)^\\[\\s*(OK|FAILED|SKIPPED)\\s*] ([^ ,]+)(?:, where .*)? \\(\\d+ ms\\)$")
        private val STARTED = Regex("\\[ RUN\\s*] ([^\\s]+)")
        private val ASSERTION = Regex(":\\d+: Failure\\b|\\[\\s*FAILED\\s*]")

        fun parseCases(text: String): List<String> {
            var suite = ""
            return buildList {
                for (raw in text.lines()) {
                    val line = raw.substringBefore('#').trimEnd()
                    if (line.isBlank()) continue
                    if (!line.startsWith(' ') && line.endsWith('.')) {
                        suite = line.dropLast(1)
                    } else if (line.startsWith("  ") && suite.isNotEmpty()) {
                        // Disabled bodies still occupy upstream sharding indices.
                        add("$suite.${line.trim()}")
                    }
                }
            }
        }

        private fun remaining(deadline: Long) =
            (deadline - System.nanoTime()).coerceAtLeast(1).nanoseconds

        private fun secondsSince(start: Long) = (System.nanoTime() - start) / 1e9

        // Detekt's SuspendFunInFinallySection only recognizes bare NonCancellable, not NonCancellable + Dispatcher.
        @Suppress("SuspendFunInFinallySection")
        suspend fun <T> withBoss(context: Context, action: suspend (UpstreamGuest) -> T): T =
            coroutineScope {
                val ready = CompletableDeferred<Boss>(coroutineContext.job)
                val connection = object : ServiceConnection {
                    override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                        ready.complete(BossBinder.asClient(binder))
                    }

                    override fun onServiceDisconnected(name: ComponentName) = Unit
                }
                var attempted = false
                try {
                    withContext(Dispatchers.Main) {
                        val intent = Intent(context, BossService::class.java)
                        // Keep the normal started-FGS lifetime across test-class bindings.
                        checkNotNull(context.startForegroundService(intent))
                        attempted = true
                        check(
                            context.bindService(
                                intent,
                                connection,
                                0,
                            ),
                        )
                    }
                    val endpoint = withTimeout(30.seconds) { ready.await() }
                    action(UpstreamGuest(endpoint))
                } finally {
                    ready.cancel()
                    withContext(NonCancellable + Dispatchers.Main) {
                        if (attempted) {
                            try {
                                context.unbindService(connection)
                            } catch (
                                _: IllegalArgumentException,
                            ) { /* A rejected bind may already be unregistered. */ }
                        }
                    }
                }
            }
    }
}
