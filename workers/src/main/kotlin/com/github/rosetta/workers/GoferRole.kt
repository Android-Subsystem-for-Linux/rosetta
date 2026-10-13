package com.github.rosetta.workers

import android.content.Context
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.gofer.Gofer_ as NativeGofer
import com.github.rosetta.proto.hosted.LocalMountDelivery
import com.github.rosetta.proto.hosted.MountBatchRequest
import com.github.rosetta.workers.parcel.MountDelivery
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.WorkerId
import com.google.auto.service.AutoService
import com.google.protobuf.InvalidProtocolBufferException
import go.Seq
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

class GoferRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<GoferRole.Arguments, IGofer>(arguments, environment) {
    @Parcelize
    @Serializable
    data class Arguments(val ownerSentryId: WorkerId) : Parcelable

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, IGofer> {
        override val key = RoleKey("gofer")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            GoferRole(arguments, environment)
        override fun asInterface(binder: IBinder): IGofer = IGofer.Stub.asInterface(binder)
    }

    private val initialized = AtomicBoolean(false)
    private val closing = AtomicBoolean(false)
    private val ready = CompletableDeferred<NativeGofer>()

    override suspend fun close() {
        closing.set(true)
        if (initialized.get()) runCatching { ready.await() }.getOrNull()?.stop()
    }

    private fun mountDelivery(bytes: ByteArray): MountDelivery {
        val reply = try {
            LocalMountDelivery.parseFrom(bytes)
        } catch (error: InvalidProtocolBufferException) {
            closeLocalFDs((error.unfinishedMessage as? LocalMountDelivery)?.localFdList.orEmpty())
            throw error
        }
        val unadopted = reply.localFdList.filter { it >= 0 }.toMutableSet()
        val descriptors = mutableListOf<ParcelFileDescriptor>()
        var delivered = false
        try {
            require(reply.localFdCount in 1..MAX_MOUNTS) { "Invalid mount descriptor count" }
            require(reply.localFdList.all { it >= 0 }) { "Invalid mount descriptor" }
            require(unadopted.size == reply.localFdCount) { "Duplicate mount descriptor" }
            reply.localFdList.forEach { fd ->
                descriptors += ParcelFileDescriptor.adoptFd(fd)
                unadopted.remove(fd)
            }
            // Binder closes the sending PFDs after writing its return value to the Parcel.
            val delivery = MountDelivery(reply.metadata, descriptors.toTypedArray())
            delivered = true
            return delivery
        } finally {
            if (!delivered) {
                descriptors.forEach { runCatching { it.close() } }
                closeLocalFDs(unadopted)
            }
        }
    }

    private fun closeLocalFDs(fds: Collection<Int>) {
        fds.asSequence().filter { it >= 0 }.distinct().forEach { fd ->
            runCatching { ParcelFileDescriptor.adoptFd(fd).close() }
        }
    }

    override val endpoint: IGofer = object : IGofer.Stub() {
        override fun attachMounts(request: ByteArray): MountDelivery = fromBinder {
            check(initialized.compareAndSet(false, true)) { "Mounts already delivered" }
            var created: NativeGofer? = null
            runCatching {
                check(!closing.get()) { "Gofer is stopping" }
                Seq.setContext(applicationContext)
                prepareRootfs(request)
                val runtime = Bind.goferBoot(applicationContext.dataDir.absolutePath)
                created = runtime
                check(!closing.get()) { "Gofer stopped during initialization" }
                ready.complete(runtime)
                scope.launch {
                    runtime.waitDone()
                    environment.terminate()
                }
                mountDelivery(runtime.attachMounts(request))
            }.onFailure { error ->
                ready.completeExceptionally(error)
                runCatching { created?.stop() }
            }.getOrThrow()
        }
    }

    private fun prepareRootfs(request: ByteArray) {
        val root = defaultRootfs(applicationContext)
        val expected = root.canonicalFile
        val sources = MountBatchRequest.parseFrom(request).sourcesList
        if (sources.none { File(it.path).canonicalFile == expected }) return
        val bytes = applicationContext.assets.open("rootfs/busybox-aarch64").use { it.readBytes() }
        Bind.prepareRootfs(applicationContext.dataDir.absolutePath, root.absolutePath, bytes)
    }

    companion object {
        private const val MAX_MOUNTS = 256

        /** 默认测试镜像的宿主位置;路径计算不打开 Go 的共享 DB。 */
        fun defaultRootfs(context: Context): File = File(context.filesDir, "rootfs")
    }
}
