package com.github.asl.rosetta.graphics

import android.app.Activity
import com.github.asl.rosetta.DisplayShellExtension
import com.github.asl.sys.graphics.client.DisplayActivity
import com.github.asl.sys.graphics.client.DisplayClient
import dagger.Binds
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent
import dagger.hilt.android.scopes.ActivityScoped

@Module
@InstallIn(ActivityComponent::class)
interface DisplayActivityModule {
    @Binds
    fun bindDisplayShellExtension(impl: DisplayShellExtensionImpl): DisplayShellExtension

    companion object {
        @Provides
        fun provideDisplayActivity(activity: Activity): DisplayActivity =
            activity as DisplayActivity

        @Provides
        @ActivityScoped
        fun provideExternalDisplayObserver(
            activity: DisplayActivity,
        ): DisplayClient.ExternalDisplayObserver =
            DisplayClient.createExternalDisplayObserver(activity)
    }
}
