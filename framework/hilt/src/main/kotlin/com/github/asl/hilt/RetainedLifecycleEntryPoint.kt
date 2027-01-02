package com.github.asl.hilt

import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityComponent
import dagger.hilt.android.components.ActivityRetainedComponent
import dagger.hilt.android.internal.lifecycle.HiltViewModelMap

/**
 * Exposes base's retained lifecycle, [ActivityRetainedComponent], and `@HiltViewModel` key set
 * directly from base's [ActivityComponent] without reflection.
 *
 * Installed in [ActivityComponent] (a subcomponent of [ActivityRetainedComponent], where
 * `hilt_aggregate` binds the root `ActivityRetainedC` to [ActivityRetainedComponent]) so
 * `EntryPoints.get(baseActivityComponent, ...)` resolves via direct Dagger field reads.
 */
@EntryPoint
@InstallIn(ActivityComponent::class)
interface RetainedLifecycleEntryPoint {
    fun activityRetainedLifecycle(): ActivityRetainedLifecycle

    fun activityRetainedComponent(): ActivityRetainedComponent

    @HiltViewModelMap.KeySet
    fun baseViewModelKeys(): Map<Class<*>, Boolean>
}
