package com.github.asl.sys.engine

import android.content.Context
import com.github.asl.sys.core.ContainerDriver
import com.github.asl.sys.core.DriverPlan
import com.github.asl.sys.core.SingletonDispatcher
import java.util.concurrent.CopyOnWriteArrayList

class TestContainerDriver : ContainerDriver {
    override val id: String = "test"

    override fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan? = null

    override fun onContainerRemoved(
        context: Context,
        containerId: String,
        dispatcher: SingletonDispatcher,
    ) {
        cleaned += containerId
    }

    companion object {
        val cleaned = CopyOnWriteArrayList<String>()
    }
}
