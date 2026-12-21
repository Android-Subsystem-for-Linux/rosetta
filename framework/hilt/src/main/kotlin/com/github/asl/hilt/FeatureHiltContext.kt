package com.github.asl.hilt

import android.app.Activity
import android.app.Application
import android.app.Service
import android.view.View
import androidx.fragment.app.Fragment
import dagger.hilt.android.ActivityRetainedLifecycle

/**
 * Host Android and base-Hilt component context passed to [FeatureHiltContributor.inject].
 * Generated Split contributors read only the ancestor references required by the target's tier.
 */
class FeatureHiltContext(
    val application: Application,
    val baseSingletonComponent: Any,
    val retainedLifecycle: ActivityRetainedLifecycle? = null,
    val baseActivityComponent: Any? = null,
    val baseFragmentComponent: Any? = null,
    val baseViewComponent: Any? = null,
    val baseViewWithFragmentComponent: Any? = null,
    val baseServiceComponent: Any? = null,
    val activity: Activity? = null,
    val fragment: Fragment? = null,
    val view: View? = null,
    val service: Service? = null,
    private val baseActivityRetainedComponentProvider: (() -> Any?)? = null,
) {
    /**
     * Resolves base's `ActivityRetainedComponent` on demand for Splits bridging
     * `@InstallIn(ActivityRetainedComponent)` entry points.
     */
    fun requireBaseActivityRetainedComponent(): Any {
        val provider = requireNotNull(baseActivityRetainedComponentProvider) {
            "Base ActivityRetainedComponent is unavailable for this injection context"
        }
        return requireNotNull(provider()) {
            "Base ActivityRetainedComponent is unavailable for this injection context"
        }
    }
}
