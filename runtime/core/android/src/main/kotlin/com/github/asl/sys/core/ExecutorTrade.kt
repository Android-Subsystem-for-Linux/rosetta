package com.github.asl.sys.core

import android.os.IBinder
import android.os.Parcelable
import com.github.asl.compat.jna.LibBinderNdk
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.parcel.TradeKey
import com.github.asl.sys.core.shim.createExecutorBinder
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

class ExecutorTrade(arguments: Arguments, environment: EmployeeEnvironment) :
    Trade<ExecutorTrade.Arguments, IBinder>(arguments, environment) {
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

    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<Arguments, IBinder> {
        override val key = TradeKey("executor")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()

        override fun create(arguments: Arguments, environment: EmployeeEnvironment) =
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
