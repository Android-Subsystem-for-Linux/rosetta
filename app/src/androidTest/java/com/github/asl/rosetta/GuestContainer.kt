package com.github.asl.rosetta

import com.github.asl.sys.core.SentryControl
import com.github.asl.sys.core.SentryControlBinder
import com.github.asl.sys.core.SentryRole
import com.github.asl.worker.Supervisor
import com.github.asl.worker.parcel.WorkerId
import com.github.asl.worker.parcel.WorkerRequest
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/** A container through public Binder RPC, as runsc creates one: a named top-level Sentry. */
internal class GuestContainer private constructor(
    private val supervisor: Supervisor,
    val id: String,
    val worker: WorkerId,
    private val sentry: SentryControl,
) : SentryControl by sentry {
    suspend fun delete() = supervisor.stopWorker(worker)

    companion object {
        suspend fun create(supervisor: Supervisor, id: String, specJson: String): GuestContainer {
            val arguments = SentryRole.Arguments(id, specJson)
            val spawned = supervisor.spawn(
                WorkerRequest(SentryRole.Factory().key, arguments, id),
            )
            var initialized = false
            try {
                val sentry = SentryControlBinder.asClient(spawned.endpoint)
                sentry.initialize()
                initialized = true
                return GuestContainer(supervisor, id, spawned.id, sentry)
            } finally {
                if (!initialized) {
                    withContext(NonCancellable) {
                        runCatching {
                            supervisor.stopWorker(spawned.id)
                        }.onFailure {}
                    }
                }
            }
        }

        /** The names of the runsc-style containers, live or dead. */
        suspend fun names(supervisor: Supervisor): List<String> = supervisor.listWorkers()
            .filter { it.role == SentryRole.Factory().key && it.parent == null }
            .mapNotNull { it.name }
    }
}
