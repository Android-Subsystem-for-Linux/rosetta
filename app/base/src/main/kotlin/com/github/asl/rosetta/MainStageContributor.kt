package com.github.asl.rosetta

import androidx.activity.ComponentActivity

/**
 * Split APK SPI allowing optional feature modules to attach lifecycle-bound hooks to
 * [MainStage] without coupling `app/base` to optional feature code.
 */
interface MainStageContributor {
    interface DisplayRouter {
        suspend fun openImmediate(containerId: String, containerName: String)

        suspend fun closeImmediate()
    }

    fun onAttach(activity: ComponentActivity, display: DisplayRouter): AutoCloseable
}
