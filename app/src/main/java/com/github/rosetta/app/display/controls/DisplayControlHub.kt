package com.github.rosetta.app.display.controls

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.FloatState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import com.github.rosetta.app.R
import com.github.rosetta.app.display.DisplayUiState
import com.github.rosetta.app.preferences.DisplayPreferences
import com.github.rosetta.app.ui.theme.RosettaTheme
import com.github.rosetta.app.ui.theme.RosettaTheme.elevatedSurface
import com.github.rosetta.sys.display.DisplayInputBridge

/**
 * Thumb-reachable remote-desktop control hub anchored to the bottom safe area:
 * live container status, 3-mode input switcher, and a 4x2 iconic action grid.
 */
internal object DisplayControlHub {
    private val MODES = listOf(
        Triple(
            DisplayInputBridge.TouchMode.TOUCHPAD,
            DisplayIcons.Trackpad,
            R.string.display_mode_pad,
        ),
        Triple(
            DisplayInputBridge.TouchMode.TOUCH_POINTER,
            DisplayIcons.TouchPointer,
            R.string.display_mode_pointer,
        ),
        Triple(
            DisplayInputBridge.TouchMode.MULTITOUCH,
            DisplayIcons.Multitouch,
            R.string.display_mode_multitouch,
        ),
    )

    @Composable
    fun Content(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        Column(
            modifier = modifier
                .fillMaxWidth()
                .widthIn(max = 440.dp)
                .heightIn(max = 470.dp)
                .elevatedSurface(
                    shape = RosettaTheme.Shapes.xxxl,
                    backgroundColor = tokens.card,
                    borderColor = tokens.borderStrong,
                    topHighlightColor = tokens.topHighlight,
                    elevation = 16.dp,
                )
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = {},
                )
                .padding(start = 16.dp, top = 10.dp, end = 16.dp, bottom = 16.dp),
        ) {
            Box(modifier = Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                RosettaTheme.SheetDragHandle()
            }
            Spacer(Modifier.height(10.dp))
            Column(modifier = Modifier.verticalScroll(rememberScrollState())) {
                HubHeader(state, actions)
                Spacer(Modifier.height(14.dp))
                ModeSwitcher(state.prefs.touchMode, actions::onSelectTouchMode)
                Spacer(Modifier.height(12.dp))
                ActionGrid(state, zoomState, actions)
            }
        }
    }

    @Composable
    private fun HubHeader(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val statusLine = state.logicalStatusText()

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(9.dp)
                    .background(
                        if (state.isConnectedAndReady) tokens.success else tokens.warning,
                        CircleShape,
                    ),
            )
            Spacer(Modifier.width(10.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = state.containerName.ifBlank { stringResource(R.string.app_name) },
                    color = tokens.ink,
                    fontSize = 15.sp,
                    letterSpacing = (-0.01).em,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = statusLine,
                    color = tokens.inkMuted,
                    fontFamily = RosettaTheme.MonoFontFamily,
                    fontSize = 11.5.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Spacer(Modifier.width(8.dp))
            Row(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.pill,
                    backgroundColor = tokens.dangerBg,
                    borderColor = tokens.dangerInk.copy(alpha = 0.24f),
                    onClick = actions::onExit,
                ).padding(horizontal = 11.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    imageVector = DisplayIcons.Exit,
                    contentDescription = null,
                    tint = tokens.dangerInk,
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    text = stringResource(R.string.display_close),
                    color = tokens.dangerInk,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            Spacer(Modifier.width(6.dp))
            Box(
                modifier = RosettaTheme.pressableSurface(
                    shape = RosettaTheme.Shapes.md,
                    backgroundColor = tokens.surfaceSubtle,
                    modifier = Modifier.size(32.dp),
                    borderColor = tokens.border,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.NONE) },
                ),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = DisplayIcons.Close,
                    contentDescription = stringResource(R.string.display_done),
                    tint = tokens.ink,
                    modifier = Modifier.size(15.dp),
                )
            }
        }
    }

    @Composable
    private fun ModeSwitcher(
        current: DisplayInputBridge.TouchMode,
        onSelect: (DisplayInputBridge.TouchMode) -> Unit,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(tokens.surfaceSubtle, RosettaTheme.Shapes.xl)
                .border(1.dp, tokens.border, RosettaTheme.Shapes.xl)
                .padding(4.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            for ((mode, icon, labelRes) in MODES) {
                val active = mode == current
                Row(
                    modifier = RosettaTheme.pressableSurface(
                        shape = RosettaTheme.Shapes.lg,
                        backgroundColor = if (active) tokens.primary else tokens.surfaceSubtle,
                        modifier = Modifier.weight(1f),
                        key = mode,
                    ) {
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        onSelect(mode)
                    }.padding(vertical = 9.dp, horizontal = 6.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        imageVector = icon,
                        contentDescription = null,
                        tint = if (active) tokens.onPrimary else tokens.inkMuted,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(Modifier.width(5.dp))
                    Text(
                        text = stringResource(labelRes),
                        color = if (active) tokens.onPrimary else tokens.ink,
                        fontSize = 12.5.sp,
                        fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }

    @Composable
    private fun ActionGrid(
        state: DisplayUiState,
        zoomState: FloatState,
        actions: DisplayUiState.Actions,
    ) {
        val orientLabel = when (state.prefs.orientation) {
            DisplayPreferences.OrientationMode.AUTO -> stringResource(R.string.display_auto)

            DisplayPreferences.OrientationMode.LANDSCAPE ->
                stringResource(R.string.display_orient_land)

            DisplayPreferences.OrientationMode.PORTRAIT ->
                stringResource(R.string.display_orient_port)
        }
        val zoomed = zoomState.floatValue > 1.02f

        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                ActionTile(
                    icon = DisplayIcons.Keyboard,
                    label = stringResource(R.string.display_action_keyboard),
                    active = state.keyboardOpen,
                    onClick = {
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                        actions.onToggleKeyboard()
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Mouse,
                    label = stringResource(R.string.display_action_mouse),
                    active = state.prefs.showVirtualMouse,
                    onClick = {
                        actions.onToggleVirtualMouse()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Shortcuts,
                    label = stringResource(R.string.display_action_shortcuts),
                    active = false,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SHORTCUTS) },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Rotate,
                    label = orientLabel,
                    active = state.prefs.orientation != DisplayPreferences.OrientationMode.AUTO,
                    onClick = actions::onCycleOrientation,
                    modifier = Modifier.weight(1f),
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                val zoomLabelRes = if (zoomed) {
                    R.string.display_action_zoom_reset
                } else {
                    R.string.display_action_zoom_in
                }
                ActionTile(
                    icon = if (zoomed) DisplayIcons.ZoomReset else DisplayIcons.ZoomIn,
                    label = stringResource(zoomLabelRes),
                    active = zoomed,
                    onClick = {
                        actions.onToggleQuickZoom()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.DragLock,
                    label = stringResource(R.string.display_action_drag_lock),
                    active = state.dragLocked,
                    onClick = {
                        actions.onToggleDragLock()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Clipboard,
                    label = stringResource(R.string.display_action_paste),
                    active = false,
                    onClick = {
                        actions.onPasteClipboard()
                        actions.onOpenPanel(DisplayUiState.ActivePanel.NONE)
                    },
                    modifier = Modifier.weight(1f),
                )
                ActionTile(
                    icon = DisplayIcons.Settings,
                    label = stringResource(R.string.display_action_settings),
                    active = false,
                    onClick = { actions.onOpenPanel(DisplayUiState.ActivePanel.SETTINGS) },
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }

    @Composable
    private fun ActionTile(
        icon: ImageVector,
        label: String,
        active: Boolean,
        onClick: () -> Unit,
        modifier: Modifier = Modifier,
    ) {
        val tokens = RosettaTheme.tokens
        val haptic = LocalHapticFeedback.current
        Column(
            modifier = RosettaTheme.pressableSurface(
                shape = RosettaTheme.Shapes.xl,
                backgroundColor = if (active) tokens.primary else tokens.surfaceSubtle,
                modifier = modifier,
                borderColor = if (active) tokens.primary else tokens.border,
                pressedScale = 0.96f,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onClick()
            }.padding(vertical = 11.dp, horizontal = 4.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = if (active) tokens.onPrimary else tokens.ink,
                modifier = Modifier.size(21.dp),
            )
            Spacer(Modifier.height(6.dp))
            Text(
                text = label,
                color = if (active) tokens.onPrimary else tokens.ink,
                fontSize = 11.5.sp,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                textAlign = TextAlign.Center,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
