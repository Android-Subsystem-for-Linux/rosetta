package com.github.asl.sys.usb

import com.github.asl.binder.annotations.BinderService

@BinderService
interface UsbControl {
    suspend fun socketPath(): String
}
