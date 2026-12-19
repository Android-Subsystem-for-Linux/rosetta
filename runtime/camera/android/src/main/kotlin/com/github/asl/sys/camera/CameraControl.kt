package com.github.asl.sys.camera

import com.github.asl.binder.annotations.BinderService

@BinderService
interface CameraControl {
    suspend fun socketPath(): String
}
