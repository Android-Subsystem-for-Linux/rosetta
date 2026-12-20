package com.github.asl.sys.codec

import com.github.asl.binder.annotations.BinderService

@BinderService
interface CodecControl {
    suspend fun socketPath(): String
}
