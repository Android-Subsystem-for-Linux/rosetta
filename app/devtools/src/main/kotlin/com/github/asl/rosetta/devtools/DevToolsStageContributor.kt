package com.github.asl.rosetta.devtools

import androidx.activity.ComponentActivity
import androidx.lifecycle.lifecycleScope
import com.github.asl.devtools.DisplayExtension
import com.github.asl.process.ProcessEndpoints
import com.github.asl.rosetta.MainStageContributor
import com.google.auto.service.AutoService

/**
 * Bridges [MainStageContributor] to [DisplayExtension] via [ProcessEndpoints] whenever
 * `split_devtools` is installed.
 */
@AutoService(MainStageContributor::class)
class DevToolsStageContributor : MainStageContributor {
    override fun onAttach(
        activity: ComponentActivity,
        display: MainStageContributor.DisplayRouter,
    ): AutoCloseable = ProcessEndpoints.register(
        context = activity,
        endpoint = DisplayExtension.POINT,
        impl = object : DisplayExtension {
            override suspend fun open(containerId: String, containerName: String) {
                display.openImmediate(containerId, containerName)
            }

            override suspend fun close() {
                display.closeImmediate()
            }
        },
        scope = activity.lifecycleScope,
    )
}
