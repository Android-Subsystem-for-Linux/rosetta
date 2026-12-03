package com.github.rosetta.app

import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.github.rosetta.displaysys.DisplayImeView

/** Root Compose tree for [DisplayActivity], layering the remote-desktop controls over SurfaceView. */
internal object DisplayScreen {
    @Composable
    fun Content(
        dark: Boolean,
        oled: Boolean,
        surfaceView: SurfaceView,
        imeView: DisplayImeView,
        state: DisplayUiState,
        actions: DisplayUiState.Actions,
    ) {
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            var rootWidth by remember { mutableIntStateOf(0) }
            var rootHeight by remember { mutableIntStateOf(0) }

            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(tokens.canvasBackdrop)
                    .onSizeChanged {
                        rootWidth = it.width
                        rootHeight = it.height
                    },
            ) {
                AndroidView(factory = { imeView }, modifier = Modifier.size(1.dp))
                AndroidView(factory = { surfaceView }, modifier = Modifier.fillMaxSize())

                DisplayGestureFeedbackLayer.Content(
                    state = state,
                    onResetZoom = actions::onResetZoom,
                    onReleaseDragLock = actions::onReleaseDragLock,
                )

                val imeActive = state.keyboardOpen || state.imeBottomPx > 0
                if (state.isConnectedAndReady && state.showVirtualMouse && !imeActive) {
                    DisplayVirtualMousePod.Content(
                        parentWidthPx = rootWidth,
                        parentHeightPx = rootHeight,
                        safeInsets = state.effectiveSafeInsets,
                        xFraction = state.mousePodXFraction,
                        yFraction = state.mousePodYFraction,
                        dragLocked = state.dragLocked,
                        naturalScroll = state.naturalScroll,
                        onMouseButton = actions::onMouseButton,
                        onToggleDragLock = actions::onToggleDragLock,
                        onVirtualScroll = actions::onVirtualScroll,
                        onPositionChanged = actions::onMousePodPositionChanged,
                    )
                }

                if (state.isConnectedAndReady &&
                    state.activePanel == DisplayUiState.ActivePanel.NONE
                ) {
                    DisplayFloatingHandle.Content(
                        parentWidthPx = rootWidth,
                        parentHeightPx = rootHeight,
                        safeInsets = state.effectiveSafeInsets,
                        dockedRight = state.orbOnRight,
                        yFraction = state.orbYFraction,
                        edgePeekEnabled = state.edgePeekHandle,
                        hasActiveIndicator = state.dragLocked || state.stickyModifiers.isNotEmpty(),
                        onTap = { actions.onOpenPanel(DisplayUiState.ActivePanel.HUB) },
                        onPositionSettled = actions::onOrbPositionChanged,
                    )
                }

                if (state.isConnectedAndReady && state.keyboardOpen) {
                    DisplayExtraKeysBar.Content(
                        stickyModifiers = state.stickyModifiers,
                        cutoutInsets = state.cutoutInsets,
                        imeBottomPx = state.imeBottomPx,
                        onSendKeyTap = actions::onSendKeyTap,
                        onToggleStickyModifier = actions::onToggleStickyModifier,
                        onSendCombo = { codes -> actions.onSendCombo(*codes) },
                        onHideKeyboard = actions::onHideKeyboard,
                        modifier = Modifier.align(Alignment.BottomCenter),
                    )
                }

                when (state.activePanel) {
                    DisplayUiState.ActivePanel.HUB -> DisplayControlHub.Content(state, actions)

                    DisplayUiState.ActivePanel.SHORTCUTS ->
                        DisplayShortcutsSheet.Content(state, actions)

                    DisplayUiState.ActivePanel.SETTINGS ->
                        DisplaySettingsSheet.Content(state, actions)

                    DisplayUiState.ActivePanel.NONE -> Unit
                }

                if (!state.isConnectedAndReady) {
                    DisplayConnectionOverlay.Content(
                        containerName = state.containerName,
                        unavailable = state.unavailable,
                        onRetry = actions::onRetryConnect,
                        onExit = actions::onExit,
                    )
                }
            }
        }
    }
}
