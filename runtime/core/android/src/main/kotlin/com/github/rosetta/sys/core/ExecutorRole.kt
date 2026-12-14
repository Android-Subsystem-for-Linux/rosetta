package com.github.rosetta.sys.core

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.sys.core.shim.createExecutorBinder
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.RoleKey
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

class ExecutorRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<ExecutorRole.Arguments, IBinder>(arguments, environment) {
    @Parcelize
    @Serializable
    data class Arguments(val nativeThreads: Int) : Parcelable {
        init {
            require(nativeThreads in 1..MAX_NATIVE_THREADS)
        }

        companion object {
            private const val MAX_NATIVE_THREADS = 128
        }
    }

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, IBinder> {
        override val key = RoleKey("executor")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()

        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            ExecutorRole(arguments, environment)

        override fun asClient(binder: IBinder): IBinder = binder

        override fun asBinder(endpoint: IBinder, scope: CoroutineScope): IBinder = endpoint
    }

    override suspend fun close() {
        // WorkerService terminates this fixed-role process immediately after
        // close returns. No guest I/O or authoritative state needs a Rust join.
    }

    override val endpoint: IBinder = run {
        val nativeBinder = createExecutorBinder(
            (arguments.nativeThreads + 1).toUInt(),
            context.applicationInfo.uid.toUInt(),
            File(context.codeCacheDir, CODE_CACHE).path,
        )
        check(nativeBinder != 0UL) { "createExecutorBinder returned null AIBinder" }
        NdkBinderInterop.toJavaBinder(nativeBinder)
    }

    private companion object {
        /** The shim persistent translation cache; the platform empties code_cache on app updates. */
        const val CODE_CACHE = "shim"
    }
}
