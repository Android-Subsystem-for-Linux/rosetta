package com.github.asl.rosetta.display.controls

import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.github.asl.rosetta.R
import com.github.asl.rosetta.display.DisplayUiState
import com.github.asl.rosetta.display.EvdevKeys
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
                    icon = DisplayIcons.Shortcuts,
                    label = stringResource(R.string.display_quick_overview),
                    active = false,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onSendKeyTap(EvdevKeys.KEY_LEFTMETA)
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                )
                QuickButton(
                    icon = DisplayIcons.ArrowBack,
                    label = stringResource(R.string.display_back_action_esc),
                    active = false,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onSendKeyTap(EvdevKeys.KEY_ESC)
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                )
                QuickButton(
                    icon = DisplayIcons.Keyboard,
                    label = stringResource(R.string.display_action_keyboard),
                    active = state.keyboardOpen,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                        actions.onToggleKeyboard()
                    },
                )
                QuickButton(
                    icon = DisplayIcons.TouchPointer,
                    label = stringResource(R.string.display_quick_right),
                    contentDescription = stringResource(R.string.display_quick_right_click),
                    active = state.oneShotRightClick,
                    modifier = Modifier.weight(1f),
                    onClick = {
                        actions.onToggleOneShotRightClick()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                )
                QuickButton(
                    icon = DisplayIcons.Exit,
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
                    icon = DisplayIcons.ControlHub,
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
        icon: ImageVector,
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
        contentDescription: String? = null,
        tintOverride: Color? = null,
        bgOverride: Color? = null,
        borderOverride: Color? = null,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        val bg = bgOverride ?: if (active) tokens.primary else tokens.surfaceSubtle
        val border = borderOverride ?: if (active) tokens.primary else tokens.border
        val tint = tintOverride ?: if (active) tokens.onPrimary else tokens.ink

        Column(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.lg,
                backgroundColor = bg,
                modifier = modifier,
                borderColor = border,
                pressedScale = 0.94f,
                key = label,
                selected = active,
                contentDescription = contentDescription,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(horizontal = 3.dp, vertical = 7.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(18.dp),
            )
            Spacer(Modifier.height(3.dp))
            Text(
                text = label,
                color = tint,
                fontSize = 10.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
