package com.github.asl.rosetta.di

import androidx.activity.ComponentActivity
import com.github.asl.hilt.SplitBridge
import com.github.asl.rosetta.ActivityWindowDispatcher
import com.github.asl.rosetta.ui.WindowSystemBars
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent

/** Activity-scoped bindings exposed by `base` to feature Split Hilt bridges. */
@SplitBridge
@EntryPoint
@InstallIn(ActivityComponent::class)
interface BaseActivityBridge {
    fun activityWindowDispatcher(): ActivityWindowDispatcher

    fun windowSystemBars(): WindowSystemBars

    fun componentActivity(): ComponentActivity
}
