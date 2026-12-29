package com.github.asl.rosetta.graphics.controls

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.Insets
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.sys.graphics.client.StylusIndicator

/**
 * Pure-black `#000000` OLED touchpad and graphics-tablet companion overlay shown on the phone
 * screen while projecting to an external display. The central canvas never intercepts pointer
 * events so all touch, stylus, hover, and captured-pointer input reaches `mSurfaceView` directly.
 */
internal object DisplayTouchpadCompanionOverlay {
    private val WIDE_LANDSCAPE_MIN_WIDTH = 640.dp

    @Composable
    fun Content(
        state: DisplayUiState,
        stylusIndicatorState: State<StylusIndicator>,
        cutoutInsets: Insets,
        safeInsets: Insets,
        imeVisible: Boolean,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val density = LocalDensity.current
        val oledDimActive = state.isOledDimActive
        val isWideLandscape = LocalWindowInfo.current.containerDpSize.width >=
            WIDE_LANDSCAPE_MIN_WIDTH
        val topPad = with(density) { cutoutInsets.top.toDp() } + 8.dp
        val leftPad = with(density) { safeInsets.left.toDp() } + 8.dp
        val rightPad = with(density) { safeInsets.right.toDp() } + 8.dp
        val bottomPad = with(density) { safeInsets.bottom.toDp() } + 8.dp
        val gapPx = with(density) { 8.dp.roundToPx() }
        var portraitTopChromeHeightPx by remember { mutableIntStateOf(0) }

        val minTopPx = if (!isWideLandscape && !imeVisible && portraitTopChromeHeightPx > 0) {
            portraitTopChromeHeightPx + gapPx
        } else {
            cutoutInsets.top + gapPx
        }
        val minLeftPx = safeInsets.left + with(density) {
            (
                if (isWideLandscape && state.prefs.expressKeysOnLeft) {
                    DisplayCompanionExpressKeysBar.RAIL_WIDTH + 16.dp
                } else {
                    8.dp
                }
                ).roundToPx()
        }

        Box(
            modifier = modifier
                .fillMaxSize()
                .background(Color.Black),
        ) {
            DisplayTabletOverlay.Content(
                tabletMode = state.prefs.tabletMode,
                activeArea = state.tabletActiveArea,
                stylusIndicatorState = stylusIndicatorState,
                oledDimActive = oledDimActive,
                minLeftPx = minLeftPx,
                minTopPx = minTopPx,
            )

            if (!oledDimActive &&
                !imeVisible &&
                !state.tabletActiveArea.active &&
                state.activePanel == DisplayUiState.ActivePanel.NONE
            ) {
                CenterTouchpadHint(modifier = Modifier.align(Alignment.Center))
            }

            AnimatedVisibility(
                visible = !imeVisible,
                enter = fadeIn(tween(150)),
                exit = fadeOut(tween(120)),
                modifier = Modifier.fillMaxSize(),
            ) {
                CompanionChrome(
                    isWideLandscape = isWideLandscape,
                    oledDimActive = oledDimActive,
                    state = state,
                    leftPad = leftPad,
                    topPad = topPad,
                    rightPad = rightPad,
                    bottomPad = bottomPad,
                    onPortraitTopChromeHeightChanged = { portraitTopChromeHeightPx = it },
                    actions = actions,
                )
            }
        }
    }

    @Composable
    private fun CompanionChrome(
        isWideLandscape: Boolean,
        oledDimActive: Boolean,
        state: DisplayUiState,
        leftPad: Dp,
        topPad: Dp,
        rightPad: Dp,
        bottomPad: Dp,
        onPortraitTopChromeHeightChanged: (Int) -> Unit,
        actions: DisplayUiState.Actions,
    ) {
        Box(Modifier.fillMaxSize()) {
            if (isWideLandscape) {
                StatusPill(
                    state = state,
                    oledDimActive = oledDimActive,
                    actions = actions,
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .absolutePadding(left = leftPad, top = topPad, right = rightPad),
                )
                val railAlignment = if (state.prefs.expressKeysOnLeft) {
                    Alignment.CenterStart
                } else {
                    Alignment.CenterEnd
                }
                DisplayCompanionExpressKeysBar.Content(
                    isWideLandscape = true,
                    oledDimActive = oledDimActive,
                    state = state,
                    actions = actions,
                    modifier = Modifier
                        .align(railAlignment)
                        .absolutePadding(
                            left = leftPad,
                            top = topPad,
                            right = rightPad,
                            bottom = bottomPad,
                        ),
                )
            } else {
                Column(
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .onSizeChanged { onPortraitTopChromeHeightChanged(it.height) }
                        .absolutePadding(left = leftPad, top = topPad, right = rightPad),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    StatusPill(
                        state = state,
                        oledDimActive = oledDimActive,
                        actions = actions,
                    )
                    DisplayCompanionExpressKeysBar.Content(
                        isWideLandscape = false,
                        oledDimActive = oledDimActive,
                        state = state,
                        actions = actions,
                    )
                }
            }
        }
    }

    @Composable
    private fun StatusPill(
        state: DisplayUiState,
        oledDimActive: Boolean,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val activeDisplay = state.externalDisplay.activeDisplay
            ?: state.externalDisplay.availableDisplay
        val monitorName = DisplayUiState.monitorTitle(activeDisplay)
        val statusText = state.logicalStatusText()

        OledDimWakeBox.Content(
            dimmed = oledDimActive,
            onWake = actions::onWakeOledDim,
            modifier = modifier,
        ) {
            Row(
                modifier = Modifier
                    .background(tokens.glassDarkSurface, RosettaTheme.Shapes.pill)
                    .border(1.dp, tokens.glassDarkBorder, RosettaTheme.Shapes.pill)
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .background(tokens.success, CircleShape),
                )
                Icon(
                    painter = painterResource(R.drawable.ic_display_external_monitor),
                    contentDescription = null,
                    tint = tokens.glassDarkMuted,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = monitorName,
                    color = tokens.glassDarkInk,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = statusText,
                    color = tokens.glassDarkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 10.5.sp,
                    maxLines = 1,
                )
                if (state.client.pointerCaptured) {
                    DisplayControlPrimitives.ActionPill(
                        label = stringResource(R.string.display_pointer_captured_badge),
                        onClick = actions::onTogglePointerCapture,
                        shape = RosettaTheme.Shapes.pill,
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                        fontSize = 10.sp,
                    )
                }
            }
        }
    }

    @Composable
    private fun CenterTouchpadHint(modifier: Modifier = Modifier) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = modifier.padding(horizontal = 24.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                painter = painterResource(R.drawable.ic_display_trackpad),
                contentDescription = null,
                tint = tokens.glassDarkMuted.copy(alpha = 0.28f),
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.width(8.dp))
            Text(
                text = stringResource(R.string.display_companion_hint),
                color = tokens.glassDarkMuted.copy(alpha = 0.32f),
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium,
            )
        }
    }
}
