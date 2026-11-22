package com.github.rosetta.core

import android.os.ParcelFileDescriptor
import com.github.rosetta.core.parcel.ParcelProtobufMessage
import com.github.rosetta.core.parcel.SharedByteStream
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.CpuFeatures
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.NetworkInterface
import com.github.rosetta.proto.hosted.ProcessList
import com.github.rosetta.proto.hosted.ProfileRequest
import com.github.rosetta.proto.hosted.Route
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.github.rosetta.proto.hosted.TraceCreateRequest
import com.github.rosetta.proto.hosted.TraceSessionList

/** Direct Sentry operations do not change the Supervisor's lifecycle records. */
internal abstract class SentryContainer : IContainer.Stub() {
    protected abstract fun <Result> callSentry(action: (ISentry) -> Result): Result

    override fun processes(): ParcelProtobufMessage<ProcessList> = callSentry { it.processes() }

    override fun memoryUsage(full: Boolean): ParcelProtobufMessage<MemoryUsage> =
        callSentry { it.memoryUsage(full) }

    override fun stats(): ParcelProtobufMessage<ContainerStats> = callSentry { it.stats() }

    override fun readCgroupControl(controller: String, groupPath: String, name: String): String =
        callSentry { it.readCgroupControl(controller, groupPath, name) }

    override fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ) = callSentry { it.writeCgroupControl(controller, groupPath, name, value) }

    override fun updatePidsLimit(limit: Long) = callSentry { it.updatePidsLimit(limit) }

    override fun readFile(path: String, offset: Long, size: Long): SharedByteStream =
        callSentry { it.readFile(path, offset, size) }

    override fun dumpStacks(): SharedByteStream = callSentry { it.dumpStacks() }

    override fun profile(request: ParcelProtobufMessage<ProfileRequest>): SharedByteStream =
        callSentry { it.profile(request) }

    override fun metricMetadata(): SharedByteStream = callSentry { it.metricMetadata() }

    override fun exportMetrics(prefix: String, filter: String): SharedByteStream =
        callSentry { it.exportMetrics(prefix, filter) }

    override fun createTrace(request: ParcelProtobufMessage<TraceCreateRequest>) =
        callSentry { it.createTrace(request) }

    override fun deleteTrace(name: String) = callSentry { it.deleteTrace(name) }

    override fun listTrace(): ParcelProtobufMessage<TraceSessionList> =
        callSentry { it.listTrace() }

    override fun traceMetadata(): SharedByteStream = callSentry { it.traceMetadata() }

    override fun streamTrace(): SharedByteStream = callSentry { it.streamTrace() }

    override fun cpuFeatures(): ParcelProtobufMessage<CpuFeatures> = callSentry { it.cpuFeatures() }

    override fun syscallCompatibility(
        os: String,
        arch: String,
    ): ParcelProtobufMessage<SyscallCompatibility> =
        callSentry { it.syscallCompatibility(os, arch) }

    override fun setLogLevel(level: Int) = callSentry { it.setLogLevel(level) }

    override fun connectLoopbackTcp(port: Int): ParcelFileDescriptor =
        callSentry { it.connectLoopbackTcp(port) }

    // Binder hands the Sentry its own copy of the link.
    override fun addNetworkInterface(
        link: ParcelFileDescriptor,
        config: ParcelProtobufMessage<NetworkInterface>,
    ) = link.use { callSentry { it.addNetworkInterface(link, config) } }

    override fun removeNetworkInterface(name: String) =
        callSentry { it.removeNetworkInterface(name) }

    override fun addRoute(route: ParcelProtobufMessage<Route>) = callSentry { it.addRoute(route) }

    override fun removeRoute(route: ParcelProtobufMessage<Route>) =
        callSentry { it.removeRoute(route) }
}
