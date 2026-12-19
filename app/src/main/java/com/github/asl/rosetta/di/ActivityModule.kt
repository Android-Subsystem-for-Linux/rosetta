package com.github.asl.rosetta.di

import android.app.Activity
import androidx.activity.ComponentActivity
import com.github.asl.sys.display.client.DisplayActivity
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent

@Module
@InstallIn(ActivityComponent::class)
object ActivityModule {
    @Provides
    fun provideComponentActivity(activity: Activity): ComponentActivity =
        activity as ComponentActivity

    @Provides
    fun provideDisplayActivity(activity: Activity): DisplayActivity = activity as DisplayActivity
}
