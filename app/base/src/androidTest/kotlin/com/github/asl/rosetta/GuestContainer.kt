package com.github.asl.rosetta

import android.os.ParcelFileDescriptor
import com.github.asl.container.ExecSessionControl
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryControlBinder
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.process.EmployeeTree
import com.github.asl.process.Supervisor
import com.github.asl.sys.sentry.SentryService
import kotlin.time.Duration
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/** A container through public Binder RPC, as runsc creates one: a named top-level Sentry. */
internal class GuestContainer private constructor(
    val id: String,
    val employee: EmployeeId,
    private val sentry: SentryControl,
    private val stopAction: suspend () -> Unit,
) : SentryControl by sentry {
    suspend fun delete() = stopAction()

    suspend fun startWithDevNull() {
        TestFixtures.openDevNull().use { fd -> start(arrayOf(fd, fd, fd)) }
    }

    suspend fun execWithDevNull(vararg argv: String): ExecSessionControl =
        TestFixtures.openDevNull().use { fd ->
            exec(id, TestFixtures.execRequest(*argv).toByteArray(), arrayOf(fd, fd, fd))
        }

    suspend fun execAndWait(
        vararg argv: String,
        timeout: Duration = TestFixtures.DEFAULT_TIMEOUT,
    ): Int = TestFixtures.awaitExit(execWithDevNull(*argv), timeout)

    suspend fun holdCatExec(): Pair<ExecSessionControl, ParcelFileDescriptor> {
        val pipe = ParcelFileDescriptor.createPipe()
        try {
            val session = pipe[0].use { input ->
                TestFixtures.openDevNull().use { output ->
                    exec(
                        id,
                        TestFixtures.execRequest("/bin/busybox", "cat").toByteArray(),
                        arrayOf(input, output, output),
                    )
                }
            }
            return session to pipe[1]
        } catch (failure: Exception) {
            pipe.forEach { runCatching { it.close() }.onFailure {} }
            throw failure
        }
    }

    companion object {
        private val SENTRY_TYPE = SentryService.TYPE

        suspend fun create(supervisor: Supervisor, id: String, specJson: String): GuestContainer =
            create(
                id = id,
                spawn = {
                    supervisor.spawn(
                        EmployeeRequest(SENTRY_TYPE, SentryArguments(id, specJson), id),
                    )
                },
                stop = supervisor::stopEmployee,
            )

        suspend fun create(tree: EmployeeTree, id: String, specJson: String): GuestContainer =
            create(
                id = id,
                spawn = {
                    tree.spawn(
                        EmployeeRequest(SENTRY_TYPE, SentryArguments(id, specJson), id),
                        null,
                    )
                },
                stop = tree::stop,
            )

        suspend fun createUninitialized(
            supervisor: Supervisor,
            id: String,
            specJson: String,
        ): GuestContainer {
            val spawned = supervisor.spawn(
                EmployeeRequest(SENTRY_TYPE, SentryArguments(id, specJson), id),
            )
            return GuestContainer(
                id = id,
                employee = spawned.id,
                sentry = SentryControlBinder.asClient(spawned.endpoint),
                stopAction = { supervisor.stopEmployee(spawned.id) },
            )
        }

        private suspend fun create(
            id: String,
            spawn: suspend () -> SpawnedEmployee,
            stop: suspend (EmployeeId) -> Unit,
        ): GuestContainer {
            val spawned = spawn()
            var initialized = false
            try {
                val sentry = SentryControlBinder.asClient(spawned.endpoint)
                sentry.initialize()
                initialized = true
                return GuestContainer(id, spawned.id, sentry) { stop(spawned.id) }
            } finally {
                if (!initialized) {
                    withContext(NonCancellable) {
                        runCatching { stop(spawned.id) }.onFailure {}
                    }
                }
            }
        }

        /** The names of the runsc-style containers, live or dead. */
        suspend fun names(supervisor: Supervisor): List<String> = supervisor.listEmployees()
            .filter { it.type == SENTRY_TYPE && it.parent == null }
            .mapNotNull { it.name }
    }
}
