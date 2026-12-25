package com.github.asl.sys.executor

import android.os.IBinder
import com.github.asl.foundation.os.LibBinderNdk
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.EmployeeService
import com.github.asl.sys.executor.bindings.createExecutorBinder
import com.google.auto.service.AutoService
import java.io.File

class ExecutorService : EmployeeService<ExecutorArguments>() {
    @AutoService(EmployeeFactory::class)
    class Factory :
        EmployeeFactory<ExecutorArguments>(
            type = TYPE,
            argumentsType = ExecutorArguments::class.java,
            argumentsSerializer = ExecutorArguments.serializer(),
            serviceFactory = ::ExecutorService,
        )

    override fun createEndpointBinder(): IBinder {
        val nativeBinder = createExecutorBinder(
            arguments.nativeThreads.toUInt(),
            applicationInfo.uid.toUInt(),
            File(codeCacheDir, CODE_CACHE).path,
        )
        check(nativeBinder != 0UL) { "createExecutorBinder returned null AIBinder" }
        return LibBinderNdk.toJavaBinder(nativeBinder)
    }

    override suspend fun onClose() {
        // EmployeeService terminates this fixed-type process immediately after
        // onClose returns. No guest I/O or authoritative state needs a Rust join.
    }

    companion object {
        val TYPE = EmployeeType("executor")

        /** The shim persistent translation cache; the platform empties code_cache on app updates. */
        private const val CODE_CACHE = "shim"
    }
}
