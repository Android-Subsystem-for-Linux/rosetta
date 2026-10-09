package com.github.rosetta.workers

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.gofer.Gofer_ as NativeGofer
import com.github.rosetta.workers.parcel.MountResult
import com.github.rosetta.workers.parcel.MountSpec
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.WorkerId
import com.google.auto.service.AutoService
import go.Seq
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable
import org.json.JSONArray
import org.json.JSONObject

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

    override val endpoint: IGofer = object : IGofer.Stub() {
        override fun attachMounts(sources: MutableList<MountSpec>): Array<MountResult> =
            fromBinder {
                check(initialized.compareAndSet(false, true)) { "Mounts already delivered" }
                var created: NativeGofer? = null
                runCatching {
                    check(!closing.get()) { "Gofer is stopping" }
                    Seq.setContext(applicationContext)
                    val runtime = Bind.goferBoot()
                    created = runtime
                    check(!closing.get()) { "Gofer stopped during initialization" }
                    ready.complete(runtime)
                    scope.launch {
                        runtime.waitDone()
                        environment.terminate()
                    }
                    val params = JSONArray().also { array ->
                        sources.forEach { source ->
                            array.put(
                                JSONObject().put("path", source.path)
                                    .put("readOnly", source.readOnly)
                                    .put("hostUDS", source.hostUDS)
                                    .put("hostFifo", source.hostFifo),
                            )
                        }
                    }
                    val reply = JSONArray(runtime.attachMounts(params.toString()))
                    // Binder duplicates these FDs while marshalling the reply.
                    Array(reply.length()) { index ->
                        val value = reply.getJSONObject(index)
                        MountResult(
                            ParcelFileDescriptor.adoptFd(value.getInt("fd")),
                            value.getBoolean("isFile"),
                        )
                    }
                }.onFailure { error ->
                    ready.completeExceptionally(error)
                    runCatching { created?.stop() }
                }.getOrThrow()
            }
    }
}
