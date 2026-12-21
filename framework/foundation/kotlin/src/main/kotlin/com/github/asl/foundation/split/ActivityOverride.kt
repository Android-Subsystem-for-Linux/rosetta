package com.github.asl.foundation.split

import android.app.Activity
import android.content.Intent

/**
 * SPI allowing installed feature Split APKs to replace a manifest-declared [Activity] instance
 * before `ActivityThread` runs `onCreate`, without hardcoding split class names in `base`.
 */
interface ActivityOverride {
    /** Higher priority overrides are queried first; ties break by implementation class name. */
    val priority: Int get() = 0

    /** Returns a replacement [Activity] instance for [className], or `null` to fall through. */
    fun instantiate(className: String, intent: Intent?): Activity?
}
