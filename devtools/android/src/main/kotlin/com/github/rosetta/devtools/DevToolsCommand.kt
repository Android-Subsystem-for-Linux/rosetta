package com.github.rosetta.devtools

import android.os.DeadObjectException
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.binder.BinderRpc
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.CpuFeatures
import com.github.rosetta.proto.hosted.Features
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.ProcessList
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.github.rosetta.proto.hosted.TraceSessionList
import com.github.rosetta.sys.core.ExecSessionControl
import com.github.rosetta.sys.core.ExecSessionListener
import com.github.rosetta.sys.core.SentryControl
import com.github.rosetta.sys.core.SentryControlBinder
import com.github.rosetta.sys.core.SentryListener
import com.github.rosetta.sys.core.SentryListenerBinder
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.Supervisor
import com.github.rosetta.worker.parcel.NamedWorker
import com.github.rosetta.worker.parcel.SharedByteStream
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerRequest
import com.google.protobuf.ByteString
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/** Adapts the single gRPC command contract to public Binder RPCs and registered extensions. */
internal class DevToolsCommand(
    private val supervisor: Supervisor,
    private val extensions: DevToolsExtensionRegistry,
    private val session: DevToolsSession,
) {

    // Command boundary: report failures; cancellation and VM errors retain their semantics.
    @Suppress("TooGenericExceptionCaught")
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
            run(start.run.container, start.run.detach) { container, stdio ->
                container.start(stdio)
            }

        Start.CommandCase.RESTORE ->
            run(start.restore.container, start.restore.detach) { container, stdio ->
                container.restore(start.restore.imagePath, stdio)
            }

        Start.CommandCase.EXEC -> exec(start.exec)

        Start.CommandCase.PORT_FORWARD -> {
            val request = start.portForward
            val socket = container(request.containerId).connect("tcp", "127.0.0.1:${request.port}")
            session.relaySocket(socket)
            0
        }

        Start.CommandCase.WAIT -> waitForContainer(start.wait.containerId)

        Start.CommandCase.EVENTS -> events(start.events)

        Start.CommandCase.READ_FILE -> stream {
            val request = start.readFile
            container(request.containerId).readFile(request.path, request.offset, request.size)
        }

        Start.CommandCase.DEBUG -> debug(start.debug)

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

        Start.CommandCase.TRACE -> trace(start.trace)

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
                create(start.create)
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

            Start.CommandCase.STATE -> state(start.state.containerId)

            Start.CommandCase.DELETE -> {
                val id = named(start.delete.containerId).info.id
                supervisor.stopWorker(id)
            }

            Start.CommandCase.PAUSE ->
                container(start.pause.containerId).pause()

            Start.CommandCase.RESUME ->
                container(start.resume.containerId).resume()

            Start.CommandCase.CHECKPOINT -> {
                val command = start.checkpoint
                container(command.containerId).checkpoint(command.imagePath, command.leaveRunning)
            }

            Start.CommandCase.PS -> processes(start.ps)

            Start.CommandCase.MEMORY_USAGE -> memoryUsage(start.memoryUsage)

            Start.CommandCase.FEATURES ->
                stdout("${RunscFormatter.featuresJson(FEATURES)}\n")

            Start.CommandCase.CPU_FEATURES -> cpuFeatures(start.cpuFeatures)

            Start.CommandCase.SYSCALLS -> syscalls(start.syscalls)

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

            Start.CommandCase.LIST_CONTAINERS -> listContainers(start.listContainers)

            Start.CommandCase.DISPLAY -> display(start.display)

            else -> error("devtools: 命令 ${start.commandCase} 不是控制命令")
        }
    }

    private suspend fun display(request: Display) {
        session.stopInput()
        when (request.operationCase) {
            Display.OperationCase.OPEN -> {
                val open = request.open
                extensions.invoke(DisplayExtension.POINT) {
                    it.open(open.containerId, open.containerName)
                }
            }

            Display.OperationCase.CLOSE ->
                extensions.invoke(DisplayExtension.POINT) { it.close() }

            Display.OperationCase.OPERATION_NOT_SET, null ->
                error("devtools display: 缺少操作类型")
        }
    }

    private suspend fun named(id: String): NamedWorker = checkNotNull(
        supervisor.find(id),
    ) { "容器不存在: $id" }

    /** The Sentry of a runsc container, a named top-level Worker. */
    private suspend fun container(id: String): SentryControl = SentryControlBinder.asClient(
        checkNotNull(named(id).endpoint) { "容器 $id 的 Sentry 已经退出" },
    )

    private class Created(val worker: WorkerId, val sentry: SentryControl)

    /**
     * The exit code of the container's init. When the Sentry dies first, the code is the one
     * that it reported to Supervisor before dying, or the kill status.
     */
    private inner class ExitWatch(private val id: String, private val sentry: SentryControl) :
        AutoCloseable {
        private val exit = CompletableDeferred<Int>()
        private val died = CompletableDeferred<Unit>()
        private val listener = SentryListenerBinder.bind(
            object : SentryListener {
                override fun onExit(code: Int) {
                    exit.complete(code)
                }
            },
        )
        private val death = IBinder.DeathRecipient { died.complete(Unit) }

        init {
            try {
                BinderRpc.binderOf(sentry).linkToDeath(death, 0)
                sentry.addListener(listener)
            } catch (_: DeadObjectException) {
                died.complete(Unit)
            }
        }

        suspend fun await(): Int = select {
            exit.onAwait { it }
            died.onAwait {
                val recorded = try {
                    supervisor.find(id)?.info?.exitCode
                } catch (error: CancellationException) {
                    throw error
                } catch (error: Exception) {
                    Log.w(TAG, "Reading the exit code of $id failed", error)
                    null
                }
                recorded ?: WorkerInfo.KILLED_EXIT_CODE
            }
        }

        override fun close() {
            runCatching { BinderRpc.binderOf(sentry).unlinkToDeath(death, 0) }.onFailure {}
            // The run owner may already have deleted the container after exit.
            runCatching { sentry.removeListener(listener) }.onFailure {}
        }
    }

    private suspend fun create(config: ContainerConfig): Created {
        val arguments = SentryRole.Arguments(
            config.containerId,
            config.specJson,
            bundlePath = if (config.hasBundlePath()) config.bundlePath else null,
        )
        val spawned = supervisor.spawn(WorkerRequest(SENTRY, arguments, config.containerId))
        var initialized = false
        try {
            val sentry = SentryControlBinder.asClient(spawned.endpoint)
            sentry.initialize()
            initialized = true
            return Created(spawned.id, sentry)
        } finally {
            if (!initialized) stopBestEffort(spawned.id)
        }
    }

    private suspend fun runDetached(
        config: ContainerConfig,
        launch: suspend (SentryControl, Array<ParcelFileDescriptor?>) -> Unit,
    ): Int {
        session.stopInput()
        val created = create(config)
        var started = false
        try {
            launch(created.sentry, DETACHED_STDIO)
            started = true
            return 0
        } finally {
            if (!started) stopBestEffort(created.worker)
        }
    }

    private suspend fun stopBestEffort(id: WorkerId) = withContext(NonCancellable) {
        runCatching { supervisor.stopWorker(id) }.onFailure {}
    }

    private suspend fun processes(request: Ps) {
        val processes = ProcessList.parseFrom(
            container(request.containerId).processes(request.containerId),
        ).processesList
        val text = when (request.format) {
            Ps.Format.TABLE -> RunscFormatter.processTable(processes)
            Ps.Format.JSON -> Json.encodeToString(processes.map { it.pid })
            else -> error("runsc ps: 不支持的格式 ${request.formatValue}")
        }
        stdout(text + "\n")
    }

    private suspend fun listContainers(request: ListContainers) {
        val ids = supervisor.listWorkers()
            .filter { it.role == SENTRY && it.parent == null }
            .mapNotNull { it.name }
        val containers = coroutineScope {
            ids.map { id ->
                async {
                    runCatching { summaryOrNull(id) }.getOrElse { error ->
                        if (error is CancellationException) throw error
                        Log.w(TAG, "Skipping container $id during list", error)
                        null
                    }
                }
            }.awaitAll().filterNotNull()
        }
        val text = when (request.format) {
            ListContainers.Format.TEXT -> containers.joinToString("\n") {
                "${it.id} ${it.state} ${it.exitCode}"
            } + "\n"

            ListContainers.Format.JSON ->
                Json.encodeToString(containers.map(Summary::json)) + "\n"

            ListContainers.Format.IDS ->
                containers.joinToString("") { "${it.id}\n" }

            else -> error("runsc list: 不支持的格式 ${request.formatValue}")
        }
        if (text.isNotEmpty()) stdout(text)
    }

    /**
     * A container's state. A Sentry whose process is gone reports its last exit code, or the
     * exit status of its kill; its bundle comes from its birth arguments.
     */
    private class Summary(
        val id: String,
        val state: Int,
        val exitCode: Int,
        val pid: Int?,
        val arguments: SentryRole.Arguments,
    ) {
        fun json() = ContainerSummary(id, statusName(state), exitCode)
    }

    private suspend fun summaryOrNull(id: String): Summary? {
        val worker = supervisor.find(id) ?: return null
        val arguments = worker.launch.arguments as SentryRole.Arguments
        val endpoint = worker.endpoint ?: return Summary(
            id,
            SentryState.STATE_STOPPED,
            worker.info.exitCode ?: WorkerInfo.KILLED_EXIT_CODE,
            null,
            arguments,
        )
        return try {
            val state = SentryControlBinder.asClient(endpoint).state()
            Summary(id, state.state, state.exitCode, state.pid, arguments)
        } catch (_: DeadObjectException) {
            val refreshed = supervisor.find(id) ?: return null
            Summary(
                id,
                SentryState.STATE_STOPPED,
                refreshed.info.exitCode ?: WorkerInfo.KILLED_EXIT_CODE,
                null,
                arguments,
            )
        }
    }

    private suspend fun summary(id: String): Summary =
        checkNotNull(summaryOrNull(id)) { "容器不存在: $id" }

    private suspend fun state(id: String) {
        val summary = summary(id)
        val bundle = summary.arguments.bundlePath
        val text = if (bundle == null) {
            Json.encodeToString(summary.json())
        } else {
            val paused = summary.state == SentryState.STATE_PAUSED
            val annotations = Json.parseToJsonElement(summary.arguments.specJson)
                .jsonObject["annotations"]?.jsonObject.orEmpty()
            buildJsonObject {
                put("ociVersion", FEATURES.ociVersionMax)
                put("id", id)
                put("status", if (paused) "running" else statusName(summary.state))
                put("bundle", bundle)
                summary.pid?.let { put("pid", it) }
                if (paused) put("paused", true)
                if (annotations.isNotEmpty()) put("annotations", JsonObject(annotations))
                put("exitCode", summary.exitCode)
            }.toString()
        }
        stdout("$text\n")
    }

    private suspend fun memoryUsage(request: MemoryUsageRequest) {
        val usage = MemoryUsage.parseFrom(
            container(request.containerId).memoryUsage(request.full),
        )
        stdout("${RunscFormatter.memoryUsageJson(usage)}\n")
    }

    private suspend fun cpuFeatures(request: CpuFeaturesRequest) {
        val features = CpuFeatures.parseFrom(container(request.containerId).cpuFeatures())
        val values = if (request.bitmask) {
            features.bitmaskList.joinToString(",") {
                "0x${it.toUInt().toString(16).padStart(8, '0')}"
            }
        } else {
            features.namesList.joinToString(",")
        }
        stdout("$values\n")
    }

    private suspend fun syscalls(request: SyscallsRequest) {
        val table = SyscallCompatibility.parseFrom(
            container(request.containerId).syscallCompatibility(request.os, request.arch),
        )
        val text = when (request.format) {
            SyscallsRequest.Format.TABLE -> RunscFormatter.syscallTable(table)

            SyscallsRequest.Format.CSV -> RunscFormatter.syscallCsv(table)

            SyscallsRequest.Format.JSON -> RunscFormatter.syscallJson(
                table,
            ).toString()

            else -> error("runsc help syscalls: 不支持的格式 ${request.formatValue}")
        }
        stdout("$text\n")
    }

    private suspend fun events(request: Events): Int {
        require(request.intervalSeconds > 0) { "runsc events: 非法采集间隔 ${request.intervalSeconds} 秒" }
        session.stopInput()
        val target = container(request.containerId)
        while (true) {
            val stats = ContainerStats.parseFrom(target.stats(request.containerId))
            val sample = RunscFormatter.statsJson(request.containerId, stats)
            stdout("$sample\n")
            if (request.stats) return 0
            delay(request.intervalSeconds.seconds)
        }
    }

    private suspend fun stdout(text: String) {
        session.output.send(
            UpFrame.newBuilder().setStdout(ByteString.copyFromUtf8(text)).build(),
        )
    }

    private suspend fun stream(open: suspend () -> SharedByteStream): Int {
        session.stopInput()
        session.relayOutput(open())
        return 0
    }

    private suspend fun trace(request: Trace): Int {
        val target = container(request.containerId)
        session.stopInput()
        when (request.operationCase) {
            Trace.OperationCase.CREATE -> {
                target.createTrace(request.create.toByteArray())
                stdout("Trace session \"${request.create.session.name}\" created.\n")
            }

            Trace.OperationCase.DELETE_NAME -> {
                target.deleteTrace(request.deleteName)
                stdout("Trace session \"${request.deleteName}\" deleted.\n")
            }

            Trace.OperationCase.LIST -> {
                val snapshots = TraceSessionList.parseFrom(target.listTrace())
                val text = buildString {
                    appendLine("SESSIONS (${snapshots.sessionsCount})")
                    for (snapshot in snapshots.sessionsList) {
                        appendLine("\"${snapshot.name}\"")
                        for (sink in snapshot.sinksList) {
                            appendLine("\tSink: \"${sink.name}\", dropped: ${sink.droppedCount}")
                        }
                    }
                }
                stdout(text)
            }

            Trace.OperationCase.METADATA ->
                session.relayOutput(target.traceMetadata())

            Trace.OperationCase.STREAM -> session.relayOutput(target.streamTrace())

            Trace.OperationCase.OPERATION_NOT_SET, null -> error("runsc trace: 缺操作")
        }
        return 0
    }

    private suspend fun debug(request: Debug): Int {
        session.stopInput()
        val target = container(request.containerId)
        if (request.hasLogLevel()) target.setLogLevel(request.logLevel)
        if (request.stacks) session.relayOutput(target.dumpStacks())
        if (request.ps) {
            val list = ProcessList.parseFrom(
                target.processes(request.containerId),
            ).processesList
            stdout(RunscFormatter.processTable(list) + "\n")
        }
        return 0
    }

    private suspend fun waitForContainer(id: String): Int {
        session.stopInput()
        val worker = named(id)
        val endpoint = worker.endpoint
        if (endpoint == null) {
            val code = worker.info.exitCode ?: WorkerInfo.KILLED_EXIT_CODE
            stdout(Json.encodeToString(WaitResult(id, code)) + "\n")
            return 0
        }
        val watch = ExitWatch(id, SentryControlBinder.asClient(endpoint))
        try {
            stdout(Json.encodeToString(WaitResult(id, watch.await())) + "\n")
            return 0
        } finally {
            withContext(NonCancellable + Dispatchers.IO) { watch.close() }
        }
    }

    /** Owns a new container until foreground completion or successful detached launch. */
    private suspend fun run(
        config: ContainerConfig,
        detach: Boolean,
        launch: suspend (SentryControl, Array<ParcelFileDescriptor?>) -> Unit,
    ): Int = coroutineScope {
        if (detach) return@coroutineScope runDetached(config, launch)
        val stdio = RunscStdio(session, this)
        var created: Created? = null
        var watch: ExitWatch? = null
        try {
            val value = create(config)
            created = value
            stdio.handoff { launch(value.sentry, it) }
            ExitWatch(config.containerId, value.sentry).also { watch = it }.await()
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                stdio.finish()
                watch?.close()
                created?.let { stopBestEffort(it.worker) }
            }
        }
    }

    private suspend fun exec(request: Exec): Int = coroutineScope {
        val target = container(request.containerId)
        val stdio = RunscStdio(session, this)
        var running: ExecSessionControl? = null
        var death: IBinder.DeathRecipient? = null
        var completed = false
        try {
            val started = stdio.handoff { fds ->
                target.exec(request.containerId, request.request.toByteArray(), fds)
            }
            running = started
            val exit = CompletableDeferred<Int>()
            val recipient = IBinder.DeathRecipient {
                exit.complete(WorkerInfo.KILLED_EXIT_CODE)
            }
            death = recipient
            try {
                BinderRpc.binderOf(started).linkToDeath(recipient, 0)
                started.addListener(object : ExecSessionListener {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                })
            } catch (_: DeadObjectException) {
                exit.complete(WorkerInfo.KILLED_EXIT_CODE)
            }
            exit.await().also { completed = true }
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                val active = running
                val recipient = death
                if (active != null && recipient != null) {
                    runCatching {
                        BinderRpc.binderOf(active).unlinkToDeath(recipient, 0)
                    }.onFailure {}
                }
                if (!completed) runCatching { active?.signal(OsConstants.SIGKILL) }.onFailure {}
                stdio.finish()
            }
        }
    }

    @Serializable
    private data class WaitResult(val id: String, val exitStatus: Int)

    @Serializable
    private data class ContainerSummary(val id: String, val status: String, val exitCode: Int)

    private companion object {
        const val TAG = "DevToolsCommand"
        val SENTRY = SentryRole.Factory().key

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
