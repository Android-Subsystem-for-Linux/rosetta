package com.github.asl.sys.tpm

import com.github.asl.binder.annotations.BinderService

@BinderService
interface TpmControl {
    fun socketPath(): String
}
