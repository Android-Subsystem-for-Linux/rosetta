package com.github.rosetta.processes

import android.os.Binder
import android.os.ParcelFileDescriptor
import com.github.rosetta.processes.parcel.ExecutorBinding
import com.github.rosetta.processes.parcel.ExecutorBootstrap
import com.github.rosetta.processes.parcel.GoferBinding

/** Container-scoped creation; all component choices stay in Kotlin. */
class SentryHostStub(private val session: SupervisorCoordinator.SentryHost) : ISentryHost.Stub() {
    private fun <T> fromBinder(action: suspend () -> T): T {
        val uid = Binder.getCallingUid()
        val pid = Binder.getCallingPid()
        return kotlinx.coroutines.runBlocking(kotlinx.coroutines.Dispatchers.IO) {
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
