package com.github.asl.foundation.os

import android.os.Build
import org.junit.Assert.assertEquals
import org.junit.Test

class DeviceSocInfoTest {
    @Test
    fun resolveSocModelHandlesApi31UnknownAndLegacyFallbacks() {
        assertEquals(
            "SM8650",
            DeviceSocInfo.resolveSocModel(Build.VERSION_CODES.S, "SM8650", "pineapple", "qcom"),
        )
        assertEquals(
            "holi-qcom",
            DeviceSocInfo.resolveSocModel(Build.VERSION_CODES.S, "unknown", "holi", "qcom"),
        )
        assertEquals(
            "holi-qcom",
            DeviceSocInfo.resolveSocModel(Build.VERSION_CODES.Q, "SM8650", "holi", "qcom"),
        )
        assertEquals(
            "unknown",
            DeviceSocInfo.resolveSocModel(Build.VERSION_CODES.S, null, "unknown", ""),
        )
    }

    @Test
    fun sanitizeSegmentReplacesUnsafeCharactersAndRejectsTraversal() {
        assertEquals("SM8650", DeviceSocInfo.sanitizeSegment("SM8650"))
        assertEquals("SM_4375_holi", DeviceSocInfo.sanitizeSegment(" SM/4375 holi "))
        assertEquals("unknown", DeviceSocInfo.sanitizeSegment(""))
        assertEquals("unknown", DeviceSocInfo.sanitizeSegment(".."))
        assertEquals("unknown", DeviceSocInfo.sanitizeSegment("///"))
    }
}
