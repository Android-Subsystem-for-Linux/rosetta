package com.github.rosetta.processes

import android.content.Context
import android.os.Binder
import android.os.DeadObjectException
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.Os
import android.system.OsConstants
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** One process-wide result or one pending operation, never a caller registry. */
class HostPlatform(context: Context, private val sandboxes: SandboxManager) :
    IHostPlatform.Stub() {
    private val memoryFiles = MemoryFiles(context)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mutex = Mutex()
    private var backend: Int? = null
    private var pending: Deferred<Int>? = null
    internal var reserveProbe: suspend (
        com.github.rosetta.processes.parcel.SandboxLaunch.Probe,
    ) -> Unit =
        sandboxes::reserveProbe

    suspend fun currentBackend(): Int = mutex.withLock { backend ?: -1 }

    suspend fun adoptVerified(value: Int) {
        if (value == -1) return
        require(value == MEMFD || value == UNLINKED_FILE)
        mutex.withLock {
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
        return runBlocking(Dispatchers.IO) { resolve(sampleMemfd) }
    }

    private suspend fun resolve(sample: ParcelFileDescriptor): Int {
        val operation = mutex.withLock {
            backend?.let {
                sample.close()
                return it
            }
            pending?.also { sample.close() } ?: startProbe(sample).also { pending = it }
        }
        operation.start()
        return operation.await()
    }

    private fun startProbe(sample: ParcelFileDescriptor): Deferred<Int> {
        lateinit var operation: Deferred<Int>
        operation = scope.async(start = CoroutineStart.LAZY) {
            var selected: Int? = null
            try {
                sample.use { probe(it) }.also { selected = it }
            } finally {
                withContext(NonCancellable) {
                    mutex.withLock {
                        if (pending === operation) {
                            pending = null
                            if (selected != null) backend = selected
                        }
                    }
                }
            }
        }
        operation.invokeOnCompletion { sample.close() }
        return operation
    }

    private suspend fun probe(sample: ParcelFileDescriptor): Int {
        Log.i(TAG, "probe start")
        val launch = com.github.rosetta.processes.parcel.SandboxLaunch.Probe(
            com.github.rosetta.processes.parcel.SandboxId(java.util.UUID.randomUUID().toString()),
            java.util.UUID.randomUUID().toString(),
        )
        reserveProbe(launch)
        try {
            return withTimeout(PROBE_TIMEOUT_MS) {
                val target = sandboxes.launchProbe(launch)
                val value = if (test(target, sample)) {
                    MEMFD
                } else {
                    ordinaryFile().use { file ->
                        check(test(target, file)) { "isolated probe 拒绝普通文件共享映射" }
                        UNLINKED_FILE
                    }
                }
                Log.i(TAG, "probe selected backend=$value")
                value
            }
        } finally {
            withContext(NonCancellable) {
                sandboxes.stopProbe(launch.id)
                sandboxes.awaitProbeDeath(launch.id)
            }
            Log.i(TAG, "probe released")
        }
    }

    private suspend fun test(target: IProbe, file: ParcelFileDescriptor): Boolean {
        val error = scope.async {
            try {
                target.testSharedFile(file)
            } catch (failure: DeadObjectException) {
                if (target.asBinder().pingBinder()) OsConstants.EACCES else throw failure
            }
        }.await()
        if (error != 0) {
            check(
                error in intArrayOf(
                    OsConstants.EACCES,
                    OsConstants.EPERM,
                    OsConstants.ENODEV,
                    OsConstants.ENOSYS,
                    OsConstants.EOPNOTSUPP,
                ),
            ) { "共享映射探测失败 errno=$error" }
            return false
        }
        val bytes = ByteArray(2)
        check(
            Os.pread(file.fileDescriptor, bytes, 0, bytes.size, 0) == bytes.size &&
                bytes[0] == 0x4d.toByte() && bytes[1] == 0xa7.toByte(),
        ) { "未观察到共享写回" }
        return true
    }

    private suspend fun ordinaryFile(): ParcelFileDescriptor {
        val descriptor = memoryFiles.createProbeFile()
        var prepared = false
        try {
            Os.ftruncate(descriptor.fileDescriptor, PROBE_BYTES)
            val bytes = byteArrayOf(0x4d, 0)
            check(Os.pwrite(descriptor.fileDescriptor, bytes, 0, bytes.size, 0) == bytes.size)
            prepared = true
            return descriptor
        } finally {
            if (!prepared) descriptor.close()
        }
    }

    suspend fun close() {
        scope.coroutineContext.job.cancelAndJoin()
    }

    companion object {
        const val MEMFD = 0
        const val UNLINKED_FILE = 1
        private const val PROBE_TIMEOUT_MS = 30_000L
        private const val PROBE_BYTES = 4096L
        private const val TAG = "HostPlatform"
    }
}
