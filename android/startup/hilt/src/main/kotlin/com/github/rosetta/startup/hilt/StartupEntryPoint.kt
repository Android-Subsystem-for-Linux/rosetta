package com.github.rosetta.startup.hilt

import android.content.Context
import com.github.rosetta.startup.StartupEngine
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.EntryPointAccessors
import dagger.hilt.components.SingletonComponent

/** Hilt [EntryPoint] for retrieving the singleton [StartupEngine] from a non-injected [Context]. */
@EntryPoint
@InstallIn(SingletonComponent::class)
interface StartupEntryPoint {
    fun startupEngine(): StartupEngine

    companion object {
        fun engine(context: Context): StartupEngine = EntryPointAccessors.fromApplication(
            context.applicationContext,
            StartupEntryPoint::class.java,
        ).startupEngine()
    }
}
