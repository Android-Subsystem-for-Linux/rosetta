package com.github.asl.binder.discovery

import com.github.asl.binder.annotations.BinderService

@BinderService
internal interface PingService {
    fun ping(value: String): String
}
