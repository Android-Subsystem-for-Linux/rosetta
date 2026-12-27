package com.github.asl.devtools

import android.os.DeadObjectException
import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.container.ExecSessionControl
import com.github.asl.container.ExecSessionWatcher
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryControlBinder
import com.github.asl.container.SentryListener
import com.github.asl.container.SentryListenerBinder
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.process.Supervisor
import com.google.protobuf.ByteString
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** Handles container create, run, exec, wait, and lifecycle cleanup for [DevToolsCommand]. */
internal class DevToolsLifecycle(
    private val supervisor: Supervisor,
    private val session: DevToolsSession,
    private val named: suspend (String) -> NamedEmployee,
    private val container: suspend (String) -> SentryControl,
) {
    private class Created(val employee: EmployeeId, val sentry: SentryControl)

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
        private var death: DeathHandle? = null

        init {
            try {
                death = BinderRpc.binderOf(sentry).linkDeathHandle { died.complete(Unit) }
                sentry.addListener(listener)
            } catch (_: DeadObjectException) {
                death?.close()
                death = null
                died.complete(Unit)
            } catch (error: Throwable) {
                death?.close()
                death = null
                throw error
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
                    Log.w(DevToolsCommand.TAG, "Reading the exit code of $id failed", error)
                    null
                }
                recorded ?: EmployeeInfo.KILLED_EXIT_CODE
            }
        }

        override fun close() {
            death?.close()
            // The run owner may already have deleted the container after exit.
            runCatching { sentry.removeListener(listener) }.onFailure {}
        }
    }

    suspend fun create(config: ContainerConfig) {
        createInternal(config)
    }

    private suspend fun createInternal(config: ContainerConfig): Created {
        val arguments = SentryArguments(
            config.containerId,
            config.specJson,
            bundlePath = if (config.hasBundlePath()) config.bundlePath else null,
        )
        val spawned = supervisor.spawn(
            EmployeeRequest(DevToolsCommand.SENTRY, arguments, config.containerId),
        )
        var initialized = false
        try {
            val sentry = SentryControlBinder.asClient(spawned.endpoint)
            sentry.initialize()
            initialized = true
            return Created(spawned.id, sentry)
        } finally {
            if (!initialized) withContext(NonCancellable) { stopBestEffort(spawned.id) }
        }
    }

    private suspend fun runDetached(
        config: ContainerConfig,
        launch: suspend (SentryControl, Array<ParcelFileDescriptor?>) -> Unit,
    ): Int {
        session.stopInput()
        val created = createInternal(config)
        var started = false
        try {
            launch(created.sentry, DevToolsCommand.DETACHED_STDIO)
            started = true
            return 0
        } finally {
            if (!started) withContext(NonCancellable) { stopBestEffort(created.employee) }
        }
    }

    private suspend fun stopBestEffort(id: EmployeeId) = withContext(NonCancellable) {
        runCatching { supervisor.stopEmployee(id) }.onFailure {}
    }

    suspend fun waitForContainer(id: String): Int {
        session.stopInput()
        val employee = named(id)
        val endpoint = employee.endpoint
        if (endpoint == null) {
            val code = employee.info.exitCode ?: EmployeeInfo.KILLED_EXIT_CODE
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
    suspend fun run(
        config: ContainerConfig,
        detach: Boolean,
        launch: suspend (SentryControl, Array<ParcelFileDescriptor?>) -> Unit,
    ): Int = coroutineScope {
        if (detach) return@coroutineScope runDetached(config, launch)
        val stdio = RunscStdio(session, this)
        var created: Created? = null
        var watch: ExitWatch? = null
        try {
            val value = createInternal(config)
            created = value
            stdio.handoff { launch(value.sentry, it) }
            ExitWatch(config.containerId, value.sentry).also { watch = it }.await()
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                stdio.finish()
                watch?.close()
                created?.let { stopBestEffort(it.employee) }
            }
        }
    }

    suspend fun exec(request: Exec): Int = coroutineScope {
        val target = container(request.containerId)
        val stdio = RunscStdio(session, this)
        var running: ExecSessionControl? = null
        var death: DeathHandle? = null
        var completed = false
        try {
            val started = stdio.handoff { fds ->
                target.exec(request.containerId, request.request.toByteArray(), fds)
            }
            running = started
            val exit = CompletableDeferred<Int>()
            death = ExecSessionWatcher.watch(started, exit::complete)
            exit.await().also { completed = true }
        } finally {
            withContext(NonCancellable + Dispatchers.IO) {
                death?.close()
                if (!completed) runCatching { running?.signal(OsConstants.SIGKILL) }.onFailure {}
                stdio.finish()
            }
        }
    }

    private suspend fun stdout(text: String) {
        session.output.send(
            UpFrame.newBuilder().setStdout(ByteString.copyFromUtf8(text)).build(),
        )
    }

    @Serializable
    private data class WaitResult(val id: String, val exitStatus: Int)
}
