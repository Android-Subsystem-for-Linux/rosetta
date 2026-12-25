package com.github.asl.process

import android.content.pm.ServiceInfo
import android.os.Build
import org.junit.Assert.assertEquals
import org.junit.Test

class SupervisorServiceLifecycleTest {
    @Suppress("DEPRECATION") // FOREGROUND_SERVICE_TYPE_NONE is the explicit 0 mask on API 29-33.
    @Test
    fun resolveForegroundServiceTypeUsesExplicitMaskPerApiLevel() {
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        for (sdk in Build.VERSION_CODES.Q..Build.VERSION_CODES.TIRAMISU) {
            assertEquals(
                ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE,
                SupervisorService.resolveForegroundServiceType(sdk, 0),
            )
            assertEquals(mic, SupervisorService.resolveForegroundServiceType(sdk, mic))
        }
        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
            SupervisorService.resolveForegroundServiceType(Build.VERSION_CODES.UPSIDE_DOWN_CAKE, 0),
        )
        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE or mic,
            SupervisorService.resolveForegroundServiceType(
                Build.VERSION_CODES.UPSIDE_DOWN_CAKE,
                mic,
            ),
        )
    }
}
