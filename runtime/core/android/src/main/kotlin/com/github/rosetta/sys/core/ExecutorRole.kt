package com.github.rosetta.sys.core

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.proto.hosted.ExecutorBootstrap
import com.github.rosetta.proto.hosted.ExecutorReady
import com.github.rosetta.sys.core.parcel.Envelope
import com.github.rosetta.sys.core.shim.Executor
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.RoleKey
import com.google.auto.service.AutoService
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

class ExecutorRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<ExecutorRole.Arguments, IExecutor>(arguments, environment) {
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
    class Factory : RoleFactory<Arguments, IExecutor> {
        override val key = RoleKey("executor")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()

        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            ExecutorRole(arguments, environment)

        override fun asInterface(binder: IBinder): IExecutor = IExecutor.Stub.asInterface(binder)
    }

    private val initialized = AtomicBoolean(false)
    private val closing = AtomicBoolean(false)

    @Volatile
    private var executor: Executor? = null

    override suspend fun close() {
        closing.set(true)
        // WorkerService terminates this fixed-role process immediately after
        // close returns. No guest I/O or authoritative state needs a Rust join.
    }

    override val endpoint: IExecutor = object : IExecutor.Stub() {
        override fun attach(
            config: Envelope<ExecutorBootstrap>,
            memoryFile: ParcelFileDescriptor,
            control: ParcelFileDescriptor,
            kill: ParcelFileDescriptor,
            reply: AsyncReply<Envelope<ExecutorReady>>,
        ) = asyncBinder(
            reply,
            onRejected = {
                runCatching { memoryFile.close() }.onFailure {}
                runCatching { control.close() }.onFailure {}
                runCatching { kill.close() }.onFailure {}
            },
        ) {
            memoryFile.use { memory ->
                control.use { socket ->
                    kill.use { termination ->
                        check(initialized.compareAndSet(false, true)) {
                            "Executor already attached"
                        }
                        check(!closing.get()) { "Executor is stopping" }
                        check(
                            config.parse(ExecutorBootstrap.parser()).maximumThreads ==
                                arguments.nativeThreads + 1,
                        )
                        val native = Executor(
                            config.bytes,
                            listOf(
                                memory.detachFd(),
                                socket.detachFd(),
                                termination.detachFd(),
                            ),
                            context.applicationInfo.uid.toUInt(),
                            File(context.codeCacheDir, CODE_CACHE).path,
                        )
                        check(!closing.get()) { "Executor stopped during attach" }
                        executor = native
                        Envelope.raw(native.ready())
                    }
                }
            }
        }

        override fun createThread(sysmsgId: Long, interrupt: ParcelFileDescriptor): Int =
            interrupt.use { receiver ->
                syncBinder {
                    require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
                    val native = checkNotNull(executor) { "Executor has not been attached" }
                    native.createThread(sysmsgId.toUInt(), receiver.detachFd())
                }
            }

        override fun startThread(sysmsgId: Long) = syncBinder {
            require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
            val native = checkNotNull(executor) { "Executor has not been attached" }
            native.startThread(sysmsgId.toUInt())
        }
    }

    private companion object {
        /** The shim persistent translation cache; the platform empties code_cache on app updates. */
        const val CODE_CACHE = "shim"
    }
}
