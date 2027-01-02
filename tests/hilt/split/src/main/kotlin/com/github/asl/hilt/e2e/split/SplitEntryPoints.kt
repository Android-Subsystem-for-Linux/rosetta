package com.github.asl.hilt.e2e.split

import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.components.ActivityComponent
import dagger.hilt.android.components.ActivityRetainedComponent
import dagger.hilt.android.components.FragmentComponent
import dagger.hilt.android.components.ServiceComponent
import dagger.hilt.android.components.ViewComponent
import dagger.hilt.android.components.ViewWithFragmentComponent
import dagger.hilt.components.SingletonComponent

@EntryPoint
@InstallIn(SingletonComponent::class)
interface SplitSingletonEntryPoint {
    fun splitSingleton(): SplitSingletonState
}

@EntryPoint
@InstallIn(ActivityRetainedComponent::class)
interface SplitRetainedEntryPoint {
    fun splitRetained(): SplitRetainedState
}

@EntryPoint
@InstallIn(ActivityComponent::class)
interface SplitActivityEntryPoint {
    fun splitActivity(): SplitActivityState
}

@EntryPoint
@InstallIn(FragmentComponent::class)
interface SplitFragmentEntryPoint {
    fun splitFragment(): SplitFragmentState
}

@EntryPoint
@InstallIn(ViewComponent::class)
interface SplitViewEntryPoint {
    fun splitView(): SplitViewState
}

@EntryPoint
@InstallIn(ViewWithFragmentComponent::class)
interface SplitViewWithFragmentEntryPoint {
    fun splitView(): SplitViewState

    fun splitFragment(): SplitFragmentState
}

@EntryPoint
@InstallIn(ServiceComponent::class)
interface SplitServiceEntryPoint {
    fun splitService(): SplitServiceState
}
