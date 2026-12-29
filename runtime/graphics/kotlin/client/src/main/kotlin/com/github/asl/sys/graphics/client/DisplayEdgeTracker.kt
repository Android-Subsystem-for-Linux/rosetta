package com.github.asl.sys.graphics.client

import android.util.Log
import androidx.core.graphics.Insets
import kotlin.math.roundToInt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Single owner of the display surface geometry: turns [DisplayActivity.windowEdges] plus the
 * current surface size into cutout avoidance margins, native edge-guard zones, and the guest safe
 * area.
 *
 * Collection runs on [Dispatchers.Main] (not `immediate`) so an insets dispatch and the
 * `surfaceChanged` it causes in the same traversal are evaluated together, and a snapshot is only
 * published once the surface size matches the root minus the applied margins.
 */
internal class DisplayEdgeTracker(
    private val activity: DisplayActivity,
    private val input: DisplayInputClient,
    private val publishSafeArea: (EdgeInsets) -> Unit,
) {
    private data class Inputs(
        val surface: DisplayActivity.DisplaySurface?,
        val edges: DisplayActivity.WindowEdges?,
        val mode: DisplayClient.CutoutMode,
        val projectingExternal: Boolean,
    )

    private var lastEdges: SurfaceEdges? = null
    private var lastSafeArea: EdgeInsets? = null

    fun start(
        scope: CoroutineScope,
        mode: Flow<DisplayClient.CutoutMode>,
        projectingExternal: Flow<Boolean>,
    ) {
        scope.launch(Dispatchers.Main) {
            combine(
                activity.displaySurface,
                activity.windowEdges,
                mode,
                projectingExternal,
                ::Inputs,
            ).collect(::apply)
        }
    }

    fun close() {
        activity.avoidDisplayCutout = false
    }

    private fun apply(inputs: Inputs) {
        // Companion mode uses the full phone surface as a touchpad/tablet canvas without cutout
        // margins and sends zero safeArea because the guest outputs on the external display.
        activity.avoidDisplayCutout =
            !inputs.projectingExternal && inputs.mode == DisplayClient.CutoutMode.AVOID
        if (inputs.projectingExternal) {
            val zero = EdgeInsets(top = 0, bottom = 0, left = 0, right = 0)
            if (lastSafeArea != zero) {
                lastSafeArea = zero
                publishSafeArea(zero)
            }
        }
        val edges = inputs.edges ?: return
        val margins = activity.displaySurfaceMargins
        val surface = inputs.surface ?: return
        if (!isSurfaceSizeSettled(surface, margins, activity.displayRoot)) {
            return
        }
        val density = activity.resources.displayMetrics.density
        val minGuardPx = (MIN_GESTURE_GUARD_DP * density).roundToInt()
        val maxGuardPx = (MAX_GESTURE_GUARD_DP * density).roundToInt()
        val cutout = if (inputs.projectingExternal) {
            Insets.NONE
        } else {
            edges.cutout.relativeTo(margins)
        }
        val gestures = EdgeInsets(
            top = guardBandPx(
                windowInsetPx = edges.systemGestures.top,
                cutoutPx = edges.cutout.top,
                marginPx = margins.top,
                minPx = minGuardPx,
                maxPx = maxGuardPx,
            ),
            bottom = guardBandPx(
                windowInsetPx = edges.systemGestures.bottom,
                cutoutPx = edges.cutout.bottom,
                marginPx = margins.bottom,
                minPx = minGuardPx,
                maxPx = maxGuardPx,
            ),
            left = guardBandPx(
                windowInsetPx = edges.systemGestures.left,
                cutoutPx = edges.cutout.left,
                marginPx = margins.left,
                minPx = minGuardPx,
                maxPx = maxGuardPx,
            ),
            right = guardBandPx(
                windowInsetPx = edges.systemGestures.right,
                cutoutPx = edges.cutout.right,
                marginPx = margins.right,
                minPx = minGuardPx,
                maxPx = maxGuardPx,
            ),
        )
        val nextEdges = SurfaceEdges(cutout = cutout.toEdgeInsets(), gestures = gestures)
        // Only the physical cutout is reserved in the guest layout; hidden system bars in immersive
        // mode (e.g. a 47 dp 3-button bar) are handled by EdgeGuard without shrinking the desktop.
        val safeArea = cutout.toEdgeInsets()
        if (nextEdges == lastEdges && safeArea == lastSafeArea) return
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "surface=${surface.width}x${surface.height} margins=$margins window=$edges " +
                    "guard=$gestures safeArea=$safeArea mode=${inputs.mode} " +
                    "external=${inputs.projectingExternal}",
            )
        }
        if (nextEdges != lastEdges) {
            lastEdges = nextEdges
            input.setSurfaceEdges(nextEdges)
        }
        if (safeArea != lastSafeArea) {
            lastSafeArea = safeArea
            publishSafeArea(safeArea)
        }
    }

    internal companion object {
        const val TAG = "DisplayEdges"

        // Covers OEM gesture monitors slightly taller than systemGestures (e.g. HyperOS 68 px home
        // stub vs 44 px inset) while capping hidden 3-button bars (~47 dp) so edge content stays
        // scrollable. The cap applies past the cutout so an active status-bar gesture zone below a
        // punch-hole (e.g. 127 px systemGestures vs 94 px cutout) still guards its remaining strip.
        const val MIN_GESTURE_GUARD_DP = 28f
        const val MAX_GESTURE_GUARD_DP = 32f

        internal fun isSurfaceSizeSettled(
            surface: DisplayActivity.DisplaySurface,
            margins: Insets,
            root: android.view.View,
        ): Boolean = root.width > 0 && root.height > 0 && (
            surface.width + margins.left + margins.right == root.width &&
                surface.height + margins.top + margins.bottom == root.height
            )

        fun guardBandPx(
            windowInsetPx: Int,
            cutoutPx: Int,
            marginPx: Int,
            minPx: Int,
            maxPx: Int,
        ): Int {
            if (windowInsetPx <= 0) return 0
            val total = maxOf(windowInsetPx, minPx).coerceAtMost(cutoutPx + maxPx)
            return (total - marginPx).coerceAtLeast(0)
        }

        fun Insets.relativeTo(margins: Insets): Insets =
            Insets.max(Insets.subtract(this, margins), Insets.NONE)

        fun Insets.toEdgeInsets() =
            EdgeInsets(top = top, bottom = bottom, left = left, right = right)
    }
}
