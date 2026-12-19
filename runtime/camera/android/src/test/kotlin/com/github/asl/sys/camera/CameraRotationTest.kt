package com.github.asl.sys.camera

import android.view.OrientationEventListener
import android.view.Surface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CameraRotationTest {
    @Test
    fun computesBackFrontAndExternalRotationsAcrossAllDisplayOrientations() {
        val back = CameraRotation.FACING_BACK
        val front = CameraRotation.FACING_FRONT
        val ext = CameraRotation.FACING_EXTERNAL

        // Rear camera (sensorOrientation = 90): (sensor - display + 360) % 360
        assertEquals(90u, CameraRotation.computeFrameRotationDegrees(90, back, 0))
        assertEquals(0u, CameraRotation.computeFrameRotationDegrees(90, back, 90))
        assertEquals(270u, CameraRotation.computeFrameRotationDegrees(90, back, 180))
        assertEquals(180u, CameraRotation.computeFrameRotationDegrees(90, back, 270))

        // Front camera (sensorOrientation = 270): (sensor + display) % 360
        assertEquals(270u, CameraRotation.computeFrameRotationDegrees(270, front, 0))
        assertEquals(0u, CameraRotation.computeFrameRotationDegrees(270, front, 90))
        assertEquals(90u, CameraRotation.computeFrameRotationDegrees(270, front, 180))
        assertEquals(180u, CameraRotation.computeFrameRotationDegrees(270, front, 270))

        // External USB camera keeps sensor orientation independent of phone tilt.
        assertEquals(0u, CameraRotation.computeFrameRotationDegrees(0, ext, 90))
        assertEquals(180u, CameraRotation.computeFrameRotationDegrees(180, ext, 270))

        assertTrue(CameraRotation.shouldMirrorHorizontal(front))
        assertFalse(CameraRotation.shouldMirrorHorizontal(back))
        assertFalse(CameraRotation.shouldMirrorHorizontal(ext))
    }

    @Test
    fun quantizesOrientationWithHysteresisAndMapsToSurfaceRotation() {
        // Unknown orientation preserves previous state.
        assertEquals(
            90,
            CameraRotation.quantizeOrientationDegrees(
                OrientationEventListener.ORIENTATION_UNKNOWN,
                90,
            ),
        )
        // Inside hysteresis deadband around 45° stays at previous 0°.
        assertEquals(0, CameraRotation.quantizeOrientationDegrees(50, 0))
        // Past hysteresis threshold switches cleanly to 90°.
        assertEquals(90, CameraRotation.quantizeOrientationDegrees(65, 0))
        // Wrap-around near 360° quantizes to 0°.
        assertEquals(0, CameraRotation.quantizeOrientationDegrees(350, 270))

        // Physical CW orientation <-> CCW display surface rotation.
        assertEquals(0, CameraRotation.surfaceRotationFromOrientation(0))
        assertEquals(270, CameraRotation.surfaceRotationFromOrientation(90))
        assertEquals(180, CameraRotation.surfaceRotationFromOrientation(180))
        assertEquals(90, CameraRotation.surfaceRotationFromOrientation(270))

        assertEquals(0, CameraRotation.surfaceRotationFromDisplay(Surface.ROTATION_0))
        assertEquals(90, CameraRotation.surfaceRotationFromDisplay(Surface.ROTATION_90))
        assertEquals(180, CameraRotation.surfaceRotationFromDisplay(Surface.ROTATION_180))
        assertEquals(270, CameraRotation.surfaceRotationFromDisplay(Surface.ROTATION_270))
    }
}
