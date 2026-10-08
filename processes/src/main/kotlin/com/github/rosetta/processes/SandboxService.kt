package com.github.rosetta.processes

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.processes.parcel.ExecutorBootstrap
import com.github.rosetta.processes.parcel.ExecutorReady
import com.github.rosetta.processes.parcel.SandboxLaunch
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.NativeLong
import com.sun.jna.Pointer
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** An isolated process loads exactly one immutable role. */
@RosettaProcess(count = 512, name = "sandbox", isolated = true)
abstract class SandboxService : Service() {
    private var endpoint: IBinder? = null
    private var startParams: SandboxLaunch? = null

    override fun onBind(intent: Intent?): IBinder? {
        @Suppress("DEPRECATION") // The typed overload starts at API 33.
        val params =
            intent?.getParcelableExtra<SandboxLaunch>(SandboxManager.EXTRA_LAUNCH) ?: return null
        endpoint?.let {
            check(startParams == params) { "Sandbox 启动描述不可变" }
            return it
        }
        check(frozenLaunch == null || frozenLaunch == params) {
            "Sandbox process identity is fixed"
        }
        frozenLaunch = params
        startParams = params
        val selected = when (params) {
            is SandboxLaunch.Executor -> ExecutorRole(params, applicationInfo.uid, ::terminate)
            is SandboxLaunch.Probe -> ProbeRole(applicationInfo.uid, ::terminate)
        }
        endpoint = selected.asBinder()
        return endpoint
    }

    private fun terminate() {
        stopSelf()
        Process.killProcess(Process.myPid())
    }
    override fun onDestroy() {
        super.onDestroy()
        Process.killProcess(Process.myPid())
    }

    private companion object {
        var frozenLaunch: SandboxLaunch? = null
    }

    private class ExecutorRole(
        private val launch: SandboxLaunch.Executor,
        private val trustedUid: Int,
        private val terminate: () -> Unit,
    ) : IExecutor.Stub() {
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        private val attachMutex = Mutex()

        @Volatile private var executor: com.github.rosetta.a64shim.Executor? = null
        private fun trusted() = check(Binder.getCallingUid() == trustedUid)

        override fun attach(
            config: ExecutorBootstrap,
            memoryFile: ParcelFileDescriptor,
            control: ParcelFileDescriptor,
        ): ExecutorReady {
            trusted()
            return runBlocking(Dispatchers.IO) {
                attachMutex.withLock {
                    try {
                        check(executor == null) { "executor 重复引导" }
                        check(config.maximumThreads == launch.nativeThreads + 1) {
                            "Thread layout differs from birth configuration"
                        }
                        val native = com.github.rosetta.a64shim.Executor(
                            config.native(),
                            listOf(memoryFile.detachFd(), control.detachFd()),
                            trustedUid.toUInt(),
                        )
                        executor = native
                        val ready = native.ready()
                        ExecutorReady(ready.capacity.toLong(), ready.pid, ready.syscallTid)
                    } catch (error: com.github.rosetta.a64shim.ShimException) {
                        Log.e("RosettaExecutor", "attach failed", error)
                        throw IllegalStateException(
                            "executor attach failed: ${error.message}",
                            error,
                        )
                    } finally {
                        memoryFile.close()
                        control.close()
                    }
                }
            }
        }
        override fun createThread(sysmsgId: Long): Int {
            trusted()
            require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
            return requireNotNull(executor).createThread(sysmsgId.toUInt())
        }
        override fun startThread(sysmsgId: Long) {
            trusted()
            require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
            requireNotNull(executor).startThread(sysmsgId.toUInt())
        }
        override fun stop() {
            trusted()
            scope.launch {
                executor?.stop()
                scope.cancel()
                terminate()
            }
        }
    }

    private class ProbeRole(private val trustedUid: Int, private val terminate: () -> Unit) :
        IProbe.Stub() {
        private interface LibC : Library {
            fun mmap(
                address: Pointer?,
                length: NativeLong,
                protection: Int,
                flags: Int,
                fd: Int,
                offset: NativeLong,
            ): Pointer?
            fun munmap(address: Pointer, length: NativeLong): Int
        }
        private var tests = 0

        private val probeMutex = Mutex()
        override fun testSharedFile(file: ParcelFileDescriptor): Int = file.use {
            check(Binder.getCallingUid() == trustedUid)
            runBlocking(Dispatchers.IO) { probeMutex.withLock { mapAndWrite(file) } }
        }

        private fun mapAndWrite(file: ParcelFileDescriptor): Int {
            check(tests++ < 2) { "probe 操作已完成" }
            val libc = Native.load("c", LibC::class.java)
            val length = NativeLong(4096)
            val address = libc.mmap(
                null,
                length,
                OsConstants.PROT_READ or OsConstants.PROT_WRITE,
                OsConstants.MAP_SHARED,
                file.fd,
                NativeLong(0),
            )
            if (address == null || Pointer.nativeValue(address) == -1L) {
                return Native.getLastError().takeIf { it != 0 } ?: OsConstants.EINVAL
            }
            var result = 0
            try {
                if (address.getByte(0) != 0x4d.toByte()) {
                    result = OsConstants.EPROTO
                } else {
                    address.setByte(1, 0xa7.toByte())
                }
            } finally {
                if (libc.munmap(address, length) != 0) result = Native.getLastError()
            }
            return result
        }
        override fun stop() {
            check(Binder.getCallingUid() == trustedUid)
            terminate()
        }
    }
}
