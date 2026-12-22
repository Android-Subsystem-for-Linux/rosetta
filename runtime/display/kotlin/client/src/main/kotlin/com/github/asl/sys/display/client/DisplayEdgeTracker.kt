package com.github.asl.sys.display.client

import android.util.Log
import androidx.core.graphics.Insets
import com.github.asl.parcel.display.SafeAreaSupport
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Single owner of the display surface geometry: turns [DisplayActivity.windowEdges] plus the
 * current surface size into surface margins (cutout avoidance), native edge-guard zones, and the
 * guest safe area.
 *
 * Collection runs on [Dispatchers.Main] (not `immediate`) so an insets dispatch and the
 * `surfaceChanged` it causes in the same traversal are evaluated together, and a snapshot is only
 * published once the surface size matches the root minus the applied margins. During rotation or
 * a margin change the guest therefore never sees new insets paired with the old surface size.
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
        val support: SafeAreaSupport,
    )

    private var lastEdges: SurfaceEdges? = null
    private var lastSafeArea: EdgeInsets? = null

    fun start(
        scope: CoroutineScope,
        mode: Flow<DisplayClient.CutoutMode>,
        support: Flow<SafeAreaSupport>,
    ) {
        scope.launch(Dispatchers.Main) {
            combine(activity.displaySurface, activity.windowEdges, mode, support, ::Inputs)
                .collect(::apply)
        }
    }

    fun close() {
        activity.displaySurfaceMargins = Insets.NONE
    }

    private fun apply(inputs: Inputs) {
        val edges = inputs.edges ?: return
        val avoid = when (inputs.mode) {
            DisplayClient.CutoutMode.EXTEND -> false
            DisplayClient.CutoutMode.AVOID -> true
            DisplayClient.CutoutMode.AUTO -> inputs.support == SafeAreaSupport.UNSUPPORTED
        }
        val margins = if (avoid) edges.cutout else Insets.NONE
        activity.displaySurfaceMargins = margins
        val surface = inputs.surface ?: return
        val root = activity.displayRoot
        if (surface.width + margins.left + margins.right != root.width ||
            surface.height + margins.top + margins.bottom != root.height
        ) {
            return
        }
        val cutout = edges.cutout.relativeTo(margins)
        val nextEdges = SurfaceEdges(
            cutout = cutout.toEdgeInsets(),
            gestures = edges.systemGestures.relativeTo(margins).toEdgeInsets(),
        )
        val mandatory = edges.mandatoryGestures.relativeTo(margins)
        val safeArea = Insets.max(cutout, mandatory).toEdgeInsets()
        if (nextEdges == lastEdges && safeArea == lastSafeArea) return
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(
                TAG,
                "surface=${surface.width}x${surface.height} margins=$margins window=$edges " +
                    "safeArea=$safeArea mode=${inputs.mode} support=${inputs.support}",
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

    private companion object {
        const val TAG = "DisplayEdges"

        fun Insets.relativeTo(margins: Insets): Insets =
            Insets.max(Insets.subtract(this, margins), Insets.NONE)

        fun Insets.toEdgeInsets() =
            EdgeInsets(top = top, bottom = bottom, left = left, right = right)
    }
}
