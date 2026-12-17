package com.github.asl.rosetta

import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.process.Boss
import com.github.asl.sys.core.SentryControl
import com.github.asl.sys.core.SentryControlBinder
import com.github.asl.sys.core.SentryTrade
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/** A container through public Binder RPC, as runsc creates one: a named top-level Sentry. */
internal class GuestContainer private constructor(
    private val boss: Boss,
    val id: String,
    val employee: EmployeeId,
    private val sentry: SentryControl,
) : SentryControl by sentry {
    suspend fun delete() = boss.stopEmployee(employee)

    companion object {
        suspend fun create(boss: Boss, id: String, specJson: String): GuestContainer {
            val arguments = SentryArguments(id, specJson)
            val spawned = boss.spawn(
                EmployeeRequest(SentryTrade.Factory().key, arguments, id),
            )
            var initialized = false
            try {
                val sentry = SentryControlBinder.asClient(spawned.endpoint)
                sentry.initialize()
                initialized = true
                return GuestContainer(boss, id, spawned.id, sentry)
            } finally {
                if (!initialized) {
                    withContext(NonCancellable) {
                        runCatching {
                            boss.stopEmployee(spawned.id)
                        }.onFailure {}
                    }
                }
            }
        }

        /** The names of the runsc-style containers, live or dead. */
        suspend fun names(boss: Boss): List<String> = boss.listEmployees()
            .filter { it.trade == SentryTrade.Factory().key && it.parent == null }
            .mapNotNull { it.name }
    }
}
