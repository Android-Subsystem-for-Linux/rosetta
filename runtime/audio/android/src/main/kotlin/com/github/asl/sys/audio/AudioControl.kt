package com.github.asl.sys.audio

import com.github.asl.binder.annotations.BinderService

@BinderService
interface AudioControl {
    suspend fun socketPath(): String
}
