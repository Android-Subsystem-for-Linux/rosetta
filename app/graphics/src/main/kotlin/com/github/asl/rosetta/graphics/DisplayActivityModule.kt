package com.github.asl.rosetta.graphics

import android.app.Activity
import com.github.asl.rosetta.DisplayStageExtension
import com.github.asl.sys.graphics.client.DisplayActivity
import dagger.Binds
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent

@Module
@InstallIn(ActivityComponent::class)
interface DisplayActivityModule {
    @Binds
    fun bindDisplayStageExtension(impl: DisplayStageExtensionImpl): DisplayStageExtension

    companion object {
        @Provides
        fun provideDisplayActivity(activity: Activity): DisplayActivity =
            activity as DisplayActivity
    }
}
