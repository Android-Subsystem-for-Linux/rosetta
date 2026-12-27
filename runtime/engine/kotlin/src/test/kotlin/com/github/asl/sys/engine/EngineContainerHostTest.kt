package com.github.asl.sys.engine

import com.github.asl.container.ContainerDriver
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.sys.engine.gobind.engine.Daemon
import java.util.ServiceLoader
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class EngineContainerHostTest {
    @Before
    fun setUp() {
        TestContainerDriver.cleaned.clear()
    }

    @Test
    fun destroyContainerDiscoversDriversWithBootClassLoaderTccl() {
        // Simulate a JNA gobind-cb thread attached via JNI with BootClassLoader as TCCL.
        val bootLikeClassLoader = object : ClassLoader(null) {}
        val thread = Thread.currentThread()
        val previousTccl = thread.contextClassLoader
        thread.contextClassLoader = bootLikeClassLoader
        try {
            assertTrue(
                "Default ServiceLoader must return empty under BootClassLoader TCCL",
                ServiceLoader.load(ContainerDriver::class.java).toList().isEmpty(),
            )
            val host = EngineContainerHost(
                sentryType = EmployeeType("sentry"),
                daemonReady = CompletableDeferred(),
                scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            )
            host.destroyContainer("moby:container-42")
            assertEquals(listOf("moby:container-42"), TestContainerDriver.cleaned.toList())
        } finally {
            thread.contextClassLoader = previousTccl
        }
    }

    @Test
    fun notifyExitedIgnoresFailedAndCancelledDaemonStartup() {
        val failed = CompletableDeferred<Daemon>().apply {
            completeExceptionally(IllegalStateException("dockerd start failed"))
        }
        val failedHost = EngineContainerHost(
            sentryType = EmployeeType("sentry"),
            daemonReady = failed,
            scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
        )
        failedHost.notifyExited(listOf("moby:c1"), 137)

        val cancelled = CompletableDeferred<Daemon>().apply { cancel() }
        val cancelledHost = EngineContainerHost(
            sentryType = EmployeeType("sentry"),
            daemonReady = cancelled,
            scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
        )
        cancelledHost.notifyExited(listOf("moby:c2"), 143)
    }
}
