package com.github.asl.hilt.e2e.base

import com.github.asl.hilt.SplitBridge
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent

@SplitBridge
@EntryPoint
@InstallIn(ActivityComponent::class)
interface BaseActivityBridge {
    fun baseActivityTag(): BaseActivityTag
}
