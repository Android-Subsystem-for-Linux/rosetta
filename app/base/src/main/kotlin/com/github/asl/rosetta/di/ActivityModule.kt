package com.github.asl.rosetta.di

import android.app.Activity
import androidx.activity.ComponentActivity
import androidx.core.splashscreen.SplashScreen
import com.github.asl.rosetta.ActivityWindowDispatcher
import com.github.asl.rosetta.ActivityWindowEvents
import com.github.asl.rosetta.MainShellHost
import dagger.Binds
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent

@Module
@InstallIn(ActivityComponent::class)
interface ActivityModule {
    @Binds
    fun bindWindowEvents(impl: ActivityWindowDispatcher): ActivityWindowEvents

    companion object {
        @Provides
        fun provideComponentActivity(activity: Activity): ComponentActivity =
            activity as ComponentActivity

        @Provides
        fun provideMainShellHost(activity: Activity): MainShellHost = activity as MainShellHost

        @Provides
        fun provideSplashScreen(host: MainShellHost): SplashScreen = host.splashScreen
    }
}
