package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.proto.hosted.ProcessInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.runsc.v1.RunscEdgeProto
import com.google.protobuf.ByteString
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** Adapts the single gRPC command contract to the same public AIDL used by the UI. */
internal class RunscCommand(
    private val supervisor: ISupervisor,
    private val session: RunscSession,
) {
    // Command boundary: report failures; cancellation and VM errors retain their semantics.
    @Suppress("TooGenericExceptionCaught")
    suspend fun execute(start: RunscEdgeProto.Start): Int = try {
        dispatch(start)
    } catch (error: CancellationException) {
        throw error
    } catch (error: Exception) {
        val message = "runsc: ${error.message ?: error}"
        Log.w(TAG, message)
        session.output.send(
            RunscEdgeProto.UpFrame.newBuilder()
                .setError(RunscEdgeProto.EdgeError.newBuilder().setMessage(message)).build(),
        )
        1
    }

    private suspend fun dispatch(start: RunscEdgeProto.Start): Int = when (start.commandCase) {
        RunscEdgeProto.Start.CommandCase.RUN -> {
            if (start.run.detach) {
                runDetached(start.run)
            } else {
                run(start.run.containerId, start.run.specJson) { container, stdio ->
                    container.start(stdio)
                }
            }
        }

        RunscEdgeProto.Start.CommandCase.RESTORE ->
            run(start.restore.containerId, start.restore.specJson) { container, stdio ->
                container.restore(start.restore.imagePath, stdio)
            }

        RunscEdgeProto.Start.CommandCase.EXEC -> exec(start.exec)

        RunscEdgeProto.Start.CommandCase.WAIT -> waitForContainer(start.wait.containerId)

        RunscEdgeProto.Start.CommandCase.COMMAND_NOT_SET, null -> error("runsc: 缺少命令")

        else -> {
            control(start)
            0
        }
    }

    /** Commands that complete with their Binder call and exit with 0. */
    private suspend fun control(start: RunscEdgeProto.Start) {
        when (start.commandCase) {
            RunscEdgeProto.Start.CommandCase.CREATE -> {
                session.stopInput()
                supervisor.createContainer(
                    ContainerParams(start.create.containerId, start.create.specJson),
                )
            }

            RunscEdgeProto.Start.CommandCase.START_CONTAINER -> {
                session.stopInput()
                startDetached(container(start.startContainer.containerId))
            }

            RunscEdgeProto.Start.CommandCase.KILL ->
                container(start.kill.containerId).signal(start.kill.signal, start.kill.all)

            RunscEdgeProto.Start.CommandCase.STATE -> {
                val state = container(start.state.containerId).state()
                stdout("${state.containerId} ${state.state} ${state.exitCode}\n")
            }

            RunscEdgeProto.Start.CommandCase.DELETE -> container(start.delete.containerId).delete()

            RunscEdgeProto.Start.CommandCase.PAUSE -> container(start.pause.containerId).pause()

            RunscEdgeProto.Start.CommandCase.RESUME -> container(start.resume.containerId).resume()

            RunscEdgeProto.Start.CommandCase.CHECKPOINT ->
                container(start.checkpoint.containerId)
                    .checkpoint(start.checkpoint.imagePath, start.checkpoint.leaveRunning)

            RunscEdgeProto.Start.CommandCase.PS -> processes(start.ps)

            RunscEdgeProto.Start.CommandCase.LIST_CONTAINERS -> stdout(
                supervisor.listContainers().joinToString("\n") {
                    "${it.containerId} ${it.state} ${it.exitCode}"
                } + "\n",
            )

            else -> error("runsc: 命令 ${start.commandCase} 不是控制命令")
        }
    }

    private fun container(id: String): IContainer =
        checkNotNull(supervisor.getContainer(id)) { "容器不存在: $id" }

    private suspend fun runDetached(request: RunscEdgeProto.Run): Int {
        session.stopInput()
        val created = supervisor.createContainer(
            ContainerParams(request.containerId, request.specJson),
        )
        var started = false
        try {
            startDetached(created)
            started = true
            return 0
        } finally {
            if (!started) {
                withContext(NonCancellable + Dispatchers.IO) {
                    runCatching { created.delete() }
                }
            }
        }
    }

    private fun startDetached(target: IContainer) {
        val device = File("/dev/null")
        ParcelFileDescriptor.open(device, ParcelFileDescriptor.MODE_READ_ONLY).use { input ->
            ParcelFileDescriptor.open(device, ParcelFileDescriptor.MODE_WRITE_ONLY).use { output ->
                ParcelFileDescriptor.open(
                    device,
                    ParcelFileDescriptor.MODE_WRITE_ONLY,
                ).use { error ->
                    target.start(arrayOf(input, output, error))
                }
            }
        }
    }

    private suspend fun processes(request: RunscEdgeProto.Ps) {
        val processes = container(request.containerId).processes().snapshot.processesList
        val text = when (request.format) {
            RunscEdgeProto.Ps.Format.TABLE -> processTable(processes)
            RunscEdgeProto.Ps.Format.JSON -> Json.encodeToString(processes.map { it.pid })
            else -> error("runsc ps: 不支持的格式 ${request.formatValue}")
        }
        stdout(text + "\n")
    }

    private fun processTable(processes: List<ProcessInfo>): String {
        val rows =
            listOf(listOf("UID", "PID", "PPID", "PGID", "C", "TTY", "STIME", "TIME", "CMD")) +
                processes.map {
                    listOf(
                        it.uid.toUInt().toString(), it.pid.toString(), it.ppid.toString(),
                        it.pgid.toString(), it.c.toString(), it.tty, it.stime, it.time, it.cmd,
                    )
                }
        val widths = rows.first().indices.map { column ->
            maxOf(PROCESS_COLUMN_WIDTH, rows.maxOf { it[column].length } + PROCESS_COLUMN_PADDING)
        }
        return rows.joinToString("\n") { row ->
            row.mapIndexed { column, cell ->
                if (column == row.lastIndex) cell else cell.padEnd(widths[column])
            }.joinToString("")
        }
    }

    private suspend fun stdout(text: String) {
        session.output.send(
            RunscEdgeProto.UpFrame.newBuilder().setStdout(ByteString.copyFromUtf8(text)).build(),
        )
    }

    private suspend fun waitForContainer(id: String): Int {
        session.stopInput()
        val target = container(id)
        val exit = CompletableDeferred<Int>()
        val listener = object : IContainerListener.Stub() {
            override fun onExit(code: Int) {
                exit.complete(code)
            }
        }
        try {
            target.addListener(listener)
            val result = WaitResult(id, exit.await())
            stdout(Json.encodeToString(result) + "\n")
            return 0
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                // The run owner may already have deleted the container after exit.
                runCatching { target.removeListener(listener) }
            }
        }
    }

    /** Creates a container, hands stdio to [launch], waits for init and deletes it. */
    private suspend fun run(
        containerId: String,
        specJson: String,
        launch: (IContainer, Array<ParcelFileDescriptor?>) -> Unit,
    ): Int = coroutineScope {
        val stdio = RunscStdio(session, this)
        var created: IContainer? = null
        val exit = CompletableDeferred<Int>()
        val listener = object : IContainerListener.Stub() {
            override fun onExit(code: Int) {
                exit.complete(code)
            }
        }
        try {
            val value = supervisor.createContainer(ContainerParams(containerId, specJson))
            created = value
            stdio.handoff { launch(value, it) }
            value.addListener(listener)
            exit.await()
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                stdio.finish()
                runCatching { created?.removeListener(listener) }
                runCatching { created?.delete() }
            }
        }
    }

    private suspend fun exec(request: RunscEdgeProto.Exec): Int = coroutineScope {
        val target = container(request.containerId)
        val stdio = RunscStdio(session, this)
        var running: IExecSession? = null
        var completed = false
        try {
            val started = stdio.handoff { target.exec(request.argvList.toTypedArray(), it) }
            running = started
            val exit = CompletableDeferred<Int>()
            started.addListener(object : IExecSessionListener.Stub() {
                override fun onExit(code: Int) {
                    exit.complete(code)
                }
            })
            exit.await().also { completed = true }
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                if (!completed) runCatching { running?.signal(OsConstants.SIGKILL) }
                stdio.finish()
            }
        }
    }

    @Serializable
    private data class WaitResult(val id: String, val exitStatus: Int)

    companion object {
        private const val TAG = "RunscCommand"
        private const val PROCESS_COLUMN_WIDTH = 10
        private const val PROCESS_COLUMN_PADDING = 3
    }
}
