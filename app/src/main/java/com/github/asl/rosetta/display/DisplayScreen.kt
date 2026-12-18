package com.github.asl.rosetta.display

import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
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
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.mandatorySystemGestures
import androidx.compose.foundation.layout.navigationBars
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
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.R
import com.github.asl.rosetta.dashboard.BossClient
import com.github.asl.rosetta.display.controls.DisplayConnectionOverlay
import com.github.asl.rosetta.display.controls.DisplayControlHub
import com.github.asl.rosetta.display.controls.DisplayExtraKeysBar
import com.github.asl.rosetta.display.controls.DisplayFloatingHandle
import com.github.asl.rosetta.display.controls.DisplayGestureFeedbackLayer
import com.github.asl.rosetta.display.controls.DisplayQuickBar
import com.github.asl.rosetta.display.controls.DisplaySettingsSheet
import com.github.asl.rosetta.display.controls.DisplayShortcutsSheet
import com.github.asl.rosetta.display.controls.DisplayVirtualMousePod
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import com.github.asl.sys.display.activity.SafeInsets
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch

/**
 * Transparent Compose remote-control HUD layered directly above Jetpack `GameActivity`'s
 * `mSurfaceView`. Unconsumed touches pass straight through to `mSurfaceView` -> Rust `InputEngine`.
 */
internal object DisplayScreen {
    @Composable
    fun Route(
        activity: ComponentActivity,
        bars: WindowSystemBars,
        surfaceFlow: StateFlow<DisplayController.SurfaceSlot?>,
        target: MainViewModel.DisplayTarget,
        model: MainViewModel,
        suppressHud: Boolean,
        transitionCovering: Boolean,
        onReadyToReveal: () -> Unit,
        onRequestExit: () -> Unit,
        onController: (DisplayController?) -> Unit,
    ) {
        val controller = remember(activity, target) {
            DisplayController(
                activity = activity,
                bars = bars,
                bossClient = BossClient.from(activity),
                surfaceFlow = surfaceFlow,
                prefs = model.displayPreferences,
                target = target,
                onReadyToReveal = onReadyToReveal,
                onRequestExit = onRequestExit,
            )
        }
        DisposableEffect(controller) {
            onController(controller)
            controller.start()
            onDispose {
                onController(null)
                controller.close()
            }
        }
        BackHandler(enabled = !suppressHud, onBack = controller::handleBackNavigation)
        controller.Content(suppressHud = suppressHud, transitionCovering = transitionCovering)
    }

    @Composable
    fun Content(
        dark: Boolean,
        oled: Boolean,
        state: DisplayUiState,
        zoomState: FloatState,
        touchVisualState: State<DisplayUiState.TouchVisualEvent?>,
        suppressHud: Boolean,
        transitionCovering: Boolean,
        onCutoutInsetsChanged: (SafeInsets) -> Unit,
        onImeViewportChanged: (
            occludedBottomPx: Int,
            cutoutTopPx: Int,
            hasCursorRect: Boolean,
            cursorTopNorm: Float,
            cursorBottomNorm: Float,
        ) -> Unit,
        onImeOcclusionChanged: (Float) -> Unit,
        actions: DisplayUiState.Actions,
    ) {
        if (suppressHud) return
        RosettaTheme(dark = dark, oled = oled) {
            val tokens = RosettaTheme.tokens
            val density = LocalDensity.current
            val layoutDirection = LocalLayoutDirection.current

            val cutout = WindowInsets.displayCutout
            val cutoutInsets = Insets.of(
                cutout.getLeft(density, layoutDirection),
                cutout.getTop(density),
                cutout.getRight(density, layoutDirection),
                cutout.getBottom(density),
            )
            LaunchedEffect(cutoutInsets) {
                onCutoutInsetsChanged(
                    SafeInsets(
                        top = cutoutInsets.top,
                        bottom = cutoutInsets.bottom,
                        left = cutoutInsets.left,
                        right = cutoutInsets.right,
                    ),
                )
            }
            val imeBottomPx = WindowInsets.ime.getBottom(density)
            val navInsets = WindowInsets.navigationBars
            val gestureInsets = WindowInsets.mandatorySystemGestures
            val rootView = LocalView.current
            val persistentNav = ViewCompat.getRootWindowInsets(rootView)
                ?.getInsetsIgnoringVisibility(WindowInsetsCompat.Type.navigationBars())
                ?: Insets.NONE
            val hudSafeInsets = Insets.of(
                maxOf(
                    cutoutInsets.left,
                    navInsets.getLeft(density, layoutDirection),
                    persistentNav.left,
                ),
                cutoutInsets.top,
                maxOf(
                    cutoutInsets.right,
                    navInsets.getRight(density, layoutDirection),
                    persistentNav.right,
                ),
                maxOf(
                    cutoutInsets.bottom,
                    navInsets.getBottom(density),
                    gestureInsets.getBottom(density),
                    persistentNav.bottom,
                    imeBottomPx,
                ),
            )

            var rootWidth by remember { mutableIntStateOf(0) }
            var rootHeight by remember { mutableIntStateOf(0) }
            var extraKeysHeightPx by remember { mutableIntStateOf(0) }
            val extraKeysVisible = state.isConnectedAndReady && state.keyboardOpen
            val effectiveExtraKeysHeightPx = if (extraKeysVisible) extraKeysHeightPx else 0
            val occludedBottomPx = imeBottomPx + effectiveExtraKeysHeightPx
            val hasCursorRect = state.displayState.imeHasCursorRect
            val rawCursorTop = state.displayState.imeCursorY
            val rawCursorBottom = state.displayState.imeCursorY + state.displayState.imeCursorHeight
            val cursorTopAnim = remember { Animatable(0f) }
            val cursorBottomAnim = remember { Animatable(0f) }
            var hadCursorRect by remember { mutableStateOf(false) }
            LaunchedEffect(hasCursorRect, rawCursorTop, rawCursorBottom, occludedBottomPx > 0) {
                if (!hasCursorRect) {
                    hadCursorRect = false
                    return@LaunchedEffect
                }
                val animate = hadCursorRect && occludedBottomPx > 0
                hadCursorRect = true
                if (animate) {
                    launch { cursorTopAnim.animateTo(rawCursorTop, tween(durationMillis = 120)) }
                    launch {
                        cursorBottomAnim.animateTo(rawCursorBottom, tween(durationMillis = 120))
                    }
                } else {
                    cursorTopAnim.snapTo(rawCursorTop)
                    cursorBottomAnim.snapTo(rawCursorBottom)
                }
            }
            val occludedBottomFrac = if (rootHeight > 0 && occludedBottomPx > 0) {
                (occludedBottomPx.toFloat() / rootHeight.toFloat()).coerceIn(0f, 0.95f)
            } else {
                0f
            }
            LaunchedEffect(occludedBottomFrac, imeBottomPx > 0) {
                if (occludedBottomFrac > 0f) {
                    // Wait slightly longer before reporting an ExtraKeysBar-only occlusion so
                    // compositors using layer-shell exclusive zones (Phosh) do not resize twice
                    // while Android's soft keyboard is still starting its slide-up animation.
                    delay(if (imeBottomPx > 0) 80L else 220L)
                }
                onImeOcclusionChanged(occludedBottomFrac)
            }
            LaunchedEffect(
                rootHeight,
                occludedBottomPx,
                cutoutInsets.top,
                hasCursorRect,
                state.displayState.imeInsetsReserved,
                cursorTopAnim.value,
                cursorBottomAnim.value,
            ) {
                onImeViewportChanged(
                    occludedBottomPx,
                    cutoutInsets.top,
                    hasCursorRect,
                    cursorTopAnim.value,
                    cursorBottomAnim.value,
                )
            }
            val handleSafeInsets = Insets.of(
                hudSafeInsets.left,
                hudSafeInsets.top,
                hudSafeInsets.right,
                maxOf(hudSafeInsets.bottom, imeBottomPx + effectiveExtraKeysHeightPx),
            )

            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .onSizeChanged {
                        rootWidth = it.width
                        rootHeight = it.height
                    },
            ) {
                if (state.isConnectedAndReady && !state.displayState.kmsActive) {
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
                    oneShotRightClick = state.oneShotRightClick,
                    toast = state.toast,
                    cutoutInsets = cutoutInsets,
                    safeInsets = handleSafeInsets,
                    zoomState = zoomState,
                    touchVisualState = touchVisualState,
                    onResetZoom = actions::onResetZoom,
                    onReleaseDragLock = actions::onReleaseDragLock,
                    onCancelOneShotRightClick = actions::onCancelOneShotRightClick,
                )

                val imeActive = state.keyboardOpen || imeBottomPx > 0
                if (state.isConnectedAndReady && state.prefs.showVirtualMouse && !imeActive) {
                    DisplayVirtualMousePod.Content(
                        parentWidthPx = rootWidth,
                        parentHeightPx = rootHeight,
                        safeInsets = hudSafeInsets,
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
                        safeInsets = handleSafeInsets,
                        dockedRight = state.prefs.orbOnRight,
                        yFraction = state.prefs.orbYFraction,
                        edgePeekEnabled = state.prefs.edgePeekHandle,
                        hasActiveIndicator = state.dragLocked ||
                            state.oneShotRightClick ||
                            state.stickyModifiers.isNotEmpty(),
                        onTap = { actions.onOpenPanel(DisplayUiState.ActivePanel.QUICK_BAR) },
                        onPositionSettled = actions::onOrbPositionChanged,
                    )
                }

                if (extraKeysVisible) {
                    DisplayExtraKeysBar.Content(
                        stickyModifiers = state.stickyModifiers,
                        cutoutInsets = hudSafeInsets,
                        imeBottomPx = imeBottomPx,
                        onSendKeyTap = actions::onSendKeyTap,
                        onToggleStickyModifier = actions::onToggleStickyModifier,
                        onSendCombo = { codes -> actions.onSendCombo(*codes) },
                        onHideKeyboard = actions::onHideKeyboard,
                        onBarHeightChanged = { extraKeysHeightPx = it },
                        modifier = Modifier.align(Alignment.BottomCenter),
                    )
                }

                PanelOverlayHost(
                    state = state,
                    zoomState = zoomState,
                    safeInsets = handleSafeInsets,
                    actions = actions,
                )

                AnimatedVisibility(
                    visible = !state.isConnectedAndReady &&
                        (!transitionCovering || state.unavailable),
                    enter = fadeIn(tween(150)),
                    exit = fadeOut(tween(180)),
                ) {
                    DisplayConnectionOverlay.Content(
                        containerName = state.containerName,
                        unavailableReason = state.unavailableReason,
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
        val isQuickBar = state.activePanel == DisplayUiState.ActivePanel.QUICK_BAR
        val isSheet = state.activePanel != DisplayUiState.ActivePanel.NONE && !isQuickBar
        var renderedSheet by remember { mutableStateOf(DisplayUiState.ActivePanel.HUB) }
        if (isSheet) {
            renderedSheet = state.activePanel
        }

        val padLeft = with(density) { safeInsets.left.toDp() } + 12.dp
        val padRight = with(density) { safeInsets.right.toDp() } + 12.dp
        val padTop = with(density) { safeInsets.top.toDp() } + 12.dp
        val padBottom = with(density) { safeInsets.bottom.toDp() } + 14.dp

        if (isQuickBar) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                    ),
            )
        }

        AnimatedVisibility(
            visible = isQuickBar,
            enter = fadeIn(tween(140)) + scaleIn(tween(160), initialScale = 0.92f),
            exit = fadeOut(tween(110)),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .absolutePadding(
                        left = padLeft,
                        top = padTop,
                        right = padRight,
                        bottom = padBottom,
                    ),
                contentAlignment = Alignment.BottomCenter,
            ) {
                DisplayQuickBar.Content(state = state, actions = actions)
            }
        }

        AnimatedVisibility(
            visible = isSheet,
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
            visible = isSheet,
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
                    .absolutePadding(
                        left = padLeft,
                        top = padTop,
                        right = padRight,
                        bottom = padBottom,
                    ),
                contentAlignment = Alignment.BottomCenter,
            ) {
                AnimatedContent(
                    targetState = renderedSheet,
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

                        DisplayUiState.ActivePanel.NONE,
                        DisplayUiState.ActivePanel.QUICK_BAR,
                        -> Unit
                    }
                }
            }
        }
    }
}
