package com.github.asl.hilt

import android.app.Application
import androidx.lifecycle.ViewModel
import dagger.hilt.android.internal.builders.ViewModelComponentBuilder

/**
 * Stateless SPI implemented by generated Split APK Hilt bridge contributors and discovered at
 * runtime via [com.github.asl.foundation.split.ApkServiceLoader].
 *
 * Implementations hold no mutable state; component caching and deterministic lifecycle eviction
 * are managed centrally by [FeatureComponentRegistry].
 */
interface FeatureHiltContributor {
    /**
     * Returns the Hilt component class (`ActivityComponent::class.java`, etc.) whose injector owns
     * exact [targetClass], or `null` when this Split does not own [targetClass].
     */
    fun injectorComponent(targetClass: Class<*>): Class<*>? = null

    /**
     * Returns `true` when this Split owns a `@HiltViewModel` for [modelClass].
     * Must be a pure static check without instantiating any Dagger component.
     */
    fun ownsViewModel(modelClass: Class<out ViewModel>): Boolean = false

    /**
     * Returns `true` when this Split's [componentClass] tier (`SingletonComponent::class.java`,
     * etc.) implements Split-owned `@EntryPoint` [entryPoint].
     */
    fun ownsEntryPoint(componentClass: Class<*>, entryPoint: Class<*>): Boolean = false

    fun createSingletonComponent(application: Application, baseSingletonComponent: Any): Any =
        error("SingletonComponent is not supported by ${javaClass.name}")

    fun createActivityRetainedComponent(
        singletonComponent: Any,
        context: FeatureHiltViewModelContext,
    ): Any = error("ActivityRetainedComponent is not supported by ${javaClass.name}")

    fun createActivityComponent(activityRetainedComponent: Any, context: FeatureHiltContext): Any =
        error("ActivityComponent is not supported by ${javaClass.name}")

    fun createFragmentComponent(activityComponent: Any, context: FeatureHiltContext): Any =
        error("FragmentComponent is not supported by ${javaClass.name}")

    fun createViewComponent(activityComponent: Any, context: FeatureHiltContext): Any =
        error("ViewComponent is not supported by ${javaClass.name}")

    fun createViewWithFragmentComponent(fragmentComponent: Any, context: FeatureHiltContext): Any =
        error("ViewWithFragmentComponent is not supported by ${javaClass.name}")

    fun createServiceComponent(singletonComponent: Any, context: FeatureHiltContext): Any =
        error("ServiceComponent is not supported by ${javaClass.name}")

    /**
     * Injects [target] using the Split [component] resolved for `injectorComponent(targetClass)`.
     */
    fun inject(component: Any, target: Any, targetClass: Class<*>): Unit =
        error("No injector for ${targetClass.name} in ${javaClass.name}")

    /** Returns this Split's `@HiltViewModelMap.KeySet` map from [activityRetainedComponent]. */
    fun viewModelKeys(activityRetainedComponent: Any): Map<Class<*>, Boolean> = emptyMap()

    /** Returns the `ViewModelComponentBuilder` from [activityRetainedComponent]. */
    fun viewModelComponentBuilder(activityRetainedComponent: Any): ViewModelComponentBuilder =
        error("ViewModelComponent is not supported by ${javaClass.name}")
}
