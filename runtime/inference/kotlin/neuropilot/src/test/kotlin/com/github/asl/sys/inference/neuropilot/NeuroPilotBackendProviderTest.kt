package com.github.asl.sys.inference.neuropilot

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class NeuroPilotBackendProviderTest {
    @Test
    fun providerIdentityAndPriorityOrderBelowQnn() {
        val provider = NeuroPilotBackendProvider()
        assertEquals("neuropilot", provider.id)
        assertEquals(90, provider.priority)
    }

    @Test
    fun ensureTmpDirEnvPopulatesOnlyWhenMissingOrBlank() {
        var applied: String? = null
        NeuroPilotBackendProvider.ensureTmpDirEnv(
            existing = null,
            fallbackDir = "/data/user/0/com.github.asl.rosetta/cache",
        ) { applied = it }
        assertEquals("/data/user/0/com.github.asl.rosetta/cache", applied)

        applied = null
        NeuroPilotBackendProvider.ensureTmpDirEnv(
            existing = "   ",
            fallbackDir = "/data/user/0/com.github.asl.rosetta/cache",
        ) { applied = it }
        assertEquals("/data/user/0/com.github.asl.rosetta/cache", applied)

        applied = null
        NeuroPilotBackendProvider.ensureTmpDirEnv(
            existing = "/already/set",
            fallbackDir = "/data/user/0/com.github.asl.rosetta/cache",
        ) { applied = it }
        assertNull(applied)

        applied = null
        NeuroPilotBackendProvider.ensureTmpDirEnv(
            existing = null,
            fallbackDir = "   ",
        ) { applied = it }
        assertNull(applied)
    }
}
