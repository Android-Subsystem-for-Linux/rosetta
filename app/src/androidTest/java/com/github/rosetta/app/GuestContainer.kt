package com.github.rosetta.app

import com.github.rosetta.sys.core.ISentry
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRequest

/** A container through the public AIDL, as runsc creates one: a named top-level Sentry. */
internal class GuestContainer private constructor(
    private val supervisor: ISupervisor,
    val id: String,
    val worker: WorkerId,
    private val sentry: ISentry,
) : ISentry by sentry {
    fun delete() = supervisor.stopWorker(worker)

    companion object {
        fun create(supervisor: ISupervisor, id: String, specJson: String): GuestContainer {
            val arguments = SentryRole.Arguments(id, specJson)
            val spawned = supervisor.spawn(WorkerRequest(SentryRole.Factory().key, arguments, id))
            var initialized = false
            try {
                val sentry = ISentry.Stub.asInterface(spawned.endpoint)
                sentry.initialize()
                initialized = true
                return GuestContainer(supervisor, id, spawned.id, sentry)
            } finally {
                if (!initialized) runCatching { supervisor.stopWorker(spawned.id) }.onFailure {}
            }
        }

        /** The names of the runsc-style containers, live or dead. */
        fun names(supervisor: ISupervisor): List<String> = supervisor.listWorkers()
            .filter { it.role == SentryRole.Factory().key && it.parent == null }
            .mapNotNull { it.name }
    }
}
