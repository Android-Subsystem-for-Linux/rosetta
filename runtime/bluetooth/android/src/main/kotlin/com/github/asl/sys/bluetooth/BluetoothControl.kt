package com.github.asl.sys.bluetooth

import com.github.asl.binder.annotations.BinderService

@BinderService
interface BluetoothControl {
    suspend fun socketPath(): String

    suspend fun refreshAdapter()
}
