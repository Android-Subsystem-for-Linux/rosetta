package com.github.rosetta.app.display

import android.annotation.SuppressLint
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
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
import com.github.rosetta.app.MainViewModel
import com.github.rosetta.app.R
import com.github.rosetta.app.display.DisplayImeInput.bind
import com.github.rosetta.app.display.controls.DisplayConnectionOverlay
import com.github.rosetta.app.display.controls.DisplayControlHub
import com.github.rosetta.app.display.controls.DisplayExtraKeysBar
import com.github.rosetta.app.display.controls.DisplayFloatingHandle
import com.github.rosetta.app.display.controls.DisplayGestureFeedbackLayer
import com.github.rosetta.app.display.controls.DisplaySettingsSheet
import com.github.rosetta.app.display.controls.DisplayShortcutsSheet
import com.github.rosetta.app.display.controls.DisplayVirtualMousePod
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.app.ui.theme.RosettaTheme.elevatedSurface
import com.github.rosetta.sys.display.DisplayInputBridge
import com.github.rosetta.sys.display.DisplayInputConnection

/**
 * Root Compose tree for [DisplayController], embedding [SurfaceView] via [AndroidView] and layering
 * the remote-desktop controls, Compose IME input session, and gesture feedback above it.
 */
internal object DisplayScreen {
    @Composable
    fun Route(
        activity: ComponentActivity,
        target: MainViewModel.DisplayTarget,
        model: MainViewModel,
        onController: (DisplayController?) -> Unit,
    ) {
        val controller = remember(activity, target) {
            DisplayController(activity, model.displayPreferences, target, model::closeDisplay)
        }
        DisposableEffect(controller) {
            onController(controller)
            controller.start()
            onDispose {
                onController(null)
                controller.close()
            }
        }
        BackHandler(onBack = controller::handleBackNavigation)
        controller.Content()
    }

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
                            .elevatedSurface(
                                shape = RosettaTheme.Shapes.xl,
                                backgroundColor = tokens.glassDarkSurface,
                                borderColor = tokens.glassDarkBorder,
                                topHighlightColor = tokens.topHighlight,
                                elevation = 12.dp,
                            )
                            .padding(horizontal = 18.dp, vertical = 12.dp),
                    ) {
                        Text(
                            text = stringResource(R.string.display_idle_hint),
                            color = tokens.glassDarkMuted,
                            fontSize = 13.sp,
                            lineHeight = 19.sp,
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
                if (state.isConnectedAndReady && state.prefs.showVirtualMouse && !imeActive) {
                    DisplayVirtualMousePod.Content(
                        parentWidthPx = rootWidth,
                        parentHeightPx = rootHeight,
                        safeInsets = safeInsets,
                        xFraction = state.prefs.mousePodXFraction,
                        yFraction = state.prefs.mousePodYFraction,
                        dragLocked = state.dragLocked,
                        naturalScroll = state.prefs.naturalScroll,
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
                        dockedRight = state.prefs.orbOnRight,
                        yFraction = state.prefs.orbYFraction,
                        edgePeekEnabled = state.prefs.edgePeekHandle,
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

                PanelOverlayHost(
                    state = state,
                    zoomState = zoomState,
                    safeInsets = safeInsets,
                    actions = actions,
                )

                AnimatedVisibility(
                    visible = !state.isConnectedAndReady,
                    enter = fadeIn(tween(150)),
                    exit = fadeOut(tween(240)),
                ) {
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

    @Composable
    private fun PanelOverlayHost(
        state: DisplayUiState,
        zoomState: FloatState,
        safeInsets: Insets,
        actions: DisplayUiState.Actions,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val panelOpen = state.activePanel != DisplayUiState.ActivePanel.NONE
        var renderedPanel by remember { mutableStateOf(DisplayUiState.ActivePanel.HUB) }
        if (panelOpen) {
            renderedPanel = state.activePanel
        }

        val padStart = with(density) { safeInsets.left.toDp() } + 12.dp
        val padEnd = with(density) { safeInsets.right.toDp() } + 12.dp
        val padTop = with(density) { safeInsets.top.toDp() } + 12.dp
        val padBottom = with(density) { safeInsets.bottom.toDp() } + 14.dp

        AnimatedVisibility(
            visible = panelOpen,
            enter = fadeIn(tween(180)),
            exit = fadeOut(tween(150)),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(tokens.scrim)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                    ),
            )
        }

        AnimatedVisibility(
            visible = panelOpen,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = 540f),
                initialOffsetY = { it / 3 },
            ) + fadeIn(tween(160)),
            exit = slideOutVertically(
                animationSpec = tween(150),
                targetOffsetY = { it / 4 },
            ) + fadeOut(tween(130)),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(start = padStart, top = padTop, end = padEnd, bottom = padBottom),
                contentAlignment = Alignment.BottomCenter,
            ) {
                AnimatedContent(
                    targetState = renderedPanel,
                    transitionSpec = {
                        (
                            fadeIn(
                                tween(160),
                            ) + scaleIn(tween(160), initialScale = 0.97f)
                            ) togetherWith
                            fadeOut(tween(110))
                    },
                    label = "display_panel_content",
                ) { panel ->
                    when (panel) {
                        DisplayUiState.ActivePanel.HUB -> DisplayControlHub.Content(
                            state = state,
                            zoomState = zoomState,
                            actions = actions,
                        )

                        DisplayUiState.ActivePanel.SHORTCUTS -> DisplayShortcutsSheet.Content(
                            state = state,
                            actions = actions,
                        )

                        DisplayUiState.ActivePanel.SETTINGS -> DisplaySettingsSheet.Content(
                            state = state,
                            zoomState = zoomState,
                            actions = actions,
                        )

                        DisplayUiState.ActivePanel.NONE -> Unit
                    }
                }
            }
        }
    }
}
