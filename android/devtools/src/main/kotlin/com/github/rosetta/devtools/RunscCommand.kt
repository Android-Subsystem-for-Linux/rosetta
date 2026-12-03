package com.github.rosetta.devtools

import android.os.DeadObjectException
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.arch.ISupervisor
import com.github.rosetta.arch.parcel.NamedWorker
import com.github.rosetta.arch.parcel.WorkerId
import com.github.rosetta.arch.parcel.WorkerInfo
import com.github.rosetta.arch.parcel.WorkerRequest
import com.github.rosetta.core.IExecSession
import com.github.rosetta.core.IExecSessionListener
import com.github.rosetta.core.ISentry
import com.github.rosetta.core.ISentryListener
import com.github.rosetta.core.SentryRole
import com.github.rosetta.core.parcel.Envelope
import com.github.rosetta.core.parcel.SentryState
import com.github.rosetta.core.parcel.SharedByteStream
import com.github.rosetta.core.runsc.RunscEdgeProto
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.Features
import com.github.rosetta.proto.hosted.ProcessInfo
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.google.protobuf.ByteString
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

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
        RunscEdgeProto.Start.CommandCase.RUN ->
            run(start.run.container, start.run.detach) { container, stdio ->
                container.start(stdio)
            }

        RunscEdgeProto.Start.CommandCase.RESTORE ->
            run(start.restore.container, start.restore.detach) { container, stdio ->
                container.restore(start.restore.imagePath, stdio)
            }

        RunscEdgeProto.Start.CommandCase.EXEC -> exec(start.exec)

        RunscEdgeProto.Start.CommandCase.PORT_FORWARD -> {
            val request = start.portForward
            val address = "127.0.0.1:${request.port}"
            session.relaySocket(container(request.containerId).connect("tcp", address))
            0
        }

        RunscEdgeProto.Start.CommandCase.WAIT -> waitForContainer(start.wait.containerId)

        RunscEdgeProto.Start.CommandCase.EVENTS -> events(start.events)

        RunscEdgeProto.Start.CommandCase.READ_FILE -> stream {
            val request = start.readFile
            container(request.containerId).readFile(request.path, request.offset, request.size)
        }

        RunscEdgeProto.Start.CommandCase.DEBUG -> debug(start.debug)

        RunscEdgeProto.Start.CommandCase.PROFILE -> stream {
            val command = start.profile
            container(command.containerId).profile(Envelope(command.request))
        }

        RunscEdgeProto.Start.CommandCase.METRIC_METADATA -> stream {
            container(start.metricMetadata.containerId).metricMetadata()
        }

        RunscEdgeProto.Start.CommandCase.EXPORT_METRICS -> stream {
            val command = start.exportMetrics
            container(command.containerId).exportMetrics(command.prefix, command.filter)
        }

        RunscEdgeProto.Start.CommandCase.TRACE -> trace(start.trace)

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
                create(start.create)
            }

            RunscEdgeProto.Start.CommandCase.START_CONTAINER -> {
                session.stopInput()
                container(start.startContainer.containerId).start(DETACHED_STDIO)
            }

            RunscEdgeProto.Start.CommandCase.KILL -> {
                val request = start.kill
                container(request.containerId)
                    .signal(request.containerId, request.signal, request.all)
            }

            RunscEdgeProto.Start.CommandCase.STATE -> state(start.state.containerId)

            RunscEdgeProto.Start.CommandCase.DELETE ->
                supervisor.stopWorker(named(start.delete.containerId).info.id)

            RunscEdgeProto.Start.CommandCase.PAUSE -> container(start.pause.containerId).pause()

            RunscEdgeProto.Start.CommandCase.RESUME -> container(start.resume.containerId).resume()

            RunscEdgeProto.Start.CommandCase.CHECKPOINT ->
                container(start.checkpoint.containerId)
                    .checkpoint(start.checkpoint.imagePath, start.checkpoint.leaveRunning)

            RunscEdgeProto.Start.CommandCase.PS -> processes(start.ps)

            RunscEdgeProto.Start.CommandCase.MEMORY_USAGE -> memoryUsage(start.memoryUsage)

            RunscEdgeProto.Start.CommandCase.FEATURES -> features()

            RunscEdgeProto.Start.CommandCase.CPU_FEATURES -> cpuFeatures(start.cpuFeatures)

            RunscEdgeProto.Start.CommandCase.SYSCALLS -> syscalls(start.syscalls)

            RunscEdgeProto.Start.CommandCase.UPDATE_PIDS_LIMIT -> {
                val request = start.updatePidsLimit
                container(request.containerId).updatePidsLimit(request.limit)
            }

            RunscEdgeProto.Start.CommandCase.READ_CONTROL -> {
                val file = start.readControl
                val target = container(file.containerId)
                val value = target.readCgroupControl(file.controller, file.path, file.name)
                stdout("$value\n")
            }

            RunscEdgeProto.Start.CommandCase.WRITE_CONTROL -> {
                val command = start.writeControl
                val file = command.file
                val target = container(file.containerId)
                target.writeCgroupControl(file.controller, file.path, file.name, command.value)
            }

            RunscEdgeProto.Start.CommandCase.LIST_PLATFORMS ->
                stdout(PLATFORMS.joinToString("") { "$it\n" })

            RunscEdgeProto.Start.CommandCase.LIST_CONTAINERS -> listContainers(start.listContainers)

            else -> error("runsc: 命令 ${start.commandCase} 不是控制命令")
        }
    }

    private fun named(id: String): NamedWorker = checkNotNull(supervisor.find(id)) { "容器不存在: $id" }

    /** The Sentry of a runsc container, a named top-level Worker. */
    private fun container(id: String): ISentry = ISentry.Stub.asInterface(
        checkNotNull(named(id).endpoint) { "容器 $id 的 Sentry 已经退出" },
    )

    private class Created(val worker: WorkerId, val sentry: ISentry)

    /**
     * The exit code of the container's init. When the Sentry dies first, the code is the one
     * that it reported to Supervisor before dying, or the kill status.
     */
    private inner class ExitWatch(private val id: String, private val sentry: ISentry) :
        AutoCloseable {
        private val exit = CompletableDeferred<Int>()
        private val listener = object : ISentryListener.Stub() {
            override fun onExit(code: Int) {
                exit.complete(code)
            }
        }
        private val death = IBinder.DeathRecipient {
            val recorded = runCatching { supervisor.find(id)?.info?.exitCode }
                .onFailure { error -> Log.w(TAG, "Reading the exit code of $id failed", error) }
                .getOrNull()
            exit.complete(recorded ?: WorkerInfo.KILLED_EXIT_CODE)
        }

        init {
            try {
                sentry.asBinder().linkToDeath(death, 0)
                sentry.addListener(listener)
            } catch (_: DeadObjectException) {
                death.binderDied()
            }
        }

        suspend fun await(): Int = exit.await()

        override fun close() {
            sentry.asBinder().unlinkToDeath(death, 0)
            // The run owner may already have deleted the container after exit.
            runCatching { sentry.removeListener(listener) }
        }
    }

    private fun create(config: RunscEdgeProto.ContainerConfig): Created {
        val arguments = SentryRole.Arguments(
            config.containerId,
            config.specJson,
            bundlePath = if (config.hasBundlePath()) config.bundlePath else null,
        )
        val spawned = supervisor.spawn(WorkerRequest(SENTRY, arguments, config.containerId))
        var initialized = false
        try {
            val sentry = ISentry.Stub.asInterface(spawned.endpoint)
            sentry.initialize()
            initialized = true
            return Created(spawned.id, sentry)
        } finally {
            if (!initialized) runCatching { supervisor.stopWorker(spawned.id) }
        }
    }

    private suspend fun runDetached(
        config: RunscEdgeProto.ContainerConfig,
        launch: (ISentry, Array<ParcelFileDescriptor?>) -> Unit,
    ): Int {
        session.stopInput()
        val created = create(config)
        var started = false
        try {
            launch(created.sentry, DETACHED_STDIO)
            started = true
            return 0
        } finally {
            if (!started) {
                withContext(NonCancellable + Dispatchers.IO) {
                    runCatching { supervisor.stopWorker(created.worker) }
                }
            }
        }
    }

    private suspend fun processes(request: RunscEdgeProto.Ps) {
        val processes = container(request.containerId)
            .processes(request.containerId).payload.processesList
        val text = when (request.format) {
            RunscEdgeProto.Ps.Format.TABLE -> processTable(processes)
            RunscEdgeProto.Ps.Format.JSON -> Json.encodeToString(processes.map { it.pid })
            else -> error("runsc ps: 不支持的格式 ${request.formatValue}")
        }
        stdout(text + "\n")
    }

    private suspend fun listContainers(request: RunscEdgeProto.ListContainers) {
        val containers = supervisor.listWorkers()
            .filter { it.role == SENTRY && it.parent == null && it.name != null }
            .map { summary(requireNotNull(it.name)) }
        val text = when (request.format) {
            RunscEdgeProto.ListContainers.Format.TEXT -> containers.joinToString("\n") {
                "${it.id} ${it.state} ${it.exitCode}"
            } + "\n"

            RunscEdgeProto.ListContainers.Format.JSON -> {
                Json.encodeToString(containers.map(Summary::json)) + "\n"
            }

            RunscEdgeProto.ListContainers.Format.IDS ->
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

    private fun summary(id: String): Summary {
        val worker = named(id)
        val arguments = worker.launch.arguments as SentryRole.Arguments
        val endpoint = worker.endpoint ?: return Summary(
            id,
            SentryState.STATE_STOPPED,
            worker.info.exitCode ?: WorkerInfo.KILLED_EXIT_CODE,
            null,
            arguments,
        )
        val state = ISentry.Stub.asInterface(endpoint).state()
        return Summary(id, state.state, state.exitCode, state.pid, arguments)
    }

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

    private suspend fun memoryUsage(request: RunscEdgeProto.MemoryUsageRequest) {
        val usage = container(request.containerId).memoryUsage(request.full).payload
        val json = buildJsonObject {
            put("Unknown", usage.unknown)
            put("System", usage.system)
            put("Anonymous", usage.anonymous)
            put("PageCache", usage.pageCache)
            put("Mapped", usage.mapped)
            put("Tmpfs", usage.tmpfs)
            put("Ramdiskfs", usage.ramdiskfs)
            put("Total", usage.total)
        }
        stdout("$json\n")
    }

    private suspend fun features() {
        val features = FEATURES
        val json = buildJsonObject {
            put("ociVersionMin", features.ociVersionMin)
            put("ociVersionMax", features.ociVersionMax)
            put("mountOptions", JsonArray(features.mountOptionsList.map(::JsonPrimitive)))
            putJsonObject("linux") {
                put("namespaces", JsonArray(features.linuxNamespacesList.map(::JsonPrimitive)))
            }
        }
        stdout("$json\n")
    }

    private suspend fun cpuFeatures(request: RunscEdgeProto.CpuFeaturesRequest) {
        val features = container(request.containerId).cpuFeatures().payload
        val values = if (request.bitmask) {
            features.bitmaskList.joinToString(",") {
                "0x${it.toUInt().toString(16).padStart(8, '0')}"
            }
        } else {
            features.namesList.joinToString(",")
        }
        stdout("$values\n")
    }

    private suspend fun syscalls(request: RunscEdgeProto.SyscallsRequest) {
        val table = container(request.containerId)
            .syscallCompatibility(request.os, request.arch).payload
        val text = when (request.format) {
            RunscEdgeProto.SyscallsRequest.Format.TABLE -> {
                val rows = buildList {
                    add(listOf("NUM", "NAME", "SUPPORT", "NOTE"))
                    for (entry in table.entriesList) {
                        add(listOf(entry.number.toString(), entry.name, entry.support, entry.note))
                        entry.urlsList.forEach { add(listOf("", "", "", "See: $it")) }
                    }
                }
                "${table.os}/${table.arch}:\n\n${formatTable(rows)}"
            }

            RunscEdgeProto.SyscallsRequest.Format.CSV -> syscallCsv(table)

            RunscEdgeProto.SyscallsRequest.Format.JSON -> syscallJson(table).toString()

            else -> error("runsc help syscalls: 不支持的格式 ${request.formatValue}")
        }
        stdout("$text\n")
    }

    private fun syscallCsv(table: SyscallCompatibility): String {
        val rows = buildList {
            add(listOf("OS", "Arch", "Num", "Name", "Support", "Note"))
            for (entry in table.entriesList) {
                val note = buildString {
                    append(entry.note)
                    entry.urlsList.forEach { append("\nSee: $it") }
                }
                add(
                    listOf(
                        table.os,
                        table.arch,
                        entry.number.toString(),
                        entry.name,
                        entry.support,
                        note,
                    ),
                )
            }
        }
        return rows.joinToString("\n") { row ->
            row.joinToString(",") { "\"${it.replace("\"", "\"\"")}\"" }
        }
    }

    private fun syscallJson(table: SyscallCompatibility) = buildJsonObject {
        putJsonObject(table.os) {
            putJsonObject(table.arch) {
                putJsonObject("syscalls") {
                    for (entry in table.entriesList) {
                        putJsonObject(entry.number.toString()) {
                            put("name", entry.name)
                            put("support", entry.support)
                            if (entry.note.isNotEmpty()) put("note", entry.note)
                            if (entry.urlsCount > 0) {
                                put("urls", JsonArray(entry.urlsList.map(::JsonPrimitive)))
                            }
                        }
                    }
                }
            }
        }
    }

    private suspend fun events(request: RunscEdgeProto.Events): Int {
        require(request.intervalSeconds > 0) { "runsc events: 非法采集间隔 ${request.intervalSeconds} 秒" }
        session.stopInput()
        val target = container(request.containerId)
        while (true) {
            val sample = statsJson(
                request.containerId,
                target.stats(request.containerId).payload,
            )
            stdout("$sample\n")
            if (request.stats) return 0
            delay(request.intervalSeconds.seconds)
        }
    }

    private fun statsJson(id: String, stats: ContainerStats) = buildJsonObject {
        put("type", "stats")
        put("id", id)
        putJsonObject("data") {
            putJsonObject("cpu") {
                putJsonObject("usage") { put("total", stats.cpuUsageNanos) }
            }
            putJsonObject("memory") {
                putJsonObject("usage") { put("usage", stats.memoryUsageBytes) }
            }
            putJsonObject("pids") { put("current", stats.pidsCurrent) }
            putJsonArray("network_interfaces") {
                for (nic in stats.networkInterfacesList) {
                    addJsonObject {
                        put("Name", nic.name)
                        put("RxBytes", nic.rxBytes)
                        put("RxPackets", nic.rxPackets)
                        put("TxBytes", nic.txBytes)
                        put("TxPackets", nic.txPackets)
                    }
                }
            }
        }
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
        return formatTable(rows)
    }

    private fun formatTable(rows: List<List<String>>): String {
        val widths = rows.first().indices.map { column ->
            maxOf(TABLE_COLUMN_WIDTH, rows.maxOf { it[column].length } + TABLE_COLUMN_PADDING)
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

    private suspend fun stream(open: () -> SharedByteStream): Int {
        session.stopInput()
        session.relayOutput(open())
        return 0
    }

    private suspend fun trace(request: RunscEdgeProto.Trace): Int {
        val target = container(request.containerId)
        session.stopInput()
        when (request.operationCase) {
            RunscEdgeProto.Trace.OperationCase.CREATE -> {
                target.createTrace(Envelope(request.create))
                stdout("Trace session \"${request.create.session.name}\" created.\n")
            }

            RunscEdgeProto.Trace.OperationCase.DELETE_NAME -> {
                target.deleteTrace(request.deleteName)
                stdout("Trace session \"${request.deleteName}\" deleted.\n")
            }

            RunscEdgeProto.Trace.OperationCase.LIST -> {
                val snapshots = target.listTrace().payload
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

            RunscEdgeProto.Trace.OperationCase.METADATA ->
                session.relayOutput(target.traceMetadata())

            RunscEdgeProto.Trace.OperationCase.STREAM -> session.relayOutput(target.streamTrace())

            RunscEdgeProto.Trace.OperationCase.OPERATION_NOT_SET, null -> error("runsc trace: 缺操作")
        }
        return 0
    }

    private suspend fun debug(request: RunscEdgeProto.Debug): Int {
        session.stopInput()
        val target = container(request.containerId)
        if (request.hasLogLevel()) target.setLogLevel(request.logLevel)
        if (request.stacks) session.relayOutput(target.dumpStacks())
        if (request.ps) {
            val list = target.processes(request.containerId).payload.processesList
            stdout(processTable(list) + "\n")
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
        val watch = ExitWatch(id, ISentry.Stub.asInterface(endpoint))
        try {
            stdout(Json.encodeToString(WaitResult(id, watch.await())) + "\n")
            return 0
        } finally {
            withContext(NonCancellable + Dispatchers.IO) { watch.close() }
        }
    }

    /** Owns a new container until foreground completion or successful detached launch. */
    private suspend fun run(
        config: RunscEdgeProto.ContainerConfig,
        detach: Boolean,
        launch: (ISentry, Array<ParcelFileDescriptor?>) -> Unit,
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
                runCatching { created?.let { supervisor.stopWorker(it.worker) } }
            }
        }
    }

    private suspend fun exec(request: RunscEdgeProto.Exec): Int = coroutineScope {
        val target = container(request.containerId)
        val stdio = RunscStdio(session, this)
        var running: IExecSession? = null
        var completed = false
        try {
            val started = stdio.handoff {
                target.exec(request.containerId, Envelope(request.request), it)
            }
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

    @Serializable
    private data class ContainerSummary(val id: String, val status: String, val exitCode: Int)

    companion object {
        private const val TAG = "RunscCommand"
        private const val TABLE_COLUMN_WIDTH = 10
        private const val TABLE_COLUMN_PADDING = 3

        /** Missing stdio: the Sentry supplies pipes that read EOF and discard output. */
        private val DETACHED_STDIO = arrayOfNulls<ParcelFileDescriptor>(3)

        private val SENTRY = SentryRole.Factory().key
        private val PLATFORMS = listOf("systrap")
        private val FEATURES: Features = Features.newBuilder()
            .setOciVersionMin("1.0.0")
            .setOciVersionMax("1.0.2")
            .addAllMountOptions(listOf("ro", "rw"))
            .addAllLinuxNamespaces(listOf("ipc", "mount", "network", "pid", "uts"))
            .build()

        private fun statusName(state: Int): String = when (state) {
            SentryState.STATE_CREATING -> "creating"
            SentryState.STATE_CREATED -> "created"
            SentryState.STATE_RUNNING -> "running"
            SentryState.STATE_PAUSED -> "paused"
            SentryState.STATE_STOPPED -> "stopped"
            else -> error("runsc: 未知容器状态 $state")
        }
    }
}
