package com.github.asl.rosetta.graphics

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.VectorConverter
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.WindowInsets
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
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.MainViewModel
import com.github.asl.rosetta.graphics.controls.DisplayConnectionOverlay
import com.github.asl.rosetta.graphics.controls.DisplayExternalBanner
import com.github.asl.rosetta.graphics.controls.DisplayExtraKeysBar
import com.github.asl.rosetta.graphics.controls.DisplayFloatingHandle
import com.github.asl.rosetta.graphics.controls.DisplayGestureFeedbackLayer
import com.github.asl.rosetta.graphics.controls.DisplayPanelOverlayHost
import com.github.asl.rosetta.graphics.controls.DisplayTouchpadCompanionOverlay
import com.github.asl.rosetta.graphics.controls.DisplayVirtualMousePod
import com.github.asl.rosetta.preferences.DisplayPreferences
import com.github.asl.rosetta.ui.WindowSystemBars
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface
import com.github.asl.sys.graphics.client.CursorSpan
import com.github.asl.sys.graphics.client.DisplayActivity
import com.github.asl.sys.graphics.client.DisplayClient
import com.github.asl.sys.graphics.client.ImeViewport
import com.github.asl.sys.graphics.client.StylusIndicator
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.delay

/**
 * Transparent Compose remote-control HUD layered directly above [DisplayActivity]'s hardware
 * display surface. Unconsumed touches pass straight through to the native display input engine.
 */
internal object DisplayScreen {
    private const val CURSOR_ANIM_MS = 120

    @Composable
    fun Route(
        activity: DisplayActivity,
        bars: WindowSystemBars,
        prefs: DisplayPreferences,
        externalDisplayObserver: DisplayClient.ExternalDisplayObserver,
        target: MainViewModel.DisplayTarget,
        startExternalProjectionOnStart: Boolean,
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
                prefs = prefs,
                externalDisplayObserver = externalDisplayObserver,
                target = target,
                startExternalProjectionOnStart = startExternalProjectionOnStart,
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
        prefs: DisplayPreferences,
        zoomState: FloatState,
        touchVisualState: State<DisplayUiState.TouchVisualEvent?>,
        stylusIndicatorState: State<StylusIndicator>,
        suppressHud: Boolean,
        transitionCovering: Boolean,
        onImeViewportChanged: (ImeViewport) -> Unit,
        onImeOcclusionChanged: (Float) -> Unit,
        actions: DisplayUiState.Actions,
    ) {
        if (suppressHud) return
        RosettaTheme(dark = dark, oled = oled) {
            val (cutoutInsets, hudSafeInsets, imeBottomPx) = computeInsets()
            var rootWidth by remember { mutableIntStateOf(0) }
            var rootHeight by remember { mutableIntStateOf(0) }
            var extraKeysHeightPx by remember { mutableIntStateOf(0) }
            val cs = state.client
            val ds = cs.display
            val extraKeysVisible = cs.isConnectedAndReady && cs.keyboardOpen
            val bottomBarPx = imeBottomPx + if (extraKeysVisible) extraKeysHeightPx else 0
            ImeViewportSync(
                rootHeight = rootHeight,
                occludedBottomPx = if (cs.isProjectingExternal) 0 else bottomBarPx,
                imeBottomPx = if (cs.isProjectingExternal) 0 else imeBottomPx,
                hasCursorRect = ds.imeHasCursorRect,
                rawCursorTop = ds.imeCursorY,
                rawCursorBottom = ds.imeCursorY + ds.imeCursorHeight,
                imeInsetsReserved = ds.imeInsetsReserved,
                onImeOcclusionChanged = onImeOcclusionChanged,
                onImeViewportChanged = onImeViewportChanged,
            )
            val handleSafeInsets = Insets.of(
                hudSafeInsets.left,
                hudSafeInsets.top,
                hudSafeInsets.right,
                maxOf(hudSafeInsets.bottom, bottomBarPx),
            )
            val imeActive = cs.keyboardOpen || imeBottomPx > 0

            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .onSizeChanged {
                        rootWidth = it.width
                        rootHeight = it.height
                    },
            ) {
                DisplayChromeHost(
                    state = state,
                    stylusIndicatorState = stylusIndicatorState,
                    rootWidth = rootWidth,
                    rootHeight = rootHeight,
                    cutoutInsets = cutoutInsets,
                    hudSafeInsets = hudSafeInsets,
                    handleSafeInsets = handleSafeInsets,
                    imeActive = imeActive,
                    actions = actions,
                )
                SharedDisplayOverlays(
                    state = state,
                    prefs = prefs,
                    zoomState = zoomState,
                    touchVisualState = touchVisualState,
                    cutoutInsets = cutoutInsets,
                    hudSafeInsets = hudSafeInsets,
                    handleSafeInsets = handleSafeInsets,
                    imeBottomPx = imeBottomPx,
                    extraKeysVisible = extraKeysVisible,
                    transitionCovering = transitionCovering,
                    onExtraKeysHeightChanged = { extraKeysHeightPx = it },
                    actions = actions,
                )
            }
        }
    }

    @Composable
    private fun BoxScope.DisplayChromeHost(
        state: DisplayUiState,
        stylusIndicatorState: State<StylusIndicator>,
        rootWidth: Int,
        rootHeight: Int,
        cutoutInsets: Insets,
        hudSafeInsets: Insets,
        handleSafeInsets: Insets,
        imeActive: Boolean,
        actions: DisplayUiState.Actions,
    ) {
        if (state.client.isProjectingExternal) {
            DisplayTouchpadCompanionOverlay.Content(
                state = state,
                stylusIndicatorState = stylusIndicatorState,
                cutoutInsets = cutoutInsets,
                safeInsets = handleSafeInsets,
                imeVisible = imeActive,
                actions = actions,
            )
        } else {
            PhoneDisplayChrome(
                state = state,
                rootWidth = rootWidth,
                rootHeight = rootHeight,
                hudSafeInsets = hudSafeInsets,
                handleSafeInsets = handleSafeInsets,
                imeActive = imeActive,
                actions = actions,
            )
        }
    }

    @Composable
    private fun BoxScope.SharedDisplayOverlays(
        state: DisplayUiState,
        prefs: DisplayPreferences,
        zoomState: FloatState,
        touchVisualState: State<DisplayUiState.TouchVisualEvent?>,
        cutoutInsets: Insets,
        hudSafeInsets: Insets,
        handleSafeInsets: Insets,
        imeBottomPx: Int,
        extraKeysVisible: Boolean,
        transitionCovering: Boolean,
        onExtraKeysHeightChanged: (Int) -> Unit,
        actions: DisplayUiState.Actions,
    ) {
        val cs = state.client
        DisplayGestureFeedbackLayer.Content(
            activePanel = state.activePanel,
            dragLocked = cs.dragLocked,
            oneShotRightClick = cs.oneShotRightClick,
            toast = state.toast,
            cutoutInsets = cutoutInsets,
            safeInsets = handleSafeInsets,
            zoomState = zoomState,
            touchVisualState = touchVisualState,
            showZoomPill = !cs.isProjectingExternal,
            onResetZoom = actions::onResetZoom,
            onReleaseDragLock = actions::onReleaseDragLock,
            onCancelOneShotRightClick = actions::onCancelOneShotRightClick,
        )

        if (extraKeysVisible) {
            DisplayExtraKeysBar.Content(
                stickyModifiers = cs.stickyModifiers,
                cutoutInsets = hudSafeInsets,
                imeBottomPx = imeBottomPx,
                onSendKeyTap = actions::onSendKeyTap,
                onToggleStickyModifier = actions::onToggleStickyModifier,
                onSendCombo = { codes -> actions.onSendCombo(*codes) },
                onHideKeyboard = actions::onHideKeyboard,
                onBarHeightChanged = onExtraKeysHeightChanged,
                modifier = Modifier.align(Alignment.BottomCenter),
            )
        }

        DisplayPanelOverlayHost.Content(
            state = state,
            prefs = prefs,
            zoomState = zoomState,
            safeInsets = handleSafeInsets,
            actions = actions,
        )

        AnimatedVisibility(
            visible = !cs.isConnectedAndReady && (!transitionCovering || cs.unavailable),
            enter = fadeIn(tween(150)),
            exit = fadeOut(tween(180)),
        ) {
            DisplayConnectionOverlay.Content(
                containerName = state.containerName,
                unavailableReason = cs.unavailableReason,
                onRetry = actions::onRetryConnect,
                onExit = actions::onExit,
            )
        }
    }

    @Composable
    private fun computeInsets(): Triple<Insets, Insets, Int> {
        val density = LocalDensity.current
        val layoutDirection = LocalLayoutDirection.current
        val cutout = WindowInsets.displayCutout
        val cutoutInsets = Insets.of(
            cutout.getLeft(density, layoutDirection),
            cutout.getTop(density),
            cutout.getRight(density, layoutDirection),
            cutout.getBottom(density),
        )
        val imeBottomPx = WindowInsets.ime.getBottom(density)
        val navInsets = WindowInsets.navigationBars
        val gestureInsets = WindowInsets.mandatorySystemGestures
        // In immersive mode, hidden 3-button bars still report ~47 dp in ignoring-visibility
        // and mandatory-gesture insets; cap the bottom gesture pad to 24 dp so sheets clear
        // the gesture bar while landscape orbs stay docked to the screen edge.
        val bottomGesturePadPx = gestureInsets.getBottom(density)
            .coerceAtMost(with(density) { 24.dp.roundToPx() })
        val hudSafeInsets = Insets.of(
            maxOf(cutoutInsets.left, navInsets.getLeft(density, layoutDirection)),
            cutoutInsets.top,
            maxOf(cutoutInsets.right, navInsets.getRight(density, layoutDirection)),
            maxOf(
                cutoutInsets.bottom,
                navInsets.getBottom(density),
                bottomGesturePadPx,
                imeBottomPx,
            ),
        )
        return Triple(cutoutInsets, hudSafeInsets, imeBottomPx)
    }

    @Composable
    private fun BoxScope.PhoneDisplayChrome(
        state: DisplayUiState,
        rootWidth: Int,
        rootHeight: Int,
        hudSafeInsets: Insets,
        handleSafeInsets: Insets,
        imeActive: Boolean,
        actions: DisplayUiState.Actions,
    ) {
        val cs = state.client
        if (cs.isConnectedAndReady && !cs.display.kmsActive) {
            IdleHintCard(modifier = Modifier.align(Alignment.Center))
        }

        val bannerDisplay = state.externalDisplay.availableDisplay
        if (cs.isConnectedAndReady &&
            state.activePanel == DisplayUiState.ActivePanel.NONE &&
            state.externalDisplay.shouldShowBanner &&
            bannerDisplay != null
        ) {
            DisplayExternalBanner.Content(
                display = bannerDisplay,
                onProject = actions::onStartExternalProjection,
                onOpenSettings = { actions.onOpenPanel(DisplayUiState.ActivePanel.SETTINGS) },
                onDismiss = actions::onDismissExternalBanner,
                modifier = Modifier.align(Alignment.TopCenter),
            )
        }

        if (cs.isConnectedAndReady && state.prefs.showVirtualMouse && !imeActive) {
            DisplayVirtualMousePod.Content(
                parentWidthPx = rootWidth,
                parentHeightPx = rootHeight,
                safeInsets = hudSafeInsets,
                xFraction = state.prefs.mousePodXFraction,
                yFraction = state.prefs.mousePodYFraction,
                dragLocked = cs.dragLocked,
                naturalScroll = state.prefs.naturalScroll,
                onMouseButton = actions::onMouseButton,
                onToggleDragLock = actions::onToggleDragLock,
                onVirtualScroll = actions::onVirtualScroll,
                onPositionChanged = actions::onMousePodPositionChanged,
            )
        }

        if (cs.isConnectedAndReady && state.activePanel == DisplayUiState.ActivePanel.NONE) {
            DisplayFloatingHandle.Content(
                parentWidthPx = rootWidth,
                parentHeightPx = rootHeight,
                safeInsets = handleSafeInsets,
                dockedRight = state.prefs.orbOnRight,
                yFraction = state.prefs.orbYFraction,
                edgePeekEnabled = state.prefs.edgePeekHandle,
                hasActiveIndicator = cs.dragLocked ||
                    cs.oneShotRightClick ||
                    cs.stickyModifiers.isNotEmpty(),
                onTap = { actions.onOpenPanel(DisplayUiState.ActivePanel.QUICK_BAR) },
                onPositionSettled = actions::onOrbPositionChanged,
            )
        }
    }

    @Composable
    private fun IdleHintCard(modifier: Modifier = Modifier) {
        val tokens = RosettaTheme.tokens
        Box(
            modifier = modifier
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

    @Composable
    private fun ImeViewportSync(
        rootHeight: Int,
        occludedBottomPx: Int,
        imeBottomPx: Int,
        hasCursorRect: Boolean,
        rawCursorTop: Float,
        rawCursorBottom: Float,
        imeInsetsReserved: Boolean,
        onImeOcclusionChanged: (Float) -> Unit,
        onImeViewportChanged: (ImeViewport) -> Unit,
    ) {
        val cursorAnim = remember { Animatable(Offset.Zero, Offset.VectorConverter) }
        val hadCursorRect = remember { BooleanArray(1) }
        val latestOnImeOcclusionChanged by rememberUpdatedState(onImeOcclusionChanged)
        val latestOnImeViewportChanged by rememberUpdatedState(onImeViewportChanged)

        LaunchedEffect(hasCursorRect, rawCursorTop, rawCursorBottom, occludedBottomPx > 0) {
            if (!hasCursorRect) {
                hadCursorRect[0] = false
                return@LaunchedEffect
            }
            val animate = hadCursorRect[0] && occludedBottomPx > 0
            hadCursorRect[0] = true
            val target = Offset(rawCursorTop, rawCursorBottom)
            if (animate) {
                cursorAnim.animateTo(target, tween(durationMillis = CURSOR_ANIM_MS))
            } else {
                cursorAnim.snapTo(target)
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
                delay(if (imeBottomPx > 0) 80.milliseconds else 220.milliseconds)
            }
            latestOnImeOcclusionChanged(occludedBottomFrac)
        }

        // Observe cursorAnim via snapshotFlow so per-frame cursor motion never recomposes the HUD.
        LaunchedEffect(
            rootHeight,
            occludedBottomPx,
            hasCursorRect,
            imeInsetsReserved,
        ) {
            if (!hasCursorRect) {
                latestOnImeViewportChanged(
                    ImeViewport(
                        occludedBottomPx = occludedBottomPx,
                        cursor = null,
                        insetsReserved = imeInsetsReserved,
                    ),
                )
                return@LaunchedEffect
            }
            snapshotFlow { cursorAnim.value }
                .collect { span ->
                    latestOnImeViewportChanged(
                        ImeViewport(
                            occludedBottomPx = occludedBottomPx,
                            cursor = CursorSpan(top = span.x, bottom = span.y),
                            insetsReserved = imeInsetsReserved,
                        ),
                    )
                }
        }
    }
}
