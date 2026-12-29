package com.github.asl.rosetta.devtools

import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.lifecycleScope
import com.github.asl.binder.discovery.BinderDiscovery
import com.github.asl.devtools.DisplayExtension
import com.github.asl.devtools.DisplayExtensionBinder
import com.github.asl.rosetta.MainFragmentContributor
import com.google.auto.service.AutoService

/**
 * Bridges [MainFragmentContributor] to [DisplayExtension] via [BinderDiscovery.publish] whenever
 * `split_devtools` is installed.
 */
@AutoService(MainFragmentContributor::class)
class DevToolsFragmentContributor : MainFragmentContributor {
    override fun onAttach(owner: LifecycleOwner, display: MainFragmentContributor.DisplayRouter) {
        BinderDiscovery.instance.publish(
            scope = owner.lifecycleScope,
            service = DisplayExtensionBinder,
            impl = object : DisplayExtension {
                override suspend fun open(containerId: String, containerName: String) {
                    display.openImmediate(containerId, containerName)
                }

                override suspend fun close() {
                    display.closeImmediate()
                }
            },
        )
    }
}
