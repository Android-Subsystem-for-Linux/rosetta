package com.github.asl.sys.camera

import android.view.OrientationEventListener
import android.view.Surface
import kotlin.math.abs

/**
 * Pure camera orientation and horizontal-mirror calculations shared by CPU (`ImageAnalysis`) and
 * HW (`Preview` + `EglBlitter`) capture paths.
 */
internal object CameraRotation {
    const val FACING_BACK: UInt = 0u
    const val FACING_FRONT: UInt = 1u
    const val FACING_EXTERNAL: UInt = 2u

    private const val FULL_CIRCLE = 360
    private const val QUARTER_TURN = 90
    private const val HYSTERESIS_DEGREES = 10

    /**
     * Maps Android [Surface] rotation constants (`ROTATION_0..270`) to counter-clockwise degrees.
     */
    fun surfaceRotationFromDisplay(displayRotation: Int): Int = when (displayRotation) {
        Surface.ROTATION_90 -> 90
        Surface.ROTATION_180 -> 180
        Surface.ROTATION_270 -> 270
        else -> 0
    }

    /**
     * Quantizes a physical device clockwise angle from [OrientationEventListener] into
     * `{0, 90, 180, 270}` with hysteresis around the 45° boundaries, preserving [previousDegrees]
     * on [OrientationEventListener.ORIENTATION_UNKNOWN].
     */
    fun quantizeOrientationDegrees(orientationDegrees: Int, previousDegrees: Int): Int {
        val prevNormalized = normalizeRightAngle(previousDegrees)
        if (orientationDegrees == OrientationEventListener.ORIENTATION_UNKNOWN) {
            return prevNormalized
        }
        val normalized = ((orientationDegrees % FULL_CIRCLE) + FULL_CIRCLE) % FULL_CIRCLE
        val distanceFromPrev = angularDistance(normalized, prevNormalized)
        if (distanceFromPrev < (QUARTER_TURN / 2) + HYSTERESIS_DEGREES) {
            return prevNormalized
        }
        return (((normalized + QUARTER_TURN / 2) / QUARTER_TURN) * QUARTER_TURN) % FULL_CIRCLE
    }

    /**
     * Converts a quantized clockwise physical orientation angle (`0/90/180/270`) to Android
     * counter-clockwise display rotation degrees (`Surface.ROTATION_*` equivalent).
     */
    fun surfaceRotationFromOrientation(orientationDegrees: Int): Int =
        (FULL_CIRCLE - normalizeRightAngle(orientationDegrees)) % FULL_CIRCLE

    /**
     * Computes the clockwise frame rotation (`0/90/180/270`) needed to turn a raw camera sensor
     * image upright for the given [facing] and counter-clockwise [surfaceRotationDegrees].
     */
    fun computeFrameRotationDegrees(
        sensorOrientation: Int,
        facing: UInt,
        surfaceRotationDegrees: Int,
    ): UInt {
        val sensor = normalizeRightAngle(sensorOrientation)
        val display = normalizeRightAngle(surfaceRotationDegrees)
        val degrees = when (facing) {
            FACING_FRONT -> (sensor + display) % FULL_CIRCLE
            FACING_BACK -> (sensor - display + FULL_CIRCLE) % FULL_CIRCLE
            else -> sensor
        }
        return degrees.toUInt()
    }

    /** Front-facing cameras mirror horizontally after rotation for natural webcam output. */
    fun shouldMirrorHorizontal(facing: UInt): Boolean = facing == FACING_FRONT

    private fun normalizeRightAngle(degrees: Int): Int {
        val mod = ((degrees % FULL_CIRCLE) + FULL_CIRCLE) % FULL_CIRCLE
        return ((mod + QUARTER_TURN / 2) / QUARTER_TURN * QUARTER_TURN) % FULL_CIRCLE
    }

    private fun angularDistance(a: Int, b: Int): Int {
        val diff = abs(a - b) % FULL_CIRCLE
        return minOf(diff, FULL_CIRCLE - diff)
    }
}
