package com.github.asl.hilt.e2e.base

import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ServiceComponent

@EntryPoint
@InstallIn(ServiceComponent::class)
interface BaseServiceBridge {
    fun baseServiceTag(): BaseServiceTag
}
