package com.github.asl.rosetta.di

import androidx.activity.ComponentActivity
import com.github.asl.rosetta.MainStage
import com.github.asl.rosetta.ui.WindowSystemBars
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent

/** Activity-scoped bindings exposed by `base` to feature Split Hilt bridges. */
@EntryPoint
@InstallIn(ActivityComponent::class)
interface BaseActivityBridge {
    fun mainStage(): MainStage

    fun windowSystemBars(): WindowSystemBars

    fun componentActivity(): ComponentActivity
}
