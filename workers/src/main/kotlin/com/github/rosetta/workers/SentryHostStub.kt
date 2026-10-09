package com.github.rosetta.workers

import android.os.Binder
import android.os.ParcelFileDescriptor
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorBootstrap
import com.github.rosetta.workers.parcel.GoferBinding
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking

/** Container-scoped creation; all component choices stay in Kotlin. */
class SentryHostStub(
    private val session: SupervisorCoordinator.SentryHost,
    private val dispatcher: CoroutineDispatcher = Dispatchers.IO,
) : ISentryHost.Stub() {
    private fun <T> fromBinder(action: suspend () -> T): T {
        val uid = Binder.getCallingUid()
        val pid = Binder.getCallingPid()
        return runBlocking(dispatcher) {
            check(session.authorizeCaller(uid, pid))
            action()
        }
    }

    override fun spawnAddressSpace(
        resources: ExecutorBootstrap,
        memoryFile: ParcelFileDescriptor,
        control: ParcelFileDescriptor,
    ): ExecutorBinding = memoryFile.use { memory ->
        control.use { socket -> fromBinder { session.spawnExecutor(resources, memory, socket) } }
    }
    override fun spawnGofer(): GoferBinding = fromBinder { session.spawnGofer() }
    override fun containerExited(code: Int) = fromBinder { session.containerExited(code) }
}
