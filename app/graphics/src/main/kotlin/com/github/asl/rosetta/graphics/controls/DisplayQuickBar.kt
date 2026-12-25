package com.github.asl.rosetta.graphics.controls

import androidx.annotation.DrawableRes
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.graphics.DisplayUiState
import com.github.asl.rosetta.graphics.EvdevKeys
import com.github.asl.rosetta.graphics.R
import com.github.asl.rosetta.ui.theme.RosettaTheme
import com.github.asl.rosetta.ui.theme.RosettaTheme.elevatedSurface

/**
 * Single-row floating quick bar expanded directly from [DisplayFloatingHandle]:
 * Overview (`Super`), Esc, Keyboard, One-shot Right-click, Exit Display, and More (full Hub).
 */
internal object DisplayQuickBar {
    @Composable
    fun Content(
        state: DisplayUiState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val density = LocalDensity.current
        val cappedDensity = remember(density) {
            Density(density.density, density.fontScale.coerceAtMost(1.15f))
        }
        CompositionLocalProvider(LocalDensity provides cappedDensity) {
            Row(
                modifier = modifier
                    .widthIn(max = 432.dp)
                    .fillMaxWidth()
                    .elevatedSurface(
                        shape = RosettaTheme.Shapes.xxl,
                        backgroundColor = tokens.card.copy(alpha = 0.96f),
                        borderColor = tokens.borderStrong,
                        topHighlightColor = tokens.topHighlight,
                        elevation = 14.dp,
                    )
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = {},
                    )
                    .padding(horizontal = 6.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                QuickButton(
                    iconRes = R.drawable.ic_display_shortcuts,
                    label = stringResource(R.string.display_quick_overview),
                    active = false,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onSendKeyTap(EvdevKeys.KEY_LEFTMETA)
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                )
                QuickButton(
                    iconRes = R.drawable.ic_display_arrow_back,
                    label = stringResource(R.string.display_back_action_esc),
                    active = false,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onSendKeyTap(EvdevKeys.KEY_ESC)
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                )
                QuickButton(
                    iconRes = R.drawable.ic_display_keyboard,
                    label = stringResource(R.string.display_action_keyboard),
                    active = state.client.keyboardOpen,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                        actions.onToggleKeyboard()
                    },
                )
                QuickButton(
                    iconRes = R.drawable.ic_display_touch_pointer,
                    label = stringResource(R.string.display_quick_right),
                    contentDescription = stringResource(R.string.display_quick_right_click),
                    active = state.client.oneShotRightClick,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onToggleOneShotRightClick()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                )
                QuickButton(
                    iconRes = R.drawable.ic_display_exit,
                    label = stringResource(R.string.display_quick_exit),
                    contentDescription = stringResource(R.string.display_close),
                    active = false,
                    modifier = Modifier.weight(1f),
                    tintOverride = tokens.dangerInk,
                    bgOverride = tokens.dangerBg,
                    borderOverride = tokens.dangerInk.copy(alpha = 0.24f),
                    onClick = {
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                        actions.onExit()
                    },
                )
                QuickButton(
                    iconRes = R.drawable.ic_display_control_hub,
                    label = stringResource(R.string.display_quick_more),
                    active = false,
                    modifier = Modifier.weight(1f),
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.HUB) },
                )
            }
        }
    }

    @Composable
    private fun QuickButton(
        @DrawableRes iconRes: Int,
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        contentDescription: String? = null,
        tintOverride: Color? = null,
        bgOverride: Color? = null,
        borderOverride: Color? = null,
    ) {
        DisplayControlPrimitives.IconActionTile(
            iconRes = iconRes,
            label = label,
            active = active,
            onClick = onClick,
            modifier = modifier,
            shape = RosettaTheme.Shapes.lg,
            pressedScale = 0.94f,
            contentPadding = PaddingValues(horizontal = 3.dp, vertical = 7.dp),
            iconSize = 18.dp,
            iconLabelSpacing = 3.dp,
            fontSize = 10.sp,
            inactiveFontWeight = FontWeight.SemiBold,
            softWrap = false,
            key = label,
            contentDescription = contentDescription,
            tintOverride = tintOverride,
            bgOverride = bgOverride,
            borderOverride = borderOverride,
        )
    }
}
