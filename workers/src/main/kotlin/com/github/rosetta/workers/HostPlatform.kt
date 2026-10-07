package com.github.rosetta.workers

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.Os
import android.system.OsConstants
import android.util.Log
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** One process-wide result or one pending operation, never a caller registry. */
class HostPlatform(private val context: Context) : IHostPlatform.Stub(), AutoCloseable {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lock = Any()
    private var backend: Int? = null
    private var pending: Deferred<Int>? = null
    val currentBackend: Int get() = synchronized(lock) { backend ?: -1 }

    fun adoptVerified(value: Int) {
        if (value == -1) return
        require(value == MEMFD || value == UNLINKED_FILE)
        synchronized(lock) {
            check(pending == null) { "认养不能与新探测并行" }
            check(backend == null || backend == value) { "运行实例的内存后端冲突" }
            backend = value
        }
    }

    override fun resolveMemoryBackend(sampleMemfd: ParcelFileDescriptor): Int {
        if (Binder.getCallingUid() != Process.myUid()) {
            sampleMemfd.close()
            error("平台能力只接受应用 UID")
        }
        val operation = synchronized(lock) {
            backend?.let { sampleMemfd.close(); return it }
            pending?.also { sampleMemfd.close() } ?: run {
                lateinit var job: Deferred<Int>
                job = scope.async(start = CoroutineStart.LAZY) {
                    var result: Int? = null
                    try {
                        val value = sampleMemfd.use { probe(it) }
                        result = value
                        value
                    } finally {
                        synchronized(lock) {
                            if (pending === job) {
                                pending = null
                                if (result != null) backend = result
                            }
                        }
                    }
                }
                // A lazy task cancelled before it starts still owns its incoming FD.
                job.invokeOnCompletion { sampleMemfd.close() }
                job.also { pending = it }
            }
        }
        operation.start()
        return runBlocking { operation.await() }
    }

    private suspend fun probe(sample: ParcelFileDescriptor): Int {
        Log.i(TAG, "probe start")
        val connected = CompletableDeferred<IBinder>()
        val died = CompletableDeferred<Unit>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) { connected.complete(binder) }
            override fun onServiceDisconnected(name: ComponentName) {
                connected.completeExceptionally(IllegalStateException("探测进程已退出"))
                died.complete(Unit)
            }
            override fun onBindingDied(name: ComponentName) {
                connected.completeExceptionally(IllegalStateException("探测绑定已失效"))
                died.complete(Unit)
            }
            override fun onNullBinding(name: ComponentName) { connected.completeExceptionally(IllegalStateException("探测 Service 拒绝绑定")) }
        }
        var bound = false
        var receiver: IBinder? = null
        val death = IBinder.DeathRecipient { died.complete(Unit) }
        try {
            return withTimeout(30_000) {
                bound = context.bindService(Intent(context, MemoryProbeService::class.java), connection,
                    Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT)
                check(bound) { "无法绑定探测 Service" }
                val binder = connected.await()
                receiver = binder
                binder.linkToDeath(death, 0)
                val target = IMemoryProbe.Stub.asInterface(binder)
                val value = if (test(target, sample)) MEMFD else ordinaryFile().use { file ->
                    check(test(target, file)) { "isolated 接收进程拒绝普通文件共享映射" }
                    UNLINKED_FILE
                }
                Log.i(TAG, "probe selected backend=$value")
                value
            }
        } finally {
            withContext(NonCancellable) {
                if (bound) context.unbindService(connection)
                // Publish success only after the temporary isolated process exits.
                receiver?.let { binder ->
                    if (binder.isBinderAlive) withTimeout(5_000) { died.await() }
                    runCatching { binder.unlinkToDeath(death, 0) }
                }
            }
            Log.i(TAG, "probe released")
        }
    }

    private suspend fun test(target: IMemoryProbe, file: ParcelFileDescriptor): Boolean {
        val error = scope.async {
            try { target.testSharedFile(file) }
            catch (failure: DeadObjectException) {
                if (target.asBinder().pingBinder()) OsConstants.EACCES else throw failure
            }
        }.await()
        if (error != 0) {
            check(error in intArrayOf(OsConstants.EACCES, OsConstants.EPERM, OsConstants.ENODEV,
                OsConstants.ENOSYS, OsConstants.EOPNOTSUPP)) { "共享映射探测失败 errno=$error" }
            return false
        }
        val bytes = ByteArray(2)
        check(Os.pread(file.fileDescriptor, bytes, 0, bytes.size, 0) == bytes.size &&
            bytes[0] == 0x4d.toByte() && bytes[1] == 0xa7.toByte()) { "未观察到共享写回" }
        return true
    }

    private fun ordinaryFile(): ParcelFileDescriptor {
        val file = File.createTempFile("shared-probe-", ".tmp", context.cacheDir)
        try {
            val descriptor = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_WRITE)
            try {
                check(file.delete()) { "普通探测文件 unlink 失败" }
                Os.ftruncate(descriptor.fileDescriptor, 4096)
                val bytes = byteArrayOf(0x4d, 0)
                check(Os.pwrite(descriptor.fileDescriptor, bytes, 0, bytes.size, 0) == bytes.size)
                return descriptor
            } catch (error: Throwable) { descriptor.close(); throw error }
        } finally { file.delete() }
    }

    override fun close() { scope.cancel() }

    companion object {
        const val MEMFD = 0
        const val UNLINKED_FILE = 1
        private const val TAG = "HostPlatform"
    }
}
