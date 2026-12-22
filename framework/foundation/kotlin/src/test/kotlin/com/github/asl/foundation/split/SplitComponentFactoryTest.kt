package com.github.asl.foundation.split

import android.app.Activity
import android.app.Application
import android.content.Intent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

class SplitComponentFactoryTest {
    private class StubActivity : Activity()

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

    private class TestFactory(
        private val inMemoryFp: () -> String,
        private val liveFp: () -> String,
        private val provider: () -> List<ActivityOverride>,
    ) : SplitComponentFactory() {
        var cacheCreated = 0
            private set

        override fun createOverridesCache(
            app: Application,
        ): SplitServiceCache<List<ActivityOverride>> {
            cacheCreated++
            return SplitServiceCache.dynamic(
                inMemoryFingerprint = inMemoryFp,
                liveFingerprint = liveFp,
                loader = { sortOverrides(provider()) },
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

        factory.application = Application()
        val instantiated = factory.instantiateActivity(javaClass.classLoader!!, TARGET, null)
        assertSame(highActivity, instantiated)
        assertEquals(1, factory.cacheCreated)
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

        val instantiated = factory.dispatchOverride(Application(), TARGET, null)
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
        val app = Application()

        assertNull(factory.dispatchOverride(app, TARGET, null))
        assertEquals(1, loads)

        val splitActivity = StubActivity()
        overrides = listOf(MatchingOverride(100, TARGET, splitActivity))
        liveFp = "base.apk\u0000split_display.apk"

        assertSame(splitActivity, factory.dispatchOverride(app, TARGET, null))
        assertEquals(2, loads)
    }

    @Test
    fun freshFactoryInstanceAfterApplicationInfoUpdateStillDispatchesOverrides() {
        val prev = SplitComponentFactory.processApplication
        try {
            val activity = StubActivity()
            SplitComponentFactory.processApplication = Application()
            val refreshedFactory = TestFactory(
                inMemoryFp = { "base.apk" },
                liveFp = { "base.apk" },
                provider = { listOf(MatchingOverride(100, TARGET, activity)) },
            )
            assertSame(
                activity,
                refreshedFactory.instantiateActivity(javaClass.classLoader!!, TARGET, null),
            )
        } finally {
            SplitComponentFactory.processApplication = prev
        }
    }

    private companion object {
        const val TARGET = "com.example.MainActivity"
    }
}
