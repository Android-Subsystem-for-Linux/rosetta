package com.github.asl.sys.camera

/**
 * Pure CameraX `SessionConfig` stream-replacement and displacement planners extracted from
 * [CameraSessionHost] so stream transitions remain unit-testable without a CameraX runtime.
 */
internal object CameraStreamPlanner {
    internal data class StreamStopPlan(
        val unbindAll: Boolean,
        val unbindCameraId: String?,
        val rebindCameraId: String?,
    )

    internal fun findDisplacedCameraIds(
        activeCameraIds: Collection<String>,
        targetCameraId: String,
    ): Set<String> = activeCameraIds.filterTo(LinkedHashSet()) { it != targetCameraId }

    internal fun planStopStream(
        removedCameraId: String,
        remainingCameraIds: Collection<String>,
    ): StreamStopPlan = when {
        remainingCameraIds.isEmpty() -> StreamStopPlan(
            unbindAll = true,
            unbindCameraId = null,
            rebindCameraId = null,
        )

        removedCameraId !in remainingCameraIds -> StreamStopPlan(
            unbindAll = false,
            unbindCameraId = removedCameraId,
            rebindCameraId = null,
        )

        else -> StreamStopPlan(
            unbindAll = false,
            unbindCameraId = null,
            rebindCameraId = removedCameraId,
        )
    }
}
