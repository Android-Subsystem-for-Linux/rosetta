package com.github.asl.process

import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.EmptyArgument
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class EmployeeFactoryRegistryTest {
    private class StubFactory(type: EmployeeType) :
        EmployeeFactory<EmptyArgument>(
            type = type,
            argumentsType = EmptyArgument::class.java,
            argumentsSerializer = EmptyArgument.serializer(),
            serviceFactory = { error("unused in registry test") },
        )

    @Test
    fun reloadsOnCacheMissWhenLiveSplitFingerprintAdvances() {
        val memFp = "base.apk"
        var liveFp = "base.apk"
        var loads = 0
        var installed = listOf<EmployeeFactory<*>>(StubFactory(EmployeeType("sentry")))

        val registry = EmployeeFactoryRegistry(
            inMemoryFingerprint = { memFp },
            liveFingerprint = { liveFp },
            loader = {
                loads++
                installed
            },
        )

        assertNotNull(registry.find(EmployeeType("sentry")))
        assertNull(registry.find(EmployeeType("audio")))
        assertEquals(1, loads)

        // Simulate dynamic Split APK install reflected by PackageManager before in-memory refresh.
        installed = listOf(
            StubFactory(EmployeeType("sentry")),
            StubFactory(EmployeeType("audio")),
        )
        liveFp = "base.apk\u0000split_audio.apk"

        assertNotNull(registry.find(EmployeeType("audio")))
        assertEquals(2, loads)
        assertEquals(setOf(EmployeeType("sentry"), EmployeeType("audio")), registry.types())
        assertEquals(2, loads)
    }
}
