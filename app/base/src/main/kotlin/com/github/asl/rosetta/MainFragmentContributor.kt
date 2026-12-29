package com.github.asl.rosetta

import androidx.lifecycle.LifecycleOwner

/**
 * Split APK SPI allowing optional feature modules to attach lifecycle-bound hooks to
 * [MainFragment] without coupling `app/base` to optional feature code.
 */
interface MainFragmentContributor {
    interface DisplayRouter {
        suspend fun openImmediate(containerId: String, containerName: String)

        suspend fun closeImmediate()
    }

    fun onAttach(owner: LifecycleOwner, display: DisplayRouter): AutoCloseable
}
