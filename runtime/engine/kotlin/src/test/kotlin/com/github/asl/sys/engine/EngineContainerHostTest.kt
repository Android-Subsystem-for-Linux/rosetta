package com.github.asl.sys.engine

import android.content.ContextWrapper
import com.github.asl.parcel.process.TradeKey
import com.github.asl.parcel.tpm.TpmContainerCleaner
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
        RecordingTpmContainerCleaner.cleaned.clear()
    }

    @Test
    fun destroyContainerDiscoversTpmCleanersWithBootClassLoaderTccl() {
        // Simulate a JNA gobind-cb thread attached via JNI with BootClassLoader as TCCL.
        val bootLikeClassLoader = object : ClassLoader(null) {}
        val thread = Thread.currentThread()
        val previousTccl = thread.contextClassLoader
        thread.contextClassLoader = bootLikeClassLoader
        try {
            assertTrue(
                "Default ServiceLoader must return empty under BootClassLoader TCCL",
                ServiceLoader.load(TpmContainerCleaner::class.java).toList().isEmpty(),
            )
            val context = object : ContextWrapper(null) {
                override fun getClassLoader(): ClassLoader? = null
            }
            val host = EngineContainerHost(
                applicationContext = context,
                sentryTrade = TradeKey("sentry"),
                daemonReady = CompletableDeferred<Daemon>(),
                scope = CoroutineScope(SupervisorJob() + Dispatchers.IO),
            )
            host.destroyContainer("moby:container-42")
            assertEquals(listOf("moby:container-42"), RecordingTpmContainerCleaner.cleaned.toList())
        } finally {
            thread.contextClassLoader = previousTccl
        }
    }
}
