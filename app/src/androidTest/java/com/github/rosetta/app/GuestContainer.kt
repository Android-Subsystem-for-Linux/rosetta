package com.github.rosetta.app

import com.github.rosetta.sys.core.ISentry
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRequest
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/** A container through the public AIDL, as runsc creates one: a named top-level Sentry. */
internal class GuestContainer private constructor(
    private val supervisor: ISupervisor,
    val id: String,
    val worker: WorkerId,
    private val sentry: ISentry,
) : ISentry by sentry {
    suspend fun delete() = AsyncReply.awaitUnit(supervisor) { stopWorker(worker, it) }

    companion object {
        suspend fun create(supervisor: ISupervisor, id: String, specJson: String): GuestContainer {
            val arguments = SentryRole.Arguments(id, specJson)
            val spawned = AsyncReply.await(supervisor) {
                spawn(WorkerRequest(SentryRole.Factory().key, arguments, id), it)
            }
            var initialized = false
            try {
                val sentry = ISentry.Stub.asInterface(spawned.endpoint)
                AsyncReply.await(sentry) { initialize(it) }
                initialized = true
                return GuestContainer(supervisor, id, spawned.id, sentry)
            } finally {
                if (!initialized) {
                    withContext(NonCancellable) {
                        runCatching {
                            AsyncReply.await(supervisor) { stopWorker(spawned.id, it) }
                        }.onFailure {}
                    }
                }
            }
        }

        /** The names of the runsc-style containers, live or dead. */
        suspend fun names(supervisor: ISupervisor): List<String> =
            AsyncReply.await(supervisor) { listWorkers(it) }.items
                .filter { it.role == SentryRole.Factory().key && it.parent == null }
                .mapNotNull { it.name }
    }
}
