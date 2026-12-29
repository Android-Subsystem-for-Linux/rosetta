package com.github.asl.rosetta.graphics.controls

import androidx.annotation.DrawableRes
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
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
    val RAIL_WIDTH = 56.dp
    private val MAX_GESTURE_EXCLUSION = 200.dp
    private val GLASS_KEY_BG = Color(0xFF16131A)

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

        DisplayControlPrimitives.KeyCap(
            label = stringResource(R.string.display_companion_mmb),
            active = cs.expressMmbArmed,
            onClick = actions::onToggleExpressMmb,
            modifier = itemMod,
            shape = RosettaTheme.Shapes.lg,
            minWidth = 44.dp,
            minHeight = 42.dp,
            contentPadding = PaddingValues(horizontal = 6.dp, vertical = 6.dp),
            pressedScale = 0.94f,
            fontSize = 11.sp,
            fontWeight = FontWeight.Bold,
            inactiveBg = GLASS_KEY_BG,
            inactiveBorder = tokens.glassDarkBorder,
            inactiveInk = tokens.glassDarkInk,
            contentDescription = stringResource(R.string.display_companion_mmb_cd),
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_pointer_capture,
            label = stringResource(R.string.display_companion_capture),
            contentDescription = stringResource(R.string.display_companion_capture_cd),
            active = cs.pointerCaptured,
            badgeColor = if (cs.pointerCaptured) tokens.success else null,
            onClick = actions::onTogglePointerCapture,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_oled_dim,
            label = stringResource(R.string.display_companion_dim),
            contentDescription = stringResource(R.string.display_companion_dim_cd),
            active = state.prefs.extOledDim,
            onClick = actions::onToggleOledDim,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_keyboard,
            label = stringResource(R.string.display_action_keyboard),
            contentDescription = stringResource(R.string.display_action_keyboard),
            active = cs.keyboardOpen,
            onClick = actions::onToggleKeyboard,
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_settings,
            label = stringResource(R.string.display_action_settings),
            contentDescription = stringResource(R.string.display_action_settings),
            active = state.activePanel == DisplayUiState.ActivePanel.SETTINGS,
            onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SETTINGS) },
            modifier = itemMod,
        )
        ExpressIconKey(
            iconRes = R.drawable.ic_display_exit,
            label = stringResource(R.string.display_companion_exit_proj),
            contentDescription = stringResource(R.string.display_companion_exit_proj_cd),
            active = false,
            tintOverride = tokens.dangerInk,
            bgOverride = tokens.dangerBg,
            borderOverride = tokens.dangerInk.copy(alpha = 0.28f),
            onClick = actions::onStopExternalProjection,
            modifier = itemMod,
        )
    }

    @Composable
    private fun ExpressIconKey(
        @DrawableRes iconRes: Int,
        label: String,
        contentDescription: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        badgeColor: Color? = null,
        tintOverride: Color? = null,
        bgOverride: Color? = null,
        borderOverride: Color? = null,
    ) {
        val tokens = RosettaTheme.tokens
        DisplayControlPrimitives.IconActionTile(
            iconRes = iconRes,
            label = label,
            active = active,
            onClick = onClick,
            modifier = modifier.defaultMinSize(minWidth = 44.dp, minHeight = 42.dp),
            shape = RosettaTheme.Shapes.lg,
            pressedScale = 0.94f,
            contentPadding = PaddingValues(horizontal = 4.dp, vertical = 5.dp),
            iconSize = 16.dp,
            iconLabelSpacing = 2.dp,
            fontSize = 9.5.sp,
            softWrap = false,
            key = label,
            contentDescription = contentDescription,
            tintOverride = tintOverride ?: if (active) tokens.onPrimary else tokens.glassDarkInk,
            bgOverride = bgOverride ?: if (active) tokens.primary else GLASS_KEY_BG,
            borderOverride = borderOverride
                ?: if (active) tokens.primary else tokens.glassDarkBorder,
            badgeColor = badgeColor,
        )
    }
}
