package com.github.asl.foundation.split

import android.app.Activity
import android.app.Service
import android.content.Intent
import android.os.IBinder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

class SplitComponentFactoryTest {
    private class StubActivity : Activity()

    private class StubService : Service() {
        override fun onBind(intent: Intent?): IBinder? = null
    }

    private open class MatchingOverride(
        override val priority: Int,
        private val targetClass: String,
        private val created: Activity?,
    ) : ActivityOverride {
        var calls = 0
            private set

        override fun instantiate(className: String, intent: Intent?): Activity? {
            calls++
            return if (className == targetClass) created else null
        }
    }

    private class AlphaOverride(targetClass: String, created: Activity) :
        MatchingOverride(priority = 50, targetClass = targetClass, created = created)

    private class BetaOverride(targetClass: String, created: Activity) :
        MatchingOverride(priority = 50, targetClass = targetClass, created = created)

    private open class MatchingServiceOverride(
        override val priority: Int,
        private val targetClass: String,
        private val created: Service?,
    ) : ServiceOverride {
        var calls = 0
            private set

        override fun instantiate(className: String, intent: Intent?): Service? {
            calls++
            return if (className == targetClass) created else null
        }
    }

    private class AlphaServiceOverride(targetClass: String, created: Service) :
        MatchingServiceOverride(priority = 50, targetClass = targetClass, created = created)

    private class BetaServiceOverride(targetClass: String, created: Service) :
        MatchingServiceOverride(priority = 50, targetClass = targetClass, created = created)

    private class TestFactory(
        private val inMemoryFp: () -> String,
        private val liveFp: () -> String,
        private val provider: () -> List<ActivityOverride> = { emptyList() },
        private val serviceProvider: () -> List<ServiceOverride> = { emptyList() },
    ) : SplitComponentFactory() {
        var cacheCreated = 0
            private set
        var serviceCacheCreated = 0
            private set

        override fun createOverridesCache(): SplitServiceCache<List<ActivityOverride>> {
            cacheCreated++
            return SplitServiceCache.dynamic(
                inMemoryFingerprint = inMemoryFp,
                liveFingerprint = liveFp,
                loader = { sortOverrides(provider()) },
            )
        }

        override fun createServiceOverridesCache(): SplitServiceCache<List<ServiceOverride>> {
            serviceCacheCreated++
            return SplitServiceCache.dynamic(
                inMemoryFingerprint = inMemoryFp,
                liveFingerprint = liveFp,
                loader = { sortServiceOverrides(serviceProvider()) },
            )
        }
    }

    @Test
    fun selectsHighestPriorityOverrideAndIsLazyUntilActivityLaunch() {
        val lowActivity = StubActivity()
        val highActivity = StubActivity()
        val low = MatchingOverride(priority = 10, targetClass = TARGET, created = lowActivity)
        val high = MatchingOverride(priority = 100, targetClass = TARGET, created = highActivity)

        val factory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { "base.apk" },
            provider = { listOf(low, high) },
        )
        assertEquals(0, factory.cacheCreated)
        assertEquals(0, factory.serviceCacheCreated)

        val instantiated = factory.instantiateActivity(javaClass.classLoader!!, TARGET, null)
        assertSame(highActivity, instantiated)
        assertEquals(1, factory.cacheCreated)
        assertEquals(0, factory.serviceCacheCreated)
        assertEquals(1, high.calls)
        assertEquals(0, low.calls)
    }

    @Test
    fun breaksPriorityTiesDeterministicallyByClassName() {
        val alphaActivity = StubActivity()
        val betaActivity = StubActivity()
        val factory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { "base.apk" },
            provider = {
                listOf(
                    BetaOverride(TARGET, betaActivity),
                    AlphaOverride(TARGET, alphaActivity),
                )
            },
        )

        val instantiated = factory.dispatchOverride(TARGET, null)
        assertSame(alphaActivity, instantiated)
    }

    @Test
    fun refreshesOnMissWhenNewSplitAppears() {
        var liveFp = "base.apk"
        var overrides: List<ActivityOverride> = emptyList()
        var loads = 0
        val factory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { liveFp },
            provider = {
                loads++
                overrides
            },
        )

        assertNull(factory.dispatchOverride(TARGET, null))
        assertEquals(1, loads)

        val splitActivity = StubActivity()
        overrides = listOf(MatchingOverride(100, TARGET, splitActivity))
        liveFp = "base.apk\u0000split_graphics.apk"

        assertSame(splitActivity, factory.dispatchOverride(TARGET, null))
        assertEquals(2, loads)
    }

    @Test
    fun freshFactoryInstanceAfterApplicationInfoUpdateStillDispatchesOverrides() {
        val activity = StubActivity()
        val refreshedFactory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { "base.apk" },
            provider = { listOf(MatchingOverride(100, TARGET, activity)) },
        )
        assertSame(
            activity,
            refreshedFactory.instantiateActivity(javaClass.classLoader!!, TARGET, null),
        )
    }

    @Test
    fun dispatchesServiceOverrideLazilyWithoutTouchingActivityCache() {
        val lowService = StubService()
        val highService = StubService()
        val low = MatchingServiceOverride(10, TARGET_SERVICE, lowService)
        val high = MatchingServiceOverride(100, TARGET_SERVICE, highService)

        val factory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { "base.apk" },
            serviceProvider = { listOf(low, high) },
        )
        assertEquals(0, factory.cacheCreated)
        assertEquals(0, factory.serviceCacheCreated)

        val instantiated = factory.instantiateService(
            javaClass.classLoader!!,
            TARGET_SERVICE,
            null,
        )
        assertSame(highService, instantiated)
        assertEquals(0, factory.cacheCreated)
        assertEquals(1, factory.serviceCacheCreated)
        assertEquals(1, high.calls)
        assertEquals(0, low.calls)
    }

    @Test
    fun breaksServicePriorityTiesDeterministicallyAndRefreshesOnMiss() {
        val alphaService = StubService()
        val betaService = StubService()
        val tieFactory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { "base.apk" },
            serviceProvider = {
                listOf(
                    BetaServiceOverride(TARGET_SERVICE, betaService),
                    AlphaServiceOverride(TARGET_SERVICE, alphaService),
                )
            },
        )
        assertSame(alphaService, tieFactory.dispatchServiceOverride(TARGET_SERVICE, null))

        var liveFp = "base.apk"
        var overrides: List<ServiceOverride> = emptyList()
        var loads = 0
        val refreshFactory = TestFactory(
            inMemoryFp = { "base.apk" },
            liveFp = { liveFp },
            serviceProvider = {
                loads++
                overrides
            },
        )
        assertNull(refreshFactory.dispatchServiceOverride(TARGET_SERVICE, null))
        assertEquals(1, loads)

        val virtualService = StubService()
        overrides = listOf(MatchingServiceOverride(100, TARGET_SERVICE, virtualService))
        liveFp = "base.apk\u0000split_extra.apk"
        assertSame(virtualService, refreshFactory.dispatchServiceOverride(TARGET_SERVICE, null))
        assertEquals(2, loads)
    }

    private companion object {
        const val TARGET = "com.example.MainActivity"
        const val TARGET_SERVICE = "com.example.VirtualSlot0"
    }
}
