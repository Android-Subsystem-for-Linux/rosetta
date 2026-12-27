package com.github.asl.devtools

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.asl.binder.discovery.BinderDiscovery
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryControlBinder
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.process.Supervisor
import com.github.asl.proto.hosted.Features
import com.google.protobuf.ByteString
import kotlinx.coroutines.CancellationException

/** Adapts the single gRPC command contract to public Binder RPCs and registered extensions. */
internal class DevToolsCommand(
    private val supervisor: Supervisor,
    private val session: DevToolsSession,
) {
    private val lifecycle = DevToolsLifecycle(supervisor, session, ::named, ::container)
    private val inspect = DevToolsInspect(supervisor, session, ::container)

    // Command boundary: report failures; cancellation and VM errors retain their semantics.
    suspend fun execute(start: Start): Int = try {
        dispatch(start)
    } catch (error: CancellationException) {
        throw error
    } catch (error: Exception) {
        val message = "runsc: ${error.message ?: error}"
        Log.w(TAG, message)
        session.output.send(
            UpFrame.newBuilder()
                .setError(EdgeError.newBuilder().setMessage(message)).build(),
        )
        1
    }

    private suspend fun dispatch(start: Start): Int = when (start.commandCase) {
        Start.CommandCase.RUN ->
            lifecycle.run(start.run.container, start.run.detach) { container, stdio ->
                container.start(stdio)
            }

        Start.CommandCase.RESTORE ->
            lifecycle.run(start.restore.container, start.restore.detach) { container, stdio ->
                container.restore(start.restore.imagePath, stdio)
            }

        Start.CommandCase.EXEC -> lifecycle.exec(start.exec)

        Start.CommandCase.PORT_FORWARD -> {
            val request = start.portForward
            val socket = container(request.containerId).connect("tcp", "127.0.0.1:${request.port}")
            session.relaySocket(socket)
            0
        }

        Start.CommandCase.WAIT -> lifecycle.waitForContainer(start.wait.containerId)

        Start.CommandCase.EVENTS -> inspect.events(start.events)

        Start.CommandCase.READ_FILE -> stream {
            val request = start.readFile
            container(request.containerId).readFile(request.path, request.offset, request.size)
        }

        Start.CommandCase.DEBUG -> inspect.debug(start.debug)

        Start.CommandCase.PROFILE -> stream {
            val command = start.profile
            container(command.containerId).profile(command.request.toByteArray())
        }

        Start.CommandCase.METRIC_METADATA -> stream {
            container(start.metricMetadata.containerId).metricMetadata()
        }

        Start.CommandCase.EXPORT_METRICS -> stream {
            val command = start.exportMetrics
            container(command.containerId).exportMetrics(command.prefix, command.filter)
        }

        Start.CommandCase.TRACE -> inspect.trace(start.trace)

        Start.CommandCase.COMMAND_NOT_SET, null -> error("runsc: 缺少命令")

        else -> {
            control(start)
            0
        }
    }

    /** Commands that complete with their Binder call and exit with 0. */
    private suspend fun control(start: Start) {
        when (start.commandCase) {
            Start.CommandCase.CREATE -> {
                session.stopInput()
                lifecycle.create(start.create)
            }

            Start.CommandCase.START_CONTAINER -> {
                session.stopInput()
                container(start.startContainer.containerId).start(DETACHED_STDIO)
            }

            Start.CommandCase.KILL -> {
                val request = start.kill
                container(request.containerId)
                    .signal(request.containerId, request.signal, request.all)
            }

            Start.CommandCase.STATE -> inspect.state(start.state.containerId)

            Start.CommandCase.DELETE -> {
                val id = named(start.delete.containerId).info.id
                supervisor.stopEmployee(id)
            }

            Start.CommandCase.PAUSE ->
                container(start.pause.containerId).pause()

            Start.CommandCase.RESUME ->
                container(start.resume.containerId).resume()

            Start.CommandCase.CHECKPOINT -> {
                val command = start.checkpoint
                container(command.containerId).checkpoint(command.imagePath, command.leaveRunning)
            }

            Start.CommandCase.PS -> inspect.processes(start.ps)

            Start.CommandCase.MEMORY_USAGE -> inspect.memoryUsage(start.memoryUsage)

            Start.CommandCase.FEATURES ->
                stdout("${RunscFormatter.featuresJson(FEATURES)}\n")

            Start.CommandCase.CPU_FEATURES -> inspect.cpuFeatures(start.cpuFeatures)

            Start.CommandCase.SYSCALLS -> inspect.syscalls(start.syscalls)

            Start.CommandCase.UPDATE_PIDS_LIMIT -> {
                val request = start.updatePidsLimit
                container(request.containerId).updatePidsLimit(request.limit)
            }

            Start.CommandCase.READ_CONTROL -> {
                val file = start.readControl
                val value = container(file.containerId)
                    .readCgroupControl(file.controller, file.path, file.name)
                stdout("$value\n")
            }

            Start.CommandCase.WRITE_CONTROL -> {
                val command = start.writeControl
                val file = command.file
                container(file.containerId)
                    .writeCgroupControl(file.controller, file.path, file.name, command.value)
            }

            Start.CommandCase.LIST_PLATFORMS ->
                stdout(PLATFORMS.joinToString("") { "$it\n" })

            Start.CommandCase.LIST_CONTAINERS -> inspect.listContainers(start.listContainers)

            Start.CommandCase.DISPLAY -> display(start.display)

            else -> error("devtools: 命令 ${start.commandCase} 不是控制命令")
        }
    }

    private suspend fun display(request: Display) {
        session.stopInput()
        when (request.operationCase) {
            Display.OperationCase.OPEN -> {
                val open = request.open
                BinderDiscovery.instance.invoke(DisplayExtensionBinder) {
                    it.open(open.containerId, open.containerName)
                }
            }

            Display.OperationCase.CLOSE ->
                BinderDiscovery.instance.invoke(DisplayExtensionBinder) { it.close() }

            Display.OperationCase.OPERATION_NOT_SET, null ->
                error("devtools display: 缺少操作类型")
        }
    }

    private suspend fun named(id: String): NamedEmployee = checkNotNull(
        supervisor.find(id),
    ) { "容器不存在: $id" }

    /** The Sentry of a runsc container, a named top-level Employee. */
    private suspend fun container(id: String): SentryControl = SentryControlBinder.asClient(
        checkNotNull(named(id).endpoint) { "容器 $id 的 Sentry 已经退出" },
    )

    private suspend fun stdout(text: String) {
        session.output.send(
            UpFrame.newBuilder().setStdout(ByteString.copyFromUtf8(text)).build(),
        )
    }

    private suspend fun stream(open: suspend () -> SharedReadableChannel): Int {
        session.stopInput()
        session.relayOutput(open())
        return 0
    }

    internal companion object {
        const val TAG = "DevToolsCommand"
        val SENTRY = EmployeeType("sentry")

        /** Missing stdio: the Sentry supplies pipes that read EOF and discard output. */
        val DETACHED_STDIO = arrayOfNulls<ParcelFileDescriptor>(3)

        val PLATFORMS = listOf("asl")
        val FEATURES: Features = Features.newBuilder()
            .setOciVersionMin("1.0.0")
            .setOciVersionMax("1.0.2")
            .addAllMountOptions(listOf("ro", "rw"))
            .addAllLinuxNamespaces(listOf("ipc", "mount", "network", "pid", "uts"))
            .build()

        fun statusName(state: Int): String = when (state) {
            SentryState.STATE_CREATING -> "creating"
            SentryState.STATE_CREATED -> "created"
            SentryState.STATE_RUNNING -> "running"
            SentryState.STATE_PAUSED -> "paused"
            SentryState.STATE_STOPPED -> "stopped"
            else -> error("runsc: 未知容器状态 $state")
        }
    }
}
