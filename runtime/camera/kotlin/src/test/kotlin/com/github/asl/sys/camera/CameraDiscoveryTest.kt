package com.github.asl.sys.camera

import com.github.asl.sys.camera.bindings.NativeCameraSize
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CameraDiscoveryTest {
    @Test
    fun ordersBackFirstFrontSecondExternalAfterWithNumericTieBreaking() {
        val raw = listOf(
            CameraDeviceDiscovery.RawCameraEntry(
                cameraId = "10",
                facing = CameraRotation.FACING_EXTERNAL,
                sensorOrientation = 0u,
                sizes = listOf(NativeCameraSize(640u, 480u, 30u)),
                supportsHwZeroCopy = false,
            ),
            CameraDeviceDiscovery.RawCameraEntry(
                cameraId = "1",
                facing = CameraRotation.FACING_FRONT,
                sensorOrientation = 270u,
                sizes = listOf(NativeCameraSize(1280u, 720u, 30u)),
                supportsHwZeroCopy = true,
            ),
            CameraDeviceDiscovery.RawCameraEntry(
                cameraId = "2",
                facing = CameraRotation.FACING_BACK,
                sensorOrientation = 90u,
                sizes = listOf(NativeCameraSize(1920u, 1080u, 60u)),
                supportsHwZeroCopy = true,
            ),
            CameraDeviceDiscovery.RawCameraEntry(
                cameraId = "0",
                facing = CameraRotation.FACING_BACK,
                sensorOrientation = 90u,
                sizes = listOf(
                    NativeCameraSize(640u, 480u, 30u),
                    NativeCameraSize(1280u, 720u, 60u),
                    NativeCameraSize(1920u, 1080u, 30u),
                ),
                supportsHwZeroCopy = true,
            ),
            CameraDeviceDiscovery.RawCameraEntry(
                cameraId = "3",
                facing = CameraRotation.FACING_EXTERNAL,
                sensorOrientation = 0u,
                sizes = emptyList(),
                supportsHwZeroCopy = true,
            ),
        )

        val ordered = CameraDeviceDiscovery.orderCameras(raw)
        assertEquals(listOf("0", "1", "2", "3", "10"), ordered.map { it.cameraId })
        assertEquals(listOf(0u, 1u, 2u, 3u, 4u), ordered.map { it.info.cameraIndex })
        assertEquals("ASL Back Camera 1", ordered[0].info.name)
        assertEquals("ASL Front Camera", ordered[1].info.name)
        assertEquals("ASL Back Camera 2", ordered[2].info.name)
        assertEquals("ASL External Camera 1", ordered[3].info.name)
        assertEquals("ASL External Camera 2", ordered[4].info.name)

        // Preferred 1280x720 comes first for default V4L2 geometry; empty sizes fall back cleanly.
        assertEquals(1280u, ordered[0].info.sizes[0].width)
        assertEquals(720u, ordered[0].info.sizes[0].height)
        assertEquals(640u, ordered[0].info.minWidth)
        assertEquals(1920u, ordered[0].info.maxWidth)
        assertTrue(ordered[0].info.supportsHwZeroCopy)
        assertFalse(ordered[4].info.supportsHwZeroCopy)
        assertEquals(2, ordered[3].info.sizes.size)
        assertEquals(1280u, ordered[3].info.sizes[0].width)
    }

    @Test
    fun clampsResolutionListToWireLimitAndDeduplicates() {
        val manySizes = (1..20).map { step ->
            NativeCameraSize(
                width = (step * 160).toUInt(),
                height = (step * 90).toUInt(),
                maxFps = 30u,
            )
        } + listOf(
            NativeCameraSize(1280u, 720u, 60u),
            NativeCameraSize(640u, 480u, 30u),
            NativeCameraSize(1920u, 1080u, 30u),
        )

        val ordered = CameraDeviceDiscovery.orderCameras(
            listOf(
                CameraDeviceDiscovery.RawCameraEntry(
                    cameraId = "0",
                    facing = CameraRotation.FACING_BACK,
                    sensorOrientation = 90u,
                    sizes = manySizes,
                    supportsHwZeroCopy = true,
                ),
            ),
        )
        assertEquals(1, ordered.size)
        assertEquals("ASL Back Camera", ordered[0].info.name)
        assertEquals(12, ordered[0].info.sizes.size)
        assertEquals(1280u, ordered[0].info.sizes[0].width)
        assertEquals(720u, ordered[0].info.sizes[0].height)
        assertEquals(60u, ordered[0].info.sizes[0].maxFps)
        assertTrue(ordered[0].info.sizes.any { it.width == 1920u && it.height == 1080u })
        assertTrue(ordered[0].info.sizes.any { it.width == 640u && it.height == 480u })
    }

    @Test
    fun selectsClosestSupportedTargetFpsRange() {
        val ranges = listOf(15 to 15, 15 to 30, 30 to 30, 30 to 60, 60 to 60)
        assertEquals(30 to 30, CameraDeviceDiscovery.selectTargetFpsRange(30u, ranges))
        assertEquals(60 to 60, CameraDeviceDiscovery.selectTargetFpsRange(60u, ranges))
        assertEquals(15 to 30, CameraDeviceDiscovery.selectTargetFpsRange(24u, ranges))
        assertEquals(60 to 60, CameraDeviceDiscovery.selectTargetFpsRange(120u, ranges))
        assertEquals(null, CameraDeviceDiscovery.selectTargetFpsRange(0u, ranges))
        assertEquals(null, CameraDeviceDiscovery.selectTargetFpsRange(30u, emptyList()))
    }
}
