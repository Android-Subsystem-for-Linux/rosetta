package com.github.asl.rosetta.graphics

import android.app.Activity
import android.content.Intent
import com.github.asl.foundation.split.ActivityOverride
import com.github.asl.rosetta.MainActivity
import com.google.auto.service.AutoService

/** Replaces [MainActivity] with [DisplayDashboardActivity] whenever `split_graphics` is installed. */
@AutoService(ActivityOverride::class)
class DisplayActivityOverride : ActivityOverride {
    override val priority: Int = PRIORITY

    override fun instantiate(className: String, intent: Intent?): Activity? =
        if (className == MainActivity::class.java.name) DisplayDashboardActivity() else null

    private companion object {
        const val PRIORITY = 100
    }
}
