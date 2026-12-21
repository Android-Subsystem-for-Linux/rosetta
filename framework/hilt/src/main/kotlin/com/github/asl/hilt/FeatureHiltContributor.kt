package com.github.asl.hilt

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewmodel.CreationExtras

/**
 * SPI implemented by generated Split APK Hilt bridge contributors and discovered at runtime via
 * [com.github.asl.foundation.split.ApkServiceLoader].
 */
interface FeatureHiltContributor {
    /**
     * Attempts to inject [target] using this Split's Dagger component tree.
     * Returns `true` if this contributor owns [target]'s injector, or `false` otherwise.
     */
    fun inject(context: FeatureHiltContext, target: Any): Boolean

    /**
     * Attempts to create a Split-owned `@HiltViewModel` for [modelClass].
     * Returns `null` when [modelClass] is not owned by this Split so lookup continues to other
     * contributors or falls back to the base factory.
     */
    fun createViewModel(
        context: FeatureHiltViewModelContext,
        modelClass: Class<out ViewModel>,
        extras: CreationExtras,
    ): ViewModel? = null
}
