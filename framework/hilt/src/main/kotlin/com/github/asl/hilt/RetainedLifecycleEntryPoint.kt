package com.github.asl.hilt

import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityComponent

/**
 * Exposes the host [ActivityRetainedLifecycle] from base's [ActivityComponent] without reflection.
 * Installed in [ActivityComponent] (which inherits bindings from `ActivityRetainedComponent`) so
 * `EntryPoints.get(baseActivityComponent, ...)` succeeds directly on the Activity's generated
 * component.
 */
@EntryPoint
@InstallIn(ActivityComponent::class)
interface RetainedLifecycleEntryPoint {
    fun activityRetainedLifecycle(): ActivityRetainedLifecycle
}
