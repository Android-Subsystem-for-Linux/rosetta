package com.github.rosetta.core

import android.os.ParcelFileDescriptor
import com.github.rosetta.core.parcel.AssetFileResult
import com.github.rosetta.core.parcel.ExecutorBinding
import com.github.rosetta.core.parcel.ParcelProtobufMessage
import com.github.rosetta.proto.hosted.ExecutorBootstrap
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.runBlocking

/** Container-scoped creation; all component choices stay in Kotlin. */
class SentryHostStub(
    private val session: SupervisorCoordinator.SentryHost,
    private val scope: CoroutineScope,
) : ISentryHost.Stub() {
    private fun <T> fromBinder(action: suspend () -> T): T {
        val uid = getCallingUid()
        val pid = getCallingPid()
        return runBlocking(scope.coroutineContext) {
            check(session.authorizeCaller(uid, pid))
            action()
        }
    }

    override fun openAssetProxy(name: String): AssetFileResult = fromBinder {
        session.openAssetProxy(name)
    }

    override fun spawnAddressSpace(
        resources: ParcelProtobufMessage<ExecutorBootstrap>,
        memoryFile: ParcelFileDescriptor,
        control: ParcelFileDescriptor,
        kill: ParcelFileDescriptor,
    ): ExecutorBinding = memoryFile.use { memory ->
        control.use { socket ->
            kill.use { termination ->
                fromBinder { session.spawnExecutor(resources, memory, socket, termination) }
            }
        }
    }
    override fun containerExited(code: Int) = fromBinder { session.containerExited(code) }
}
