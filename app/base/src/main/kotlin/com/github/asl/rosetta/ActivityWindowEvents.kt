package com.github.asl.rosetta

import androidx.core.util.Consumer
import androidx.lifecycle.LifecycleOwner

/**
 * Bridges Activity-only window callbacks missing from AndroidX `ComponentActivity`
 * (`onTopResumedActivityChanged` and `onWindowFocusChanged`) to Activity- and Fragment-scoped
 * consumers via Hilt, following Jetpack's [Consumer] and [LifecycleOwner] listener conventions.
 */
interface ActivityWindowEvents {
    fun addOnTopResumedChangedListener(listener: Consumer<Boolean>)

    fun addOnTopResumedChangedListener(owner: LifecycleOwner, listener: Consumer<Boolean>)

    fun removeOnTopResumedChangedListener(listener: Consumer<Boolean>)

    fun addOnWindowFocusChangedListener(listener: Consumer<Boolean>)

    fun addOnWindowFocusChangedListener(owner: LifecycleOwner, listener: Consumer<Boolean>)

    fun removeOnWindowFocusChangedListener(listener: Consumer<Boolean>)
}
