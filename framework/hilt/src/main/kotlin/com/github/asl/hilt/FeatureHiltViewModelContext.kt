package com.github.asl.hilt

import android.app.Application
import dagger.hilt.android.ActivityRetainedLifecycle

/**
 * Retained host context passed to [FeatureHiltContributor.createViewModel] without retaining any
 * reference to a transient `Activity` or `Fragment` instance.
 */
class FeatureHiltViewModelContext(
    val application: Application,
    val baseSingletonComponent: Any,
    val retainedLifecycle: ActivityRetainedLifecycle,
    private val baseActivityRetainedComponentProvider: (() -> Any?)? = null,
) {
    /**
     * Resolves base's `ActivityRetainedComponent` on demand for Splits bridging
     * `@InstallIn(ActivityRetainedComponent)` entry points into `@HiltViewModel` graphs.
     */
    fun requireBaseActivityRetainedComponent(): Any {
        val provider = requireNotNull(baseActivityRetainedComponentProvider) {
            "Base ActivityRetainedComponent is unavailable for this ViewModel context"
        }
        return requireNotNull(provider()) {
            "Base ActivityRetainedComponent is unavailable for this ViewModel context"
        }
    }
}
