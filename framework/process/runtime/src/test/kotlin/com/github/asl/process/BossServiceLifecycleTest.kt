package com.github.asl.process

import android.content.pm.ServiceInfo
import android.os.Build
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class BossServiceLifecycleTest {
    @Suppress("DEPRECATION") // FOREGROUND_SERVICE_TYPE_NONE is the explicit 0 mask on API 29-33.
    @Test
    fun resolveForegroundServiceTypeNeverFallsBackToManifestOnApi29To33() {
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val cam = ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA

        for (sdk in listOf(
            Build.VERSION_CODES.Q,
            Build.VERSION_CODES.R,
            Build.VERSION_CODES.S,
            Build.VERSION_CODES.TIRAMISU,
        )) {
            assertEquals(
                "API $sdk base mask must be FOREGROUND_SERVICE_TYPE_NONE (0)",
                ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE,
                BossService.resolveForegroundServiceType(sdk, 0),
            )
            assertEquals(
                "API $sdk leased mask must be explicit without MANIFEST (-1)",
                mic or cam,
                BossService.resolveForegroundServiceType(sdk, mic or cam),
            )
        }

        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
            BossService.resolveForegroundServiceType(Build.VERSION_CODES.UPSIDE_DOWN_CAKE, 0),
        )
        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE or mic,
            BossService.resolveForegroundServiceType(Build.VERSION_CODES.UPSIDE_DOWN_CAKE, mic),
        )
    }

    @Test
    fun shutdownChainSerializesPriorCloseBeforeRecreatedServiceOpensDatabase() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val chain = BossService.ShutdownChain(dispatcher)
        val releaseClose = CompletableDeferred<Unit>()
        val events = mutableListOf<String>()

        val destroyJob = chain.enqueue(this) {
            events += "destroy:close-start"
            releaseClose.await()
            events += "destroy:close-and-invalidate-done"
        }
        assertNotNull(chain.currentPending())

        val prior = chain.currentPending()
        val recreate = async(dispatcher) {
            prior?.join()
            events += "create:open-db"
        }
        runCurrent()
        assertFalse(recreate.isCompleted)
        assertEquals(listOf("destroy:close-start"), events)

        releaseClose.complete(Unit)
        destroyJob.join()
        recreate.await()

        assertEquals(
            listOf("destroy:close-start", "destroy:close-and-invalidate-done", "create:open-db"),
            events,
        )
        assertNull(chain.currentPending())
    }
}
