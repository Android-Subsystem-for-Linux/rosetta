package com.github.asl.sys.engine

import com.github.asl.container.ContainerDriver
import com.github.asl.container.DriverPlan
import com.github.asl.container.SingletonDispatcher
import java.util.concurrent.CopyOnWriteArrayList

class TestContainerDriver : ContainerDriver {
    override val id: String = "test"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = null

    override fun onContainerRemoved(containerId: String, dispatcher: SingletonDispatcher) {
        cleaned += containerId
    }

    companion object {
        val cleaned = CopyOnWriteArrayList<String>()
    }
}
