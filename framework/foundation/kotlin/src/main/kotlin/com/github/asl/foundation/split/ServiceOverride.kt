package com.github.asl.foundation.split

import android.app.Service
import android.content.Intent

/**
 * SPI allowing modules or installed feature Split APKs to intercept [Service] instantiation before
 * `ActivityThread` loads the manifest class name by reflection, including virtual manifest-only
 * process slot components.
 */
interface ServiceOverride {
    /** Higher priority overrides are queried first; ties break by implementation class name. */
    val priority: Int get() = 0

    /** Returns a [Service] instance for [className], or `null` to fall through. */
    fun instantiate(className: String, intent: Intent?): Service?
}
