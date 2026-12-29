package com.github.asl.rosetta.graphics.controls

import androidx.annotation.DrawableRes
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme

/**
 * Adaptive companion ExpressKeys toolbar for external projection:
 * - Portrait / compact: horizontal bar anchored at top
 * - Wide landscape (`>= 640 dp`): `56 dp` vertical side rail supporting left/right mirroring with
 *   system gesture exclusion clamped to `<= 200 dp`
 */
internal object DisplayCompanionExpressKeysBar {
    private val RAIL_WIDTH = 56.dp
    private val MAX_GESTURE_EXCLUSION = 200.dp

    @Composable
    fun Content(
        isWideLandscape: Boolean,
        oledDimActive: Boolean,
        state: DisplayUiState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val density = LocalDensity.current
        val maxExclusionPx = with(density) { MAX_GESTURE_EXCLUSION.toPx() }
        val exclusionMod = if (isWideLandscape) {
            Modifier.systemGestureExclusion { coords ->
                val height = coords.size.height.toFloat().coerceAtMost(maxExclusionPx)
                val top = ((coords.size.height - height) / 2f).coerceAtLeast(0f)
                Rect(0f, top, coords.size.width.toFloat(), top + height)
            }
        } else {
            Modifier
        }

        OledDimWakeBox.Content(
            dimmed = oledDimActive,
            onWake = actions::onWakeOledDim,
            modifier = modifier.then(exclusionMod),
        ) {
            if (isWideLandscape) {
                VerticalRail(state = state, actions = actions)
            } else {
                HorizontalBar(state = state, actions = actions)
            }
        }
    }

    @Composable
    private fun VerticalRail(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        Column(
            modifier = Modifier
                .width(RAIL_WIDTH)
                .background(tokens.glassDarkSurface, RosettaTheme.Shapes.xxl)
                .border(1.dp, tokens.glassDarkBorder, RosettaTheme.Shapes.xxl)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 6.dp, vertical = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            ExpressItems(state = state, actions = actions, compactVertical = true)
        }
    }

    @Composable
    private fun HorizontalBar(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        Row(
            modifier = Modifier
                .widthIn(max = 460.dp)
                .background(tokens.glassDarkSurface, RosettaTheme.Shapes.xxl)
                .border(1.dp, tokens.glassDarkBorder, RosettaTheme.Shapes.xxl)
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 6.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            ExpressItems(state = state, actions = actions, compactVertical = false)
        }
    }

    @Composable
    private fun ExpressItems(
        state: DisplayUiState,
        actions: DisplayUiState.Actions,
        compactVertical: Boolean,
    ) {
        val tokens = RosettaTheme.tokens
        val cs = state.client
        val itemMod = if (compactVertical) Modifier.fillMaxWidth() else Modifier

        ExpressTextKey(
            label = stringResource(R.string.display_companion_mmb),
            contentDescription = stringResource(R.string.display_companion_mmb_cd),
            active = cs.expressMmbArmed,
            onClick = actions::onToggleExpressMmb,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_pointer_capture,
            label = stringResource(R.string.display_companion_capture),
            contentDescription = stringResource(R.string.display_companion_capture_cd),
            active = cs.pointerCaptured,
            showBadgeDot = cs.pointerCaptured,
            onClick = actions::onTogglePointerCapture,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_oled_dim,
            label = stringResource(R.string.display_companion_dim),
            contentDescription = stringResource(R.string.display_companion_dim_cd),
            active = state.prefs.extOledDim,
            showBadgeDot = false,
            onClick = actions::onToggleOledDim,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_keyboard,
            label = stringResource(R.string.display_action_keyboard),
            contentDescription = stringResource(R.string.display_action_keyboard),
            active = cs.keyboardOpen,
            showBadgeDot = false,
            onClick = actions::onToggleKeyboard,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_settings,
            label = stringResource(R.string.display_action_settings),
            contentDescription = stringResource(R.string.display_action_settings),
            active = state.activePanel == DisplayUiState.ActivePanel.SETTINGS,
            showBadgeDot = false,
            onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SETTINGS) },
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_exit,
            label = stringResource(R.string.display_companion_exit_proj),
            contentDescription = stringResource(R.string.display_companion_exit_proj_cd),
            active = false,
            showBadgeDot = false,
            tintOverride = tokens.dangerInk,
            bgOverride = tokens.dangerBg,
            borderOverride = tokens.dangerInk.copy(alpha = 0.28f),
            onClick = actions::onStopExternalProjection,
            modifier = itemMod,
        )
    }

    @Composable
    private fun ExpressTextKey(
        label: String,
        contentDescription: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.lg,
                backgroundColor = if (active) tokens.primary else Color(0xFF16131A),
                modifier = modifier.defaultMinSize(minWidth = 44.dp, minHeight = 42.dp),
                borderColor = if (active) tokens.primary else tokens.glassDarkBorder,
                pressedScale = 0.94f,
                key = label,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(horizontal = 6.dp, vertical = 6.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.glassDarkInk,
                fontFamily = RosettaTheme.MonoFontFamily,
                fontSize = 11.sp,
                fontWeight = FontWeight.Bold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }

    @Composable
    private fun ExpressIconKey(
        @DrawableRes iconRes: Int,
        label: String,
        contentDescription: String,
        active: Boolean,
        showBadgeDot: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        tintOverride: Color? = null,
        bgOverride: Color? = null,
        borderOverride: Color? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        val bg = bgOverride ?: if (active) tokens.primary else Color(0xFF16131A)
        val border = borderOverride ?: if (active) tokens.primary else tokens.glassDarkBorder
        val tint = tintOverride ?: if (active) tokens.onPrimary else tokens.glassDarkInk

        Box(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.lg,
                backgroundColor = bg,
                modifier = modifier.defaultMinSize(minWidth = 44.dp, minHeight = 42.dp),
                borderColor = border,
                pressedScale = 0.94f,
                key = label,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(horizontal = 4.dp, vertical = 5.dp),
            contentAlignment = Alignment.Center,
        ) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Icon(
                    painter = painterResource(iconRes),
                    contentDescription = null,
                    tint = tint,
                    modifier = Modifier.size(16.dp),
                )
                Spacer(Modifier.height(2.dp))
                Text(
                    text = label,
                    color = tint,
                    fontSize = 9.5.sp,
                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (showBadgeDot) {
                Box(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .size(6.dp)
                        .background(tokens.success, CircleShape),
                )
            }
        }
    }
}
