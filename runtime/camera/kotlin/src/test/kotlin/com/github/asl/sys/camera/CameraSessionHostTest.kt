package com.github.asl.sys.camera

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CameraSessionHostTest {
    @Test
    fun planStopStreamUnbindsAllWhenNoStreamsRemain() {
        val plan = CameraStreamPlanner.planStopStream(
            removedCameraId = "0",
            remainingCameraIds = emptyList(),
        )
        assertTrue(plan.unbindAll)
        assertNull(plan.unbindCameraId)
        assertNull(plan.rebindCameraId)
    }

    @Test
    fun planStopStreamRebindsRemainingSiblingStreamsOnSameCamera() {
        val plan = CameraStreamPlanner.planStopStream(
            removedCameraId = "0",
            remainingCameraIds = listOf("0"),
        )
        assertFalse(plan.unbindAll)
        assertNull(plan.unbindCameraId)
        assertEquals("0", plan.rebindCameraId)
    }

    @Test
    fun planStopStreamUnbindsCameraWhenOnlyOtherCameraRemains() {
        val plan = CameraStreamPlanner.planStopStream(
            removedCameraId = "0",
            remainingCameraIds = listOf("1"),
        )
        assertFalse(plan.unbindAll)
        assertEquals("0", plan.unbindCameraId)
        assertNull(plan.rebindCameraId)
    }

    @Test
    fun findDisplacedCameraIdsReturnsOnlyOtherActiveCameras() {
        assertEquals(
            emptySet<String>(),
            CameraStreamPlanner.findDisplacedCameraIds(listOf("0", "0"), targetCameraId = "0"),
        )
        assertEquals(
            setOf("0", "2"),
            CameraStreamPlanner.findDisplacedCameraIds(
                listOf("0", "1", "2", "0"),
                targetCameraId = "1",
            ),
        )
    }
}
