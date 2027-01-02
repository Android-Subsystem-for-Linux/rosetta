package com.github.asl.hilt.e2e.base

import com.github.asl.hilt.SplitBridge
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityRetainedComponent

@SplitBridge
@EntryPoint
@InstallIn(ActivityRetainedComponent::class)
interface BaseRetainedBridge {
    fun baseRetainedRepo(): BaseRetainedRepo
}
