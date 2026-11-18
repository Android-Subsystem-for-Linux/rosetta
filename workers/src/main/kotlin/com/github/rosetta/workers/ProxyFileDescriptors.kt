package com.github.rosetta.workers

import android.os.Handler
import android.os.HandlerThread
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.storage.StorageManager

/** The Supervisor's CLI reply files and packaged assets share a process-lifetime looper. */
internal object ProxyFileDescriptors {
    private val handler = Handler(HandlerThread("rosetta-proxy-io").apply { start() }.looper)

    fun openReadOnly(
        storage: StorageManager,
        callback: ProxyFileDescriptorCallback,
    ): ParcelFileDescriptor =
        storage.openProxyFileDescriptor(ParcelFileDescriptor.MODE_READ_ONLY, callback, handler)
}
