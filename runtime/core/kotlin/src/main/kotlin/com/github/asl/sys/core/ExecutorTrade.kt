package com.github.asl.sys.core

import android.os.IBinder
import com.github.asl.foundation.sys.LibBinderNdk
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.sys.core.shim.createExecutorBinder
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CoroutineScope

class ExecutorTrade(arguments: ExecutorArguments, environment: EmployeeEnvironment) :
    Trade<ExecutorArguments, IBinder>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<ExecutorArguments, IBinder> {
        override val key = TradeKey("executor")
        override val argumentsType = ExecutorArguments::class.java
        override val argumentsSerializer = ExecutorArguments.serializer()

        override fun create(arguments: ExecutorArguments, environment: EmployeeEnvironment) =
            ExecutorTrade(arguments, environment)

        override fun asClient(binder: IBinder): IBinder = binder

        override fun asBinder(endpoint: IBinder, scope: CoroutineScope): IBinder = endpoint
    }

    override suspend fun close() {
        // EmployeeService terminates this fixed-trade process immediately after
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

    private companion object {
        /** The shim persistent translation cache; the platform empties code_cache on app updates. */
        const val CODE_CACHE = "shim"
    }
}
