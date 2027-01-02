package com.github.asl.hilt

import android.app.Application
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityRetainedComponent

/**
 * Retained host context passed to Split `ActivityRetainedC` factories and ViewModel creation
 * without retaining any reference to a transient `Activity` or `Fragment` instance.
 */
class FeatureHiltViewModelContext(
    val application: Application,
    val baseSingletonComponent: Any,
    val retainedLifecycle: ActivityRetainedLifecycle,
    val baseActivityRetainedComponent: ActivityRetainedComponent,
)
