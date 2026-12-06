package com.github.rosetta.app

import android.annotation.SuppressLint
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.graphics.Insets
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.github.rosetta.app.DisplayImeInput.bind
import com.github.rosetta.sys.display.DisplayInputBridge
import com.github.rosetta.sys.display.DisplayInputConnection

/**
 * Root Compose tree for [DisplayActivity], embedding [SurfaceView] via [AndroidView] and layering
 * the remote-desktop controls, Compose IME input session, and gesture feedback above it.
 */
internal object DisplayScreen {
    @SuppressLint("ClickableViewAccessibility")
    @Composable
    fun Content(
        dark: Boolean,
        oled: Boolean,
        resumed: Boolean,
        surfaceCallback: SurfaceHolder.Callback,
        inputBridge: DisplayInputBridge,
        imeSink: DisplayInputConnection.Sink,
        state: DisplayUiState,
        zoomState: FloatState,
        touchVisualState: State<DisplayUiState.TouchVisualEvent?>,
        actions: DisplayUiState.Actions,
    ) {
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            val density = LocalDensity.current
            val layoutDirection = LocalLayoutDirection.current
            val lifecycleOwner = LocalLifecycleOwner.current

            val cutout = WindowInsets.displayCutout
            val cutoutInsets = Insets.of(
                cutout.getLeft(density, layoutDirection),
                cutout.getTop(density),
                cutout.getRight(density, layoutDirection),
                cutout.getBottom(density),
            )
            val imeBottomPx = WindowInsets.ime.getBottom(density)
            val imeVisible = imeBottomPx > 0
            LaunchedEffect(imeVisible) { actions.onImeVisibilityChanged(imeVisible) }

            val safeInsets = Insets.of(
                cutoutInsets.left,
                cutoutInsets.top,
                cutoutInsets.right,
                maxOf(cutoutInsets.bottom, imeBottomPx),
            )

            var rootWidth by remember { mutableIntStateOf(0) }
            var rootHeight by remember { mutableIntStateOf(0) }
            var attachedSurface by remember { mutableStateOf<SurfaceView?>(null) }

            DisposableEffect(lifecycleOwner, attachedSurface) {
                val observer = LifecycleEventObserver { _, event ->
                    if (event == Lifecycle.Event.ON_PAUSE) {
                        attachedSurface?.releasePointerCapture()
                    }
                }
                lifecycleOwner.lifecycle.addObserver(observer)
                onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
            }

            val wantCapture = state.pointerLocked && resumed && !state.keyboardOpen

            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(tokens.canvasBackdrop)
                    .bind(active = state.keyboardOpen, sink = imeSink)
                    .onSizeChanged {
                        rootWidth = it.width
                        rootHeight = it.height
                    },
            ) {
                AndroidView(
                    factory = { context ->
                        SurfaceView(context).apply {
                            isFocusable = true
                            isFocusableInTouchMode = true
                            holder.addCallback(surfaceCallback)
                            setOnTouchListener { _, event -> inputBridge.onTouchEvent(event) }
                            setOnGenericMotionListener { _, event ->
                                inputBridge.onGenericMotionEvent(event)
                            }
                            setOnCapturedPointerListener { _, event ->
                                inputBridge.onCapturedPointerEvent(event)
                            }
                            attachedSurface = this
                        }
                    },
                    update = { view ->
                        if (wantCapture) {
                            if (!view.hasPointerCapture()) {
                                view.requestFocus()
                                view.requestPointerCapture()
                            }
                        } else if (view.hasPointerCapture()) {
                            view.releasePointerCapture()
                        }
                    },
                    onRelease = { view ->
                        if (attachedSurface === view) attachedSurface = null
                        view.holder.removeCallback(surfaceCallback)
                        view.setOnTouchListener(null)
                        view.setOnGenericMotionListener(null)
                        view.setOnCapturedPointerListener(null)
                        if (view.hasPointerCapture()) view.releasePointerCapture()
                    },
                    modifier = Modifier.fillMaxSize(),
                )

                if (state.isConnectedAndReady && state.displayState.activeWindows == 0) {
                    Box(
                        modifier = Modifier
                            .align(Alignment.Center)
                            .padding(horizontal = 28.dp)
                            .background(
                                tokens.card.copy(alpha = 0.86f),
                                RoundedCornerShape(16.dp),
                            )
                            .border(1.dp, tokens.borderStrong, RoundedCornerShape(16.dp))
                            .padding(horizontal = 18.dp, vertical = 12.dp),
                    ) {
                        Text(
                            text = stringResource(R.string.display_idle_hint),
                            color = tokens.inkMuted,
                            fontSize = 13.sp,
                            textAlign = TextAlign.Center,
                        )
                    }
                }

                DisplayGestureFeedbackLayer.Content(
                    activePanel = state.activePanel,
                    dragLocked = state.dragLocked,
                    toast = state.toast,
                    cutoutInsets = cutoutInsets,
                    safeInsets = safeInsets,
                    zoomState = zoomState,
                    touchVisualState = touchVisualState,
                    onResetZoom = actions::onResetZoom,
                    onReleaseDragLock = actions::onReleaseDragLock,
                )

                val imeActive = state.keyboardOpen || imeBottomPx > 0
                if (state.isConnectedAndReady && state.showVirtualMouse && !imeActive) {
                    DisplayVirtualMousePod.Content(
                        parentWidthPx = rootWidth,
                        parentHeightPx = rootHeight,
                        safeInsets = safeInsets,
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
                        safeInsets = safeInsets,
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
                        cutoutInsets = cutoutInsets,
                        imeBottomPx = imeBottomPx,
                        onSendKeyTap = actions::onSendKeyTap,
                        onToggleStickyModifier = actions::onToggleStickyModifier,
                        onSendCombo = { codes -> actions.onSendCombo(*codes) },
                        onHideKeyboard = actions::onHideKeyboard,
                        modifier = Modifier.align(Alignment.BottomCenter),
                    )
                }

                when (state.activePanel) {
                    DisplayUiState.ActivePanel.HUB -> DisplayControlHub.Content(
                        state = state,
                        zoomState = zoomState,
                        safeInsets = safeInsets,
                        actions = actions,
                    )

                    DisplayUiState.ActivePanel.SHORTCUTS -> DisplayShortcutsSheet.Content(
                        state = state,
                        safeInsets = safeInsets,
                        actions = actions,
                    )

                    DisplayUiState.ActivePanel.SETTINGS -> DisplaySettingsSheet.Content(
                        state = state,
                        zoomState = zoomState,
                        safeInsets = safeInsets,
                        actions = actions,
                    )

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
