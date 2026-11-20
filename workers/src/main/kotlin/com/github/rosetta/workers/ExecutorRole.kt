package com.github.rosetta.workers

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.proto.hosted.ExecutorBootstrap
import com.github.rosetta.proto.hosted.ExecutorReady
import com.github.rosetta.shim.Executor
import com.github.rosetta.workers.parcel.ParcelProtobufMessage
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.WorkerId
import com.google.auto.service.AutoService
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

class ExecutorRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<ExecutorRole.Arguments, IExecutor>(arguments, environment) {
    @Parcelize
    @Serializable
    data class Arguments(val ownerSentryId: WorkerId, val nativeThreads: Int) : Parcelable {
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
    private val ready = CompletableDeferred<Executor>()

    override suspend fun close() {
        closing.set(true)
        // WorkerService terminates this fixed-role process immediately after
        // close returns. No guest I/O or authoritative state needs a Rust join.
    }

    override val endpoint: IExecutor = object : IExecutor.Stub() {
        override fun attach(
            config: ParcelProtobufMessage<ExecutorBootstrap>,
            memoryFile: ParcelFileDescriptor,
            control: ParcelFileDescriptor,
            kill: ParcelFileDescriptor,
        ): ParcelProtobufMessage<ExecutorReady> = memoryFile.use { memory ->
            control.use { socket ->
                kill.use { termination ->
                    fromBinder {
                        check(initialized.compareAndSet(false, true)) {
                            "Executor already attached"
                        }
                        runCatching {
                            check(!closing.get()) { "Executor is stopping" }
                            check(
                                config.protobuf().maximumThreads == arguments.nativeThreads + 1,
                            )
                            val cache = RoomArtifactCache(context)
                            val native = Executor(
                                config.protobuf().toByteArray(),
                                listOf(
                                    memory.detachFd(),
                                    socket.detachFd(),
                                    termination.detachFd(),
                                ),
                                context.applicationInfo.uid.toUInt(),
                                cache,
                            )
                            check(!closing.get()) { "Executor stopped during attach" }
                            ready.complete(native)
                            ParcelProtobufMessage(ExecutorReady.parseFrom(native.ready()))
                        }.onFailure { error ->
                            ready.completeExceptionally(error)
                        }.getOrThrow()
                    }
                }
            }
        }

        override fun createThread(sysmsgId: Long, interrupt: ParcelFileDescriptor): Int =
            interrupt.use { receiver ->
                fromBinder {
                    require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
                    ready.await().createThread(sysmsgId.toUInt(), receiver.detachFd())
                }
            }

        override fun startThread(sysmsgId: Long) = fromBinder {
            require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
            ready.await().startThread(sysmsgId.toUInt())
        }
    }
}
