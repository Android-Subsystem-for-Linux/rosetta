package com.github.asl.hilt.e2e.base

import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityRetainedComponent

@EntryPoint
@InstallIn(ActivityRetainedComponent::class)
interface BaseRetainedBridge {
    fun baseRetainedRepo(): BaseRetainedRepo
}
