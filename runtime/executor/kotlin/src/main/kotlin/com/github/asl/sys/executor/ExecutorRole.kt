package com.github.asl.sys.executor

import android.os.IBinder
import com.github.asl.foundation.os.LibBinderNdk
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.RoleKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Role
import com.github.asl.process.RoleFactory
import com.github.asl.sys.executor.bindings.createExecutorBinder
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CoroutineScope

class ExecutorRole(arguments: ExecutorArguments, environment: EmployeeEnvironment) :
    Role<ExecutorArguments, IBinder>(arguments, environment) {
    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<ExecutorArguments, IBinder> {
        override val key = KEY
        override val argumentsType = ExecutorArguments::class.java
        override val argumentsSerializer = ExecutorArguments.serializer()

        override fun create(arguments: ExecutorArguments, environment: EmployeeEnvironment) =
            ExecutorRole(arguments, environment)

        override fun asBinder(endpoint: IBinder, scope: CoroutineScope): IBinder = endpoint
    }

    override suspend fun close() {
        // EmployeeService terminates this fixed-role process immediately after
        // close returns. No guest I/O or authoritative state needs a Rust join.
    }

    override val endpoint: IBinder = run {
        val nativeBinder = createExecutorBinder(
            arguments.nativeThreads.toUInt(),
            context.applicationInfo.uid.toUInt(),
            File(context.codeCacheDir, CODE_CACHE).path,
        )
        check(nativeBinder != 0UL) { "createExecutorBinder returned null AIBinder" }
        LibBinderNdk.toJavaBinder(nativeBinder)
    }

    companion object {
        val KEY = RoleKey("executor")

        /** The shim persistent translation cache; the platform empties code_cache on app updates. */
        private const val CODE_CACHE = "shim"
    }
}
