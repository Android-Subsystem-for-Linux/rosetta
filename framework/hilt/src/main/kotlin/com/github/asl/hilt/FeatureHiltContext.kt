package com.github.asl.hilt

import android.app.Activity
import android.app.Application
import android.app.Service
import android.view.View
import androidx.fragment.app.Fragment
import dagger.hilt.android.ActivityRetainedLifecycle
import dagger.hilt.android.components.ActivityRetainedComponent

/**
 * Host Android and base-Hilt component context passed to stateless [FeatureHiltContributor]
 * factories. Each tier factory reads only the ancestor references required for its tier.
 */
class FeatureHiltContext(
    val application: Application,
    val baseSingletonComponent: Any,
    val retainedLifecycle: ActivityRetainedLifecycle? = null,
    val baseActivityRetainedComponent: ActivityRetainedComponent? = null,
    val baseActivityComponent: Any? = null,
    val baseFragmentComponent: Any? = null,
    val baseViewComponent: Any? = null,
    val baseViewWithFragmentComponent: Any? = null,
    val baseServiceComponent: Any? = null,
    val activity: Activity? = null,
    val fragment: Fragment? = null,
    val view: View? = null,
    val service: Service? = null,
) {
    /** Converts retained ancestor references into a non-Activity-retaining ViewModel context. */
    fun toViewModelContext(): FeatureHiltViewModelContext = FeatureHiltViewModelContext(
        application = application,
        baseSingletonComponent = baseSingletonComponent,
        retainedLifecycle = requireNotNull(retainedLifecycle) {
            "ActivityRetainedLifecycle is unavailable for this injection context"
        },
        baseActivityRetainedComponent = requireNotNull(baseActivityRetainedComponent) {
            "Base ActivityRetainedComponent is unavailable for this injection context"
        },
    )
}
