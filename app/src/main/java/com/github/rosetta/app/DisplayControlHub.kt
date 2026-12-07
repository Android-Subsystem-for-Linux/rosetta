package com.github.rosetta.app

import androidx.compose.foundation.LocalIndication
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
import androidx.compose.ui.draw.clip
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
import com.github.rosetta.app.RosettaTheme.elevatedSurface
import com.github.rosetta.app.RosettaTheme.scaleOf
import com.github.rosetta.sys.display.DisplayInputBridge
import java.util.Locale
import kotlin.math.roundToInt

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
                ModeSwitcher(state.touchMode, actions::onSelectTouchMode)
                Spacer(Modifier.height(12.dp))
                ActionGrid(state, zoomState, actions)
            }
        }
    }

    @Composable
    private fun HubHeader(state: DisplayUiState, actions: DisplayUiState.Actions) {
        val tokens = RosettaTheme.tokens
        val ds = state.displayState
        val hz = if (ds.refreshMhz > 0) ds.refreshMhz / 1000 else 60
        val logicalW = (ds.width / state.resolvedScale.coerceAtLeast(1f)).roundToInt()
        val logicalH = (ds.height / state.resolvedScale.coerceAtLeast(1f)).roundToInt()
        val statusLine = if (logicalW > 0 && logicalH > 0) {
            val scaleStr = String.format(Locale.US, "%.1f×", state.resolvedScale)
            stringResource(R.string.display_status_logical, logicalW, logicalH, scaleStr, hz)
        } else {
            stringResource(R.string.display_status_hz, hz)
        }
        val exitInteraction = remember { MutableInteractionSource() }
        val closeInteraction = remember { MutableInteractionSource() }
        val exitScale = RosettaTheme.rememberPressScale(exitInteraction)
        val closeScale = RosettaTheme.rememberPressScale(closeInteraction)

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
                modifier = Modifier
                    .scaleOf(exitScale)
                    .clip(RosettaTheme.Shapes.pill)
                    .background(tokens.dangerBg)
                    .border(1.dp, tokens.dangerInk.copy(alpha = 0.24f), RosettaTheme.Shapes.pill)
                    .clickable(
                        interactionSource = exitInteraction,
                        indication = LocalIndication.current,
                        onClick = actions::onExit,
                    )
                    .padding(horizontal = 11.dp, vertical = 6.dp),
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
                modifier = Modifier
                    .scaleOf(closeScale)
                    .size(32.dp)
                    .clip(RosettaTheme.Shapes.md)
                    .background(tokens.surfaceSubtle)
                    .border(1.dp, tokens.border, RosettaTheme.Shapes.md)
                    .clickable(
                        interactionSource = closeInteraction,
                        indication = LocalIndication.current,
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
                val interaction = remember(mode) { MutableInteractionSource() }
                val scale = RosettaTheme.rememberPressScale(interaction)
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .scaleOf(scale)
                        .clip(RosettaTheme.Shapes.lg)
                        .background(if (active) tokens.primary else tokens.surfaceSubtle)
                        .clickable(
                            interactionSource = interaction,
                            indication = LocalIndication.current,
                        ) {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSelect(mode)
                        }
                        .padding(vertical = 9.dp, horizontal = 6.dp),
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
        val orientLabel = when (state.orientation) {
            DisplayPreferences.OrientationMode.AUTO -> stringResource(R.string.display_orient_auto)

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
                    active = state.showVirtualMouse,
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
                    active = state.orientation != DisplayPreferences.OrientationMode.AUTO,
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
        val interaction = remember { MutableInteractionSource() }
        val scale = RosettaTheme.rememberPressScale(interaction, pressedScale = 0.96f)
        Column(
            modifier = modifier
                .scaleOf(scale)
                .clip(RosettaTheme.Shapes.xl)
                .background(if (active) tokens.primary else tokens.surfaceSubtle)
                .border(
                    1.dp,
                    if (active) tokens.primary else tokens.border,
                    RosettaTheme.Shapes.xl,
                )
                .clickable(
                    interactionSource = interaction,
                    indication = LocalIndication.current,
                ) {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onClick()
                }
                .padding(vertical = 11.dp, horizontal = 4.dp),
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
