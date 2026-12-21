package com.github.asl.process

import android.os.IBinder
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import kotlinx.coroutines.CoroutineScope
import kotlinx.serialization.KSerializer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class TradeFactoryRegistryTest {
    private class StubFactory(override val key: TradeKey) :
        TradeFactory<EmptyArgument, Any> {
        override val argumentsType: Class<EmptyArgument> = EmptyArgument::class.java
        override val argumentsSerializer: KSerializer<EmptyArgument> = EmptyArgument.serializer()

        override fun create(
            arguments: EmptyArgument,
            environment: EmployeeEnvironment,
        ): Trade<EmptyArgument, Any> = error("unused in registry test")

        override fun asClient(binder: IBinder): Any = error("unused in registry test")

        override fun asBinder(endpoint: Any, scope: CoroutineScope): IBinder =
            error("unused in registry test")
    }

    @Test
    fun reloadsOnCacheMissWhenLiveSplitFingerprintAdvances() {
        val memFp = "base.apk"
        var liveFp = "base.apk"
        var loads = 0
        var installed = listOf<TradeFactory<*, *>>(StubFactory(TradeKey("sentry")))

        val registry = TradeFactoryRegistry(
            inMemoryFingerprint = { memFp },
            liveFingerprint = { liveFp },
            loader = {
                loads++
                installed
            },
        )

        assertNotNull(registry.find(TradeKey("sentry")))
        assertNull(registry.find(TradeKey("audio")))
        assertEquals(1, loads)

        // Simulate dynamic Split APK install reflected by PackageManager before in-memory refresh.
        installed = listOf(StubFactory(TradeKey("sentry")), StubFactory(TradeKey("audio")))
        liveFp = "base.apk\u0000split_audio.apk"

        assertNotNull(registry.find(TradeKey("audio")))
        assertEquals(2, loads)
        assertEquals(setOf(TradeKey("sentry"), TradeKey("audio")), registry.keys())
        assertEquals(2, loads)
    }
}
