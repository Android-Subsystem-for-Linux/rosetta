package com.github.rosetta.workers

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.OsConstants
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.NativeLong
import com.sun.jna.Pointer

/** One-shot isolated tool. Only the existing JNA dispatcher and libc are loaded. */
class MemoryProbeService : Service() {
    private interface LibC : Library {
        fun mmap(address: Pointer?, length: NativeLong, protection: Int, flags: Int,
            fd: Int, offset: NativeLong): Pointer?
        fun munmap(address: Pointer, length: NativeLong): Int
    }

    private val endpoint = object : IMemoryProbe.Stub() {
        override fun testSharedFile(file: ParcelFileDescriptor): Int {
            try {
                check(Binder.getCallingUid() == applicationInfo.uid)
                val libc = Native.load("c", LibC::class.java)
                val length = NativeLong(4096)
                val address = libc.mmap(null, length, OsConstants.PROT_READ or OsConstants.PROT_WRITE,
                    OsConstants.MAP_SHARED, file.fd, NativeLong(0))
                if (address == null || Pointer.nativeValue(address) == -1L)
                    return Native.getLastError().takeIf { it != 0 } ?: OsConstants.EINVAL
                var result = 0
                try {
                    if (address.getByte(0) != 0x4d.toByte()) result = OsConstants.EPROTO
                    else address.setByte(1, 0xa7.toByte())
                } finally {
                    if (libc.munmap(address, length) != 0) result = Native.getLastError()
                }
                return result
            } finally { file.close() }
        }
    }
    override fun onBind(intent: Intent?): IBinder = endpoint
    override fun onDestroy() {
        super.onDestroy()
        Process.killProcess(Process.myPid())
    }
}
