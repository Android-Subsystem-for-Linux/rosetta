package com.github.asl.devtools

import android.os.DeadObjectException
import android.util.Log
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryControlBinder
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.process.Supervisor
import com.github.asl.proto.hosted.ContainerStats
import com.github.asl.proto.hosted.CpuFeatures
import com.github.asl.proto.hosted.MemoryUsage
import com.github.asl.proto.hosted.ProcessList
import com.github.asl.proto.hosted.SyscallCompatibility
import com.github.asl.proto.hosted.TraceSessionList
import com.google.protobuf.ByteString
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/** Handles read-only inspection, events, trace, and debug commands for [DevToolsCommand]. */
internal class DevToolsInspect(
    private val supervisor: Supervisor,
    private val session: DevToolsSession,
    private val container: suspend (String) -> SentryControl,
) {
    /**
     * A container's state. A Sentry whose process is gone reports its last exit code, or the
     * exit status of its kill; its bundle comes from its birth arguments.
     */
    private class Summary(
        val id: String,
        val state: Int,
        val exitCode: Int,
        val pid: Int?,
        val arguments: SentryArguments,
    ) {
        fun json() = ContainerSummary(id, DevToolsCommand.statusName(state), exitCode)
    }

    @Serializable
    private data class ContainerSummary(val id: String, val status: String, val exitCode: Int)

    suspend fun processes(request: Ps) {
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

    suspend fun listContainers(request: ListContainers) {
        val ids = supervisor.listEmployees()
            .filter { it.type == DevToolsCommand.SENTRY && it.parent == null }
            .mapNotNull { it.name }
        val containers = coroutineScope {
            ids.map { id ->
                async {
                    runCatching { summaryOrNull(id) }.getOrElse { error ->
                        if (error is CancellationException) throw error
                        Log.w(DevToolsCommand.TAG, "Skipping container $id during list", error)
                        null
                    }
                }
            }.awaitAll().filterNotNull()
        }
        val text = when (request.format) {
            ListContainers.Format.TEXT -> containers.joinToString("") {
                "${it.id} ${DevToolsCommand.statusName(it.state)} ${it.exitCode}\n"
            }

            ListContainers.Format.JSON ->
                Json.encodeToString(containers.map(Summary::json)) + "\n"

            ListContainers.Format.IDS ->
                containers.joinToString("") { "${it.id}\n" }

            else -> error("runsc list: 不支持的格式 ${request.formatValue}")
        }
        if (text.isNotEmpty()) stdout(text)
    }

    private suspend fun summaryOrNull(id: String): Summary? {
        val employee = supervisor.find(id) ?: return null
        val arguments = employee.launch.arguments as SentryArguments
        val endpoint = employee.endpoint ?: return Summary(
            id,
            SentryState.STATE_STOPPED,
            employee.info.exitCode ?: EmployeeInfo.KILLED_EXIT_CODE,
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
                refreshed.info.exitCode ?: EmployeeInfo.KILLED_EXIT_CODE,
                null,
                arguments,
            )
        }
    }

    private suspend fun summary(id: String): Summary =
        checkNotNull(summaryOrNull(id)) { "容器不存在: $id" }

    suspend fun state(id: String) {
        val summary = summary(id)
        val bundle = summary.arguments.bundlePath
        val text = if (bundle == null) {
            Json.encodeToString(summary.json())
        } else {
            val paused = summary.state == SentryState.STATE_PAUSED
            val annotations = Json.parseToJsonElement(summary.arguments.specJson)
                .jsonObject["annotations"]?.jsonObject.orEmpty()
            buildJsonObject {
                put("ociVersion", DevToolsCommand.FEATURES.ociVersionMax)
                put("id", id)
                put("status", if (paused) "running" else DevToolsCommand.statusName(summary.state))
                put("bundle", bundle)
                summary.pid?.let { put("pid", it) }
                if (paused) put("paused", true)
                if (annotations.isNotEmpty()) put("annotations", JsonObject(annotations))
                put("exitCode", summary.exitCode)
            }.toString()
        }
        stdout("$text\n")
    }

    suspend fun memoryUsage(request: MemoryUsageRequest) {
        val usage = MemoryUsage.parseFrom(
            container(request.containerId).memoryUsage(request.full),
        )
        stdout("${RunscFormatter.memoryUsageJson(usage)}\n")
    }

    suspend fun cpuFeatures(request: CpuFeaturesRequest) {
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

    suspend fun syscalls(request: SyscallsRequest) {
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

    suspend fun events(request: Events): Int {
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

    suspend fun trace(request: Trace): Int {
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

    suspend fun debug(request: Debug): Int {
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

    private suspend fun stdout(text: String) {
        session.output.send(
            UpFrame.newBuilder().setStdout(ByteString.copyFromUtf8(text)).build(),
        )
    }
}
